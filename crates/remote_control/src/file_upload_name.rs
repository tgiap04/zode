//! What the name of an uploaded file becomes on the host.
//!
//! The path the host answers with is put into an agent's prompt and may reach
//! a shell, so the name keeps only what cannot mean anything there: letters and
//! digits of any script, `.`, `-` and `_`. Everything else becomes a dash.

/// The longest name kept, in UTF-8 bytes: well under every file system's limit
/// once the folders above it are added.
const MAX_NAME_BYTES: usize = 100;

/// The longest extension, dot included, kept apart when a name is cut. A longer
/// one is cut with the rest of the name.
const MAX_EXTENSION_BYTES: usize = 16;

const FALLBACK_NAME: &str = "upload";

/// Windows device names, which open a device instead of a file whatever the
/// extension. Refused on every system so the rule is one. `CONIN$` and
/// `CONOUT$` cannot survive cleaning; they are listed so the list is whole.
const RESERVED_STEMS: [&str; 32] = [
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3",
    "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// The name a file is stored under: the last component of what the device
/// called it, with every character but letters, digits, `.`, `-` and `_` made a
/// dash, runs of dashes made one, no leading dots or dashes, no trailing dots or
/// dashes, at most 100 bytes keeping a short extension, and an `_` before a
/// Windows device name. Never empty.
pub(crate) fn sanitize_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut cleaned = String::with_capacity(last.len());
    for c in last.chars() {
        let kept = if c.is_alphanumeric() || matches!(c, '.' | '_') {
            c
        } else {
            '-'
        };
        if !(kept == '-' && cleaned.ends_with('-')) {
            cleaned.push(kept);
        }
    }
    let cleaned = trim_edges(cleaned.trim_start_matches(['.', '-']));
    if cleaned.is_empty() {
        return FALLBACK_NAME.to_string();
    }
    // Judged on the name as it will be stored: cutting can leave a device name.
    let fitted = fit(cleaned, MAX_NAME_BYTES);
    if is_reserved(&fitted) {
        format!("_{}", fit(cleaned, MAX_NAME_BYTES - 1))
    } else {
        fitted
    }
}

/// Without the trailing dots and dashes Windows would drop or that read as an
/// unfinished name.
fn trim_edges(name: &str) -> &str {
    name.trim_end_matches(['.', '-'])
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    RESERVED_STEMS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
}

/// `name` in at most `budget` bytes, cut on a character boundary, keeping its
/// extension when that is short.
fn fit(name: &str, budget: usize) -> String {
    if name.len() <= budget {
        return name.to_string();
    }
    let extension = name
        .rfind('.')
        .map(|dot| &name[dot..])
        .filter(|extension| extension.len() <= MAX_EXTENSION_BYTES);
    let fitted = match extension {
        Some(extension) => {
            let stem = &name[..name.len() - extension.len()];
            format!("{}{extension}", cut(stem, budget - extension.len()))
        }
        None => cut(name, budget).to_string(),
    };
    trim_edges(&fitted).to_string()
}

fn cut(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
