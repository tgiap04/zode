use gpui::http_client::{Host, Url};

/// Where text that is not an address is searched for when the setting is empty
/// or is not itself an address.
pub(crate) const DEFAULT_SEARCH_URL: &str = "https://duckduckgo.com/?q=%s";

/// Whether a page may be shown at, or sent to, `url` because a page or a link
/// asked for it: the web, or a blank page. Typed addresses go through
/// `resolve_address_input`, which also lets a person open a local file.
pub(crate) fn is_page_url(url: &str) -> bool {
    is_web_url(url) || url.trim().eq_ignore_ascii_case("about:blank")
}

/// Whether `url` is an http or https address.
pub(crate) fn is_web_url(url: &str) -> bool {
    let lowercase = url.trim_start().to_ascii_lowercase();
    lowercase.starts_with("http://") || lowercase.starts_with("https://")
}

/// The id of the extension `url` is a page of.
pub(crate) fn extension_of(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("chrome-extension://")?;
    let id = rest.split(['/', '?', '#']).next()?;
    (!id.is_empty()).then_some(id)
}

/// Whether two addresses share scheme, host and port, a default port
/// counting as the one it stands for.
pub(crate) fn same_origin(first: &str, second: &str) -> bool {
    match (Url::parse(first.trim()), Url::parse(second.trim())) {
        (Ok(first), Ok(second)) => {
            let origin = first.origin();
            origin.is_tuple() && origin == second.origin()
        }
        _ => false,
    }
}

/// Whether `url` reaches this machine or its local network, which a request
/// a page named must not make the app call. One that cannot be read counts.
pub(crate) fn is_private_network_url(url: &str) -> bool {
    let Ok(url) = Url::parse(url.trim()) else {
        return true;
    };
    match url.host() {
        Some(Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
        }
        Some(Host::Ipv4(address)) => is_private_ipv4(address),
        Some(Host::Ipv6(address)) => {
            let first = address.segments()[0];
            address.is_loopback()
                || address.is_unspecified()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || address.to_ipv4_mapped().is_some_and(is_private_ipv4)
        }
        None => true,
    }
}

fn is_private_ipv4(address: std::net::Ipv4Addr) -> bool {
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_unspecified()
}

/// Whether a saved address may be loaded again: anything a person could have
/// typed, which is what `resolve_address_input` produces.
pub(crate) fn is_restorable_url(url: &str) -> bool {
    has_known_scheme(url)
}

/// What typing into the address bar should load.
///
/// Returns `None` for empty input. A bare host gets a scheme, a local address
/// gets `http` because dev servers rarely serve TLS, and anything that cannot be
/// an address is searched for with `search_url` (`%s` marks the query).
pub fn resolve_address_input(input: &str, search_url: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if has_known_scheme(input) {
        return Some(input.to_string());
    }
    if !input.contains(char::is_whitespace) {
        let authority = input.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some(host) = host_of(authority) {
            if is_local_host(host) {
                return Some(format!("http://{input}"));
            }
            if looks_like_public_host(host) {
                return Some(format!("https://{input}"));
            }
        }
    }
    Some(search_for(input, search_url))
}

fn has_known_scheme(input: &str) -> bool {
    const SCHEMES: [&str; 5] = ["http://", "https://", "file://", "about:", "view-source:"];
    let lowercase = input.to_ascii_lowercase();
    SCHEMES.iter().any(|scheme| lowercase.starts_with(scheme))
}

/// The host of `host[:port]` or `[ipv6][:port]`, or `None` when the port is not a number.
fn host_of(authority: &str) -> Option<&str> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port_is_valid = port.is_none_or(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    (!host.is_empty() && port_is_valid).then_some(host)
}

fn is_local_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().is_ok()
}

fn looks_like_public_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let Some(top_level) = labels.last() else {
        return false;
    };
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        && top_level.len() >= 2
        && top_level
            .chars()
            .all(|character| character.is_ascii_alphabetic())
}

