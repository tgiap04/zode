//! What the capture script inside a page sends to its tab.
//!
//! Any frame of a page can post to the webview's IPC channel, so nothing here
//! is trusted: a message without the page's token is not ours, a message is
//! refused whole when it is too large or is not JSON, an entry
//! that does not read as a known kind is skipped, and every string is cut to a
//! cap again, whatever the script promised.

use serde::Deserialize;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) const DEVTOOLS_PREFIX: &str = "zode:devtools:";
pub(crate) const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub(crate) const MAX_TEXT_BYTES: usize = 2 * 1024;
const MAX_STACK_BYTES: usize = 4 * 1024;
const MAX_URL_BYTES: usize = 2 * 1024;
// Kept small: a tab holds up to 500 requests, each with two header lists.
const MAX_HEADERS: usize = 32;
const MAX_HEADER_BYTES: usize = 256;
/// Stands in `capture.js` for the page's token until the script is injected.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
const TOKEN_PLACEHOLDER: &str = "__ZODE_DEVTOOLS_TOKEN__";

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DevtoolsBatch {
    /// Entries the page threw away to stay inside its budget.
    pub(crate) dropped: u64,
    /// The document that sent it, chosen at random by each one: a page that
    /// was navigated away from may still send after the next one started.
    pub(crate) document: Option<u64>,
    pub(crate) entries: Vec<DevtoolsEntry>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConsoleLevel {
    Error,
    Warn,
    Info,
    Log,
    Debug,
}

/// What started a request, as far as the page can tell.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RequestKind {
    Fetch,
    Xhr,
    #[serde(rename = "websocket")]
    WebSocket,
    Document,
    Script,
    Stylesheet,
    Image,
    Font,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum VitalName {
    Lcp,
    Cls,
    Inp,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum DevtoolsEntry {
    Console {
        level: ConsoleLevel,
        text: String,
        #[serde(default)]
        stack: Option<String>,
        #[serde(default)]
        source: Option<String>,
        time: f64,
    },
    RequestStart {
        id: u64,
        method: String,
        url: String,
        #[serde(rename = "type")]
        request_kind: RequestKind,
        #[serde(default)]
        headers: Vec<(String, String)>,
        time: f64,
    },
    RequestEnd {
        id: u64,
        #[serde(default)]
        status: u16,
        #[serde(default)]
        status_text: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
        #[serde(default)]
        size: Option<u64>,
        time: f64,
        /// Why the request failed, for one that never got a response.
        #[serde(default)]
        error: Option<String>,
        /// Whether the page kept the body, so the tab may ask for it.
        #[serde(default)]
        has_body: bool,
        /// Frames sent and received, for a WebSocket.
        #[serde(default)]
        frames: Option<u64>,
    },
    /// A resource the page loaded without a script asking: an image, a
    /// stylesheet, the document itself.
    Resource {
        url: String,
        #[serde(rename = "type")]
        request_kind: RequestKind,
        start: f64,
        duration: f64,
        #[serde(default)]
        size: Option<u64>,
    },
    Vital {
        name: VitalName,
        value: f64,
    },
    LongTask {
        duration: f64,
    },
    Navigation {
        dns: f64,
        connect: f64,
        ttfb: f64,
        dom_content_loaded: f64,
        load: f64,
    },
}

/// A token no page can guess, given to one page's capture script only. A
/// frame from another origin cannot read the script's closure, so it cannot
/// pass its own messages off as the capture's.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn new_page_token() -> String {
    use std::hash::BuildHasher as _;
    // Each `RandomState` is keyed from the system's randomness.
    let random = || std::collections::hash_map::RandomState::new().hash_one(0u8);
    format!("{:016x}{:016x}", random(), random())
}

/// The capture script with `token` in place, for one page.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn capture_script(source: &str, token: &str) -> String {
    source.replace(TOKEN_PLACEHOLDER, token)
}

/// Whether `message` claims to come from a capture script, whatever its token.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn is_devtools_message(message: &str) -> bool {
    message.starts_with(DEVTOOLS_PREFIX)
}

/// The batch a message from the page's own capture script carries, or `None`
/// for any other message, one with another token included.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn batch_text<'a>(message: &'a str, token: &str) -> Option<&'a str> {
    if token.is_empty() {
        return None;
    }
    message
        .strip_prefix(DEVTOOLS_PREFIX)?
        .strip_prefix(token)?
        .strip_prefix(':')
}

/// Reads one IPC message. `None` for a message that is not ours at all;
/// `Some(Err)` for one that is ours but cannot be read.
#[cfg(test)]
pub(crate) fn parse_message(message: &str, token: &str) -> Option<anyhow::Result<DevtoolsBatch>> {
    Some(parse_batch(batch_text(message, token)?))
}

