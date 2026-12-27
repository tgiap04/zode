use anyhow::{Result, anyhow, bail};
use i18n::{mark, tr_message};
use serde_json::Value;

use super::{Collector, Cookie, SameSite};

const NOT_A_COOKIE_FILE: &str =
    mark("That file is not a cookie file. Use a cookies.txt file or a JSON export.");

pub(super) fn read(text: &str, collector: &mut Collector) -> Result<()> {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with(['[', '{', '"']) {
        read_json(text, collector)
    } else {
        read_netscape(text, collector)
    }
}

struct Entry {
    cookie: Cookie,
    partitioned: bool,
}

fn keep(entry: Entry, collector: &mut Collector) {
    let cookie = entry.cookie;
    if !collector.admit(&cookie.domain, &cookie.name, cookie.expires) {
        return;
    }
    if entry.partitioned {
        collector.imported.skipped.partitioned += 1;
    } else {
        collector.push(cookie);
    }
}

/// A list of cookies, or Playwright's `{"cookies": [...]}`.
fn read_json(text: &str, collector: &mut Collector) -> Result<()> {
    // The parser's own message can quote a value, so only the position is kept.
    let parsed: Value = serde_json::from_str(text).map_err(|error| {
        anyhow!(tr_message!(
            "That cookie file is not valid JSON (line {line}, column {column}).",
            line = error.line(),
            column = error.column()
        ))
    })?;
    let entries = match &parsed {
        Value::Array(entries) => Some(entries),
        other => other.get("cookies").and_then(Value::as_array),
    };
    let Some(entries) = entries.filter(|entries| !entries.is_empty()) else {
        bail!(NOT_A_COOKIE_FILE);
    };
    for entry in entries {
        match json_entry(entry) {
            Some(entry) => keep(entry, collector),
            None => collector.imported.skipped.unreadable += 1,
        }
    }
    Ok(())
}

fn json_entry(entry: &Value) -> Option<Entry> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let flag = |key: &str| {
        entry
            .get(key)
            .is_some_and(|value| value.as_bool() == Some(true) || value.as_i64() == Some(1))
    };
    let number = |key: &str| entry.get(key).and_then(Value::as_f64);
    let domain = text("domain")?.trim();
    if domain.is_empty() {
        return None;
    }
    // Exporters that drop the leading dot still say the cookie covers subdomains.
    let covers_subdomains = entry.get("hostOnly").and_then(Value::as_bool) == Some(false);
    let domain = if covers_subdomains && !domain.starts_with('.') {
        format!(".{domain}")
    } else {
        domain.to_string()
    };
    let expires = if flag("session") {
        None
    } else {
        number("expirationDate")
            .filter(|expires| *expires > 0.0)
            // CDP and Playwright write -1 for a session cookie.
            .or_else(|| number("expires").filter(|expires| *expires >= 0.0))
            .map(|expires| expires as i64)
    };
    let same_site = match entry.get("sameSite") {
        Some(Value::String(same_site)) => match same_site.to_ascii_lowercase().as_str() {
            "lax" => Some(SameSite::Lax),
            "strict" => Some(SameSite::Strict),
            "none" | "no_restriction" => Some(SameSite::None),
            _ => None,
        },
        Some(same_site) => match same_site.as_i64() {
            Some(0) => Some(SameSite::None),
            Some(1) => Some(SameSite::Lax),
            Some(2) => Some(SameSite::Strict),
            _ => None,
        },
        None => None,
    };
    let partitioned = flag("partitionKeyOpaque")
        || entry
            .get("partitionKey")
            .is_some_and(|key| !key.is_null() && key.as_str() != Some(""));
    Some(Entry {
        cookie: Cookie {
            name: text("name")?.to_string(),
            value: text("value")?.to_string(),
            domain,
            path: text("path").unwrap_or("/").to_string(),
            http_only: flag("httpOnly"),
            secure: flag("secure"),
            expires,
            same_site,
        },
        partitioned,
    })
}

/// Tab-separated `cookies.txt`, as curl and browser extensions write it.
fn read_netscape(text: &str, collector: &mut Collector) -> Result<()> {
    let mut entries = Vec::new();
    let mut unreadable = 0;
    for line in text.lines() {
        let (line, http_only) = match line.strip_prefix("#HttpOnly_") {
            Some(line) => (line, true),
            None => (line, false),
        };
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        match netscape_line(line, http_only) {
            Some(entry) => entries.push(entry),
            None => unreadable += 1,
        }
    }
    if entries.is_empty() {
        bail!(NOT_A_COOKIE_FILE);
    }
    collector.imported.skipped.unreadable += unreadable;
    for entry in entries {
        keep(entry, collector);
    }
    Ok(())
}

fn netscape_line(line: &str, http_only: bool) -> Option<Entry> {
    let mut fields = line.splitn(7, '\t');
    let domain = fields.next()?;
    let subdomains = flag(fields.next()?)?;
    let path = fields.next()?;
    let secure = flag(fields.next()?)?;
    let expires: i64 = fields.next()?.parse().ok()?;
    let name = fields.next()?;
    let value = fields.next().unwrap_or_default();
    let domain = if subdomains && !domain.starts_with('.') {
        format!(".{domain}")
    } else {
        domain.to_string()
    };
    Some(Entry {
        cookie: Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            path: path.to_string(),
            http_only,
            secure,
            expires: (expires != 0).then_some(expires),
            same_site: None,
        },
        partitioned: false,
    })
}