fn search_for(query: &str, search_url: &str) -> String {
    let encoded = percent_encode(query);
    // A relative or empty address would "search" inside the current page.
    let search_url = if is_web_url(search_url) {
        search_url
    } else {
        DEFAULT_SEARCH_URL
    };
    if search_url.contains("%s") {
        search_url.replace("%s", &encoded)
    } else {
        format!("{search_url}{encoded}")
    }
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            encoded.push('%');
            encoded.push(HEX[usize::from(byte >> 4)] as char);
            encoded.push(HEX[usize::from(byte & 0x0F)] as char);
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = "https://duckduckgo.com/?q=%s";

    #[test]
    fn an_origin_is_scheme_host_and_port() {
        assert!(same_origin("https://a.test/x?y", "https://A.test:443/z"));
        assert!(!same_origin("https://a.test/", "http://a.test/"));
        assert!(!same_origin("https://a.test/", "https://b.a.test/"));
        assert!(!same_origin("http://a.test:8080/", "http://a.test/"));
        assert!(!same_origin("about:blank", "about:blank"));
        assert!(!same_origin("not an address", "https://a.test/"));
    }

    #[test]
    fn local_and_private_addresses_are_known() {
        for url in [
            "http://localhost:3000/",
            "http://api.localhost/",
            "http://printer.local/",
            "http://127.0.0.1/",
            "http://127.8.9.1/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://LOCALHOST./",
            "nonsense",
        ] {
            assert!(is_private_network_url(url), "{url}");
        }
        for url in [
            "https://example.com/",
            "http://172.32.0.1/",
            "http://8.8.8.8/",
            "http://[2001:db8::1]/",
            "https://localhost.example.com/",
        ] {
            assert!(!is_private_network_url(url), "{url}");
        }
    }

    fn resolve(input: &str) -> Option<String> {
        resolve_address_input(input, SEARCH)
    }

    #[test]
    fn empty_and_blank_input_load_nothing() {
        assert_eq!(resolve(""), None);
        assert_eq!(resolve("   "), None);
    }

    #[test]
    fn urls_with_a_scheme_are_kept() {
        assert_eq!(
            resolve("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1".into())
        );
        assert_eq!(
            resolve("  http://example.com  "),
            Some("http://example.com".into())
        );
        assert_eq!(resolve("about:blank"), Some("about:blank".into()));
        assert_eq!(
            resolve("file:///tmp/index.html"),
            Some("file:///tmp/index.html".into())
        );
    }

    #[test]
    fn local_addresses_get_http() {
        assert_eq!(
            resolve("localhost:3000"),
            Some("http://localhost:3000".into())
        );
        assert_eq!(resolve("localhost"), Some("http://localhost".into()));
        assert_eq!(
            resolve("127.0.0.1:8080/api"),
            Some("http://127.0.0.1:8080/api".into())
        );
        assert_eq!(resolve("0.0.0.0:5173"), Some("http://0.0.0.0:5173".into()));
        assert_eq!(resolve("[::1]:4000"), Some("http://[::1]:4000".into()));
        assert_eq!(
            resolve("192.168.1.20:3000"),
            Some("http://192.168.1.20:3000".into())
        );
    }

    #[test]
    fn bare_hosts_get_https() {
        assert_eq!(resolve("example.com"), Some("https://example.com".into()));
        assert_eq!(resolve("docs.rs/wry"), Some("https://docs.rs/wry".into()));
        assert_eq!(
            resolve("my-app.test:8443"),
            Some("https://my-app.test:8443".into())
        );
    }

    #[test]
    fn anything_else_is_searched_for() {
        assert_eq!(
            resolve("rust borrow checker"),
            Some("https://duckduckgo.com/?q=rust%20borrow%20checker".into())
        );
        assert_eq!(resolve("wry"), Some("https://duckduckgo.com/?q=wry".into()));
        assert_eq!(
            resolve("a&b=c"),
            Some("https://duckduckgo.com/?q=a%26b%3Dc".into())
        );
    }

    #[test]
    fn a_search_url_without_a_placeholder_gets_the_query_appended() {
        assert_eq!(
            resolve_address_input("wry", "https://example.com/search?q="),
            Some("https://example.com/search?q=wry".into())
        );
    }

    #[test]
    fn an_empty_or_schemeless_search_address_uses_the_default() {
        for search_url in [
            "",
            "  ",
            "search?q=%s",
            "javascript:alert(%s)",
            "ftp://x.test/%s",
        ] {
            assert_eq!(
                resolve_address_input("wry", search_url),
                Some("https://duckduckgo.com/?q=wry".into()),
                "for {search_url:?}"
            );
        }
    }

    #[test]
    fn only_the_web_and_a_blank_page_are_page_urls() {
        assert!(is_page_url("https://example.com"));
        assert!(is_page_url("HTTP://example.com"));
        assert!(is_page_url("about:blank"));
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:config",
            "view-source:https://example.com",
            "",
            "example.com",
        ] {
            assert!(!is_page_url(url), "{url}");
        }
    }

    #[test]
    fn a_saved_address_is_restored_only_if_a_person_could_have_typed_it() {
        assert!(is_restorable_url("https://example.com"));
        assert!(is_restorable_url("file:///tmp/a.html"));
        assert!(!is_restorable_url("javascript:alert(1)"));
        assert!(!is_restorable_url("data:text/html,hi"));
    }
}