pub(crate) fn parse_batch(body: &str) -> anyhow::Result<DevtoolsBatch> {
    anyhow::ensure!(
        body.len() <= MAX_MESSAGE_BYTES,
        "a devtools message of {} bytes is over the {MAX_MESSAGE_BYTES}-byte limit",
        body.len()
    );
    #[derive(Deserialize)]
    struct RawBatch {
        #[serde(default)]
        dropped: u64,
        #[serde(default)]
        document: Option<u64>,
        #[serde(default)]
        entries: Vec<serde_json::Value>,
    }
    let raw: RawBatch = serde_json::from_str(body)?;
    let entries = raw
        .entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<DevtoolsEntry>(entry).ok())
        .filter_map(sanitized)
        .collect();
    Ok(DevtoolsBatch {
        dropped: raw.dropped,
        document: raw.document,
        entries,
    })
}

/// Cuts every string to its cap and refuses numbers no clock gives.
fn sanitized(mut entry: DevtoolsEntry) -> Option<DevtoolsEntry> {
    match &mut entry {
        DevtoolsEntry::Console {
            text,
            stack,
            source,
            time,
            ..
        } => {
            cut(text, MAX_TEXT_BYTES);
            if let Some(stack) = stack {
                cut(stack, MAX_STACK_BYTES);
            }
            if let Some(source) = source {
                cut(source, MAX_URL_BYTES);
            }
            finite(*time)?;
        }
        DevtoolsEntry::RequestStart {
            method,
            url,
            headers,
            time,
            ..
        } => {
            cut(method, 16);
            cut(url, MAX_URL_BYTES);
            cut_headers(headers);
            finite(*time)?;
        }
        DevtoolsEntry::RequestEnd {
            status_text,
            headers,
            time,
            error,
            ..
        } => {
            cut(status_text, 128);
            cut_headers(headers);
            if let Some(error) = error {
                cut(error, MAX_TEXT_BYTES);
            }
            finite(*time)?;
        }
        DevtoolsEntry::Resource {
            url,
            start,
            duration,
            ..
        } => {
            cut(url, MAX_URL_BYTES);
            finite(*start)?;
            finite(*duration)?;
        }
        DevtoolsEntry::Vital { value, .. } => {
            finite(*value)?;
        }
        DevtoolsEntry::LongTask { duration } => {
            finite(*duration)?;
        }
        DevtoolsEntry::Navigation {
            dns,
            connect,
            ttfb,
            dom_content_loaded,
            load,
        } => {
            for value in [*dns, *connect, *ttfb, *dom_content_loaded, *load] {
                finite(value)?;
            }
        }
    }
    Some(entry)
}

fn finite(value: f64) -> Option<()> {
    value.is_finite().then_some(())
}

fn cut_headers(headers: &mut Vec<(String, String)>) {
    headers.truncate(MAX_HEADERS);
    for (name, value) in headers {
        cut(name, 128);
        cut(value, MAX_HEADER_BYTES);
    }
}