fn flag(text: &str) -> Option<bool> {
    match text {
        "TRUE" => Some(true),
        "FALSE" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookies::{Imported, SameSite, SiteFilter, read_file};

    const NOW: i64 = 1_800_000_000;

    fn collect(text: &str) -> Result<Imported> {
        let mut collector = Collector::new(&SiteFilter::All, NOW);
        read(text, &mut collector)?;
        Ok(collector.imported)
    }

    fn summary(imported: &Imported) -> Vec<(&str, &str, &str, Option<i64>, bool, bool)> {
        imported
            .cookies
            .iter()
            .map(|cookie| {
                (
                    cookie.domain.as_str(),
                    cookie.name.as_str(),
                    cookie.value.as_str(),
                    cookie.expires,
                    cookie.http_only,
                    cookie.secure,
                )
            })
            .collect()
    }

    #[test]
    fn a_json_list_and_a_playwright_state_are_both_read() -> Result<()> {
        let list = r#"[
            {"domain":"a.com","name":"one","value":"1","expirationDate":1900000000.7,
             "httpOnly":true,"secure":true,"sameSite":"Strict"},
            {"domain":"a.com","hostOnly":false,"name":"two","value":"2","expires":-1,
             "sameSite":"no_restriction"},
            {"domain":"a.com","name":"three","value":"3","session":true,"expirationDate":1900000000,
             "sameSite":"Lax","secure":1,"httpOnly":1}
        ]"#;
        let imported = collect(&format!("\u{feff}{list}"))?;
        assert_eq!(
            summary(&imported),
            [
                ("a.com", "one", "1", Some(1_900_000_000), true, true),
                (".a.com", "two", "2", None, false, false),
                ("a.com", "three", "3", None, true, true),
            ]
        );
        let same_site: Vec<_> = imported
            .cookies
            .iter()
            .map(|cookie| cookie.same_site)
            .collect();
        assert_eq!(
            same_site,
            [
                Some(SameSite::Strict),
                Some(SameSite::None),
                Some(SameSite::Lax)
            ]
        );
        let wrapped = collect(&format!(r#"{{"cookies":{list},"origins":[]}}"#))?;
        assert_eq!(wrapped.cookies, imported.cookies);
        Ok(())
    }

    #[test]
    fn json_entries_that_cannot_travel_are_counted() -> Result<()> {
        let imported = collect(
            r#"[
            {"domain":"a.com","name":"ok","value":"v","partitionKey":""},
            {"domain":"a.com","name":"old","value":"v","expires":0},
            {"domain":"a.com","name":"chips","value":"v","partitionKey":"https://top.com"},
            {"domain":"a.com","name":"opaque","value":"v","partitionKeyOpaque":true},
            {"domain":"","name":"no-domain","value":"v"},
            {"domain":"a.com","name":"no-value"},
            {"domain":"a.com","name":"control","value":"a\u0001b"},
            {"domain":".google.com","name":"AEC","value":"v"},
            7
        ]"#,
        )?;
        assert_eq!(imported.cookies.len(), 1);
        assert_eq!(imported.skipped.expired, 1);
        assert_eq!(imported.skipped.partitioned, 2);
        assert_eq!(imported.skipped.unreadable, 4);
        assert_eq!(imported.skipped.device_bound, 1);
        Ok(())
    }

    #[test]
    fn a_netscape_file_is_read_with_its_http_only_lines() -> Result<()> {
        let text = "# Netscape HTTP Cookie File\r\n\r\n\
            .a.com\tTRUE\t/\tTRUE\t1900000000\tone\t1\r\n\
            #HttpOnly_a.com\tFALSE\t/p\tFALSE\t0\ttwo\t2\r\n\
            a.com\tTRUE\t/\tFALSE\t1\tgone\tv\r\n\
            a.com\tFALSE\t/\tFALSE\t0\tempty\t\r\n\
            garbage line\r\n";
        let imported = collect(text)?;
        assert_eq!(
            summary(&imported),
            [
                (".a.com", "one", "1", Some(1_900_000_000), false, true),
                ("a.com", "two", "2", None, true, false),
                ("a.com", "empty", "", None, false, false),
            ]
        );
        assert_eq!(
            imported.cookies.get(1).map(|cookie| cookie.path.as_str()),
            Some("/p")
        );
        assert_eq!(imported.skipped.expired, 1);
        assert_eq!(imported.skipped.unreadable, 1);
        Ok(())
    }

    #[test]
    fn a_file_that_holds_no_cookies_is_refused_without_quoting_it() {
        for text in [
            "",
            "hello secret-value",
            r#"{"secret-value": 1}"#,
            r#"[{"domain":"a.com","value":"secret-value""#,
            r#""secret-value""#,
        ] {
            let error = collect(text).err().map(|error| format!("{error:#}"));
            assert!(error.is_some(), "{text:?}");
            assert!(
                !error.unwrap_or_default().contains("secret-value"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn read_file_applies_the_site_filter() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cookies.txt");
        std::fs::write(
            &path,
            "a.com\tFALSE\t/\tFALSE\t0\tone\t1\nb.com\tFALSE\t/\tFALSE\t0\ttwo\t2\n",
        )?;
        let imported = read_file(&path, &SiteFilter::Only(vec!["b.com".into()]))?;
        assert_eq!(imported.cookies.len(), 1);
        assert_eq!(imported.skipped.total(), 0);
        let error = read_file(&directory.path().join("none"), &SiteFilter::All)
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("Could not read that cookie file."));
        Ok(())
    }
}
