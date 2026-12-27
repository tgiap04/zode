//! The text the devtools panels put on the clipboard, in the forms a browser's
//! own devtools give it, so it pastes into a terminal or a script as is.

use gpui::SharedString;

use crate::devtools::devtools_store::{ConsoleEntry, RequestEntry};

/// The request as a `curl` command for a POSIX shell. Only what was recorded:
/// the page's own headers, never its body or the browser's cookies.
///
/// Every part comes from the page and is pasted into a shell: each is quoted,
/// control characters are dropped so none can drive the terminal, `--url`
/// keeps an address from reading as an option, and `--globoff` keeps curl
/// from expanding `[]` and `{}` in it.
pub(crate) fn curl_command(request: &RequestEntry) -> String {
    let mut parts = vec![format!(
        "curl --globoff --url {}",
        shell_quote(&request.url)
    )];
    if request.method.eq_ignore_ascii_case("HEAD") {
        // `-X HEAD` waits for a body that never comes.
        parts.push("--head".to_string());
    } else if !request.method.eq_ignore_ascii_case("GET") {
        parts.push(format!("-X {}", shell_quote(&request.method)));
    }
    for (name, value) in &request.request_headers {
        parts.push(format!("-H {}", shell_quote(&format!("{name}: {value}"))));
    }
    parts.join(" \\\n  ")
}

/// The request as a `fetch` call, with the same limits as `curl_command`.
pub(crate) fn fetch_snippet(request: &RequestEntry) -> String {
    let headers: serde_json::Map<String, serde_json::Value> = request
        .request_headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string().into()))
        .collect();
    let options = serde_json::json!({ "headers": headers, "method": request.method.as_ref() });
    let url = serde_json::Value::from(request.url.as_ref());
    let options = serde_json::to_string_pretty(&options).unwrap_or_else(|_| "{}".into());
    format!("fetch({url}, {options});")
}

pub(crate) fn headers_text(headers: &[(SharedString, SharedString)]) -> String {
    headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The message as the console shows it in full: its text, then its stack.
pub(crate) fn console_text(entry: &ConsoleEntry) -> String {
    match &entry.stack {
        Some(stack) => format!("{}\n{stack}", entry.text),
        None => entry.text.to_string(),
    }
}

/// The address in a console source, which the page writes as `url:line:column`.
/// Both numbers or neither: one alone may be a port.
pub(crate) fn source_url(source: &str) -> &str {
    let numeric = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    match source.rsplit_once(':') {
        Some((rest, column)) if numeric(column) => match rest.rsplit_once(':') {
            Some((url, line)) if numeric(line) => url,
            _ => source,
        },
        _ => source,
    }
}

fn shell_quote(text: &str) -> String {
    let printable: String = text
        .chars()
        .filter(|character| !character.is_control() && !is_format_character(*character))
        .collect();
    format!("'{}'", printable.replace('\'', r"'\''"))
}

/// Unicode's format characters (category Cf) and line separators: invisible,
/// yet a bidi override can make a pasted command read as another one.
fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devtools::devtools_protocol::RequestKind;

    fn request(method: &str, headers: &[(&str, &str)]) -> RequestEntry {
        RequestEntry {
            id: 1,
            epoch: 0,
            method: method.to_string().into(),
            url: "https://api.test/items?q=it's".into(),
            kind: RequestKind::Fetch,
            request_headers: headers
                .iter()
                .map(|(name, value)| (name.to_string().into(), value.to_string().into()))
                .collect(),
            response_headers: Vec::new(),
            status: Some(200),
            status_assumed: false,
            status_text: "OK".into(),
            error: None,
            size: None,
            start: 0.,
            duration: None,
            has_body: false,
            frames: None,
        }
    }

    #[test]
    fn curl_quotes_everything_the_page_wrote() {
        assert_eq!(
            curl_command(&request("GET", &[])),
            r"curl --globoff --url 'https://api.test/items?q=it'\''s'"
        );
        assert_eq!(
            curl_command(&request("post", &[("x-note", "a 'b'\u{1b}[2J\r")])),
            "curl --globoff --url 'https://api.test/items?q=it'\\''s' \\\n  -X 'post' \\\n  -H 'x-note: a '\\''b'\\''[2J'"
        );
        assert!(curl_command(&request("HEAD", &[])).ends_with("\\\n  --head"));
    }

    #[test]
    fn curl_drops_invisible_characters_that_change_how_it_reads() {
        let command = curl_command(&request(
            "GET",
            &[(
                "x-note",
                "safe\u{202E}txt.exe\u{200B}\u{2066}\u{FEFF}\u{2028}\u{E0041}end",
            )],
        ));
        assert!(
            command.ends_with("-H 'x-note: safetxt.exeend'"),
            "{command}"
        );
        assert!(
            curl_command(&request("GET", &[("accept", "café ✓")])).contains("café ✓"),
            "other text is kept"
        );
    }

    #[test]
    fn fetch_is_valid_javascript_with_json_strings() {
        let snippet = fetch_snippet(&request("PUT", &[("accept", "a\"b")]));
        assert!(
            snippet.starts_with(r#"fetch("https://api.test/items?q=it's", {"#),
            "{snippet}"
        );
        assert!(snippet.contains(r#""accept": "a\"b""#), "{snippet}");
        assert!(snippet.contains(r#""method": "PUT""#), "{snippet}");
        assert!(snippet.ends_with("});"));
    }

    #[test]
    fn a_source_loses_its_line_and_column_only() {
        assert_eq!(
            source_url("https://a.test/app.js:12:5"),
            "https://a.test/app.js"
        );
        assert_eq!(
            source_url("https://a.test:8080/app.js:1:2"),
            "https://a.test:8080/app.js"
        );
        assert_eq!(source_url("https://a.test:8080"), "https://a.test:8080");
        assert_eq!(
            source_url("https://a.test:8080/app.js"),
            "https://a.test:8080/app.js"
        );
        assert_eq!(source_url(""), "");
    }
}