/// Cuts `text` to at most `max` bytes on a character boundary, marking the cut.
pub(crate) fn cut(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push('…');
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef";

    fn message(body: &str) -> String {
        format!("{DEVTOOLS_PREFIX}{TOKEN}:{body}")
    }

    fn parse_message(message: &str) -> Option<anyhow::Result<DevtoolsBatch>> {
        super::parse_message(message, TOKEN)
    }

    #[test]
    fn a_batch_of_known_entries_is_read() {
        let batch = parse_message(&message(
            r#"{"dropped":3,"entries":[
                {"kind":"console","level":"warn","text":"careful","time":12.5},
                {"kind":"request-start","id":1,"method":"GET","url":"https://a.test/x","type":"fetch","time":1},
                {"kind":"request-end","id":1,"status":404,"time":9,"has_body":true},
                {"kind":"vital","name":"lcp","value":1200}
            ]}"#,
        ))
        .expect("ours")
        .expect("readable");
        assert_eq!(batch.dropped, 3);
        assert_eq!(batch.entries.len(), 4);
        assert!(matches!(
            &batch.entries[0],
            DevtoolsEntry::Console { level: ConsoleLevel::Warn, text, .. } if text == "careful"
        ));
    }

    #[test]
    fn other_messages_are_not_ours() {
        assert!(parse_message("zode:page-clicked").is_none());
        assert!(parse_message("{\"entries\":[]}").is_none());
    }

    #[test]
    fn a_message_without_the_pages_token_is_not_ours() {
        let body = r#"{"entries":[{"kind":"long-task","duration":60}]}"#;
        assert!(parse_message(&format!("{DEVTOOLS_PREFIX}{body}")).is_none());
        assert!(parse_message(&format!("{DEVTOOLS_PREFIX}guessed:{body}")).is_none());
        assert!(parse_message(&format!("{DEVTOOLS_PREFIX}{TOKEN}{body}")).is_none());
        assert!(
            super::parse_message(&format!("{DEVTOOLS_PREFIX}:{body}"), "").is_none(),
            "an empty token matches nothing"
        );
        assert!(is_devtools_message(&format!(
            "{DEVTOOLS_PREFIX}guessed:{body}"
        )));
        assert!(parse_message(&message(body)).is_some());
    }

    #[test]
    fn each_page_gets_its_own_token_in_its_script() {
        let first = new_page_token();
        let second = new_page_token();
        assert_eq!(first.len(), 32);
        assert_ne!(first, second);
        let script = capture_script(include_str!("capture.js"), &first);
        assert!(script.contains(&first));
        assert!(!script.contains(TOKEN_PLACEHOLDER));
    }

    #[test]
    fn a_batch_names_the_document_that_sent_it() {
        let batch = parse_message(&message(r#"{"document":42,"entries":[]}"#))
            .expect("ours")
            .expect("readable");
        assert_eq!(batch.document, Some(42));
    }

    #[test]
    fn a_message_over_the_limit_or_not_json_is_refused() {
        let huge = message(&format!(
            r#"{{"entries":[{{"kind":"console","level":"log","text":"{}","time":0}}]}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        ));
        assert!(parse_message(&huge).expect("ours").is_err());
        assert!(parse_message(&message("not json")).expect("ours").is_err());
    }

    #[test]
    fn unknown_or_malformed_entries_are_skipped_and_the_rest_kept() {
        let batch = parse_message(&message(
            r#"{"entries":[
                {"kind":"mystery","payload":1},
                {"kind":"console","level":"shout","text":"bad level","time":0},
                {"kind":"console","level":"log","text":"kept","time":0},
                {"kind":"request-start","id":-1,"method":"GET","url":"u","type":"fetch","time":0},
                "a string"
            ]}"#,
        ))
        .expect("ours")
        .expect("readable");
        assert_eq!(batch.entries.len(), 1);
    }

    #[test]
    fn an_unknown_request_type_reads_as_other() {
        let batch = parse_message(&message(
            r#"{"entries":[{"kind":"resource","url":"u","type":"beacon","start":0,"duration":1}]}"#,
        ))
        .expect("ours")
        .expect("readable");
        assert!(matches!(
            batch.entries[0],
            DevtoolsEntry::Resource {
                request_kind: RequestKind::Other,
                ..
            }
        ));
    }

    #[test]
    fn strings_are_cut_again_whatever_the_page_sent() {
        let long = "é".repeat(MAX_TEXT_BYTES);
        let headers: Vec<String> = (0..40)
            .map(|index| format!(r#"["h{index}","{}"]"#, "v".repeat(1000)))
            .collect();
        let body = format!(
            r#"{{"entries":[
                {{"kind":"console","level":"log","text":"{long}","time":0}},
                {{"kind":"request-start","id":1,"method":"GET","url":"u","type":"xhr","time":0,"headers":[{}]}}
            ]}}"#,
            headers.join(",")
        );
        let batch = parse_message(&message(&body))
            .expect("ours")
            .expect("readable");
        let DevtoolsEntry::Console { text, .. } = &batch.entries[0] else {
            panic!("console entry first");
        };
        assert!(text.len() <= MAX_TEXT_BYTES);
        assert!(text.ends_with('…'));
        let DevtoolsEntry::RequestStart { headers, .. } = &batch.entries[1] else {
            panic!("request entry second");
        };
        assert_eq!(headers.len(), 32);
        assert!(
            headers.iter().all(|(_, value)| value.len() <= 256),
            "a tab's worst case stays a few megabytes"
        );
    }

    #[test]
    fn numbers_no_clock_gives_are_refused() {
        // A page's `Infinity` and `NaN` reach JSON as `null`: that entry goes.
        let batch = parse_message(&message(
            r#"{"entries":[{"kind":"long-task","duration":null},{"kind":"long-task","duration":60}]}"#,
        ))
        .expect("ours")
        .expect("readable");
        assert_eq!(
            batch.entries,
            vec![DevtoolsEntry::LongTask { duration: 60.0 }]
        );
        // A number too large for a float is refused with its whole message.
        assert!(
            parse_message(&message(
                r#"{"entries":[{"kind":"long-task","duration":1e400}]}"#
            ))
            .expect("ours")
            .is_err()
        );
    }

    #[test]
    fn cutting_keeps_short_text_and_lands_on_a_character_boundary() {
        let mut short = "fine".to_string();
        cut(&mut short, 10);
        assert_eq!(short, "fine");
        let mut wide = "ééééé".to_string();
        cut(&mut wide, 6);
        assert!(wide.len() <= 6);
        assert!(wide.ends_with('…'));
    }
}
