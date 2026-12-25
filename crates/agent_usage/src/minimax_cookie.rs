//! The cookie a user pastes from MiniMax's console, in either of the shapes a
//! browser gives it. Ported from Orca's `minimax-request-context.ts` (MIT).

use zeroize::Zeroizing;

use crate::usage_secrets::Secret;

/// A value shorter than this is taken for a flag or a locale rather than a
/// secret: taken out of a message it would spoil ordinary words.
const SHORTEST_SECRET: usize = 8;

/// The pairs of a pasted cookie, those of a `Cookie` header first.
pub(crate) struct Cookie(Vec<(String, Secret)>);

impl Cookie {
    pub(crate) fn parse(text: &str) -> Self {
        let header = text.split(';').filter_map(header_pair);
        let mut pairs: Vec<(String, Secret)> = Vec::new();
        // One value to a name, the last given, as a browser's jar keeps it.
        for (name, value) in header.chain(exported_pairs(text)) {
            match pairs.iter_mut().find(|(known, _)| *known == name) {
                Some(pair) => pair.1 = value,
                None => pairs.push((name, value)),
            }
        }
        Self(pairs)
    }

    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.as_str())
    }

    /// The pairs as a `Cookie` header carries them.
    pub(crate) fn header(&self) -> Secret {
        let mut header = Zeroizing::new(String::new());
        for (name, value) in &self.0 {
            if !header.is_empty() {
                header.push_str("; ");
            }
            header.push_str(name);
            header.push('=');
            header.push_str(value);
        }
        header
    }

    /// `text` with every secret value of the cookie taken out of it. All are
    /// found before any is taken out, so that none taken out first leaves a
    /// part of another behind.
    pub(crate) fn redact(&self, text: &str) -> String {
        let mut covered = vec![false; text.len()];
        let secrets = self
            .0
            .iter()
            .filter(|(name, value)| name == "_token" || value.len() >= SHORTEST_SECRET);
        for (_, value) in secrets {
            for (start, _) in text.char_indices() {
                if text[start..].starts_with(value.as_str())
                    && let Some(stretch) = covered.get_mut(start..start + value.len())
                {
                    stretch.fill(true);
                }
            }
        }
        let mut redacted = String::with_capacity(text.len());
        let mut hiding = false;
        for (index, character) in text.char_indices() {
            let covered = covered.get(index) == Some(&true);
            if !covered {
                redacted.push(character);
            } else if !hiding {
                redacted.push_str("[redacted]");
            }
            hiding = covered;
        }
        redacted
    }
}

fn pair(name: &str, value: &str) -> Option<(String, Secret)> {
    (!value.is_empty()).then(|| (name.to_string(), Zeroizing::new(value.to_string())))
}

/// `name=value`, with or without the header's own name before it.
fn header_pair(part: &str) -> Option<(String, Secret)> {
    let part = part.trim();
    let part = match part.get(..7) {
        Some(start) if start.eq_ignore_ascii_case("cookie:") => part[7..].trim_start(),
        _ => part,
    };
    let (name, value) = part.split_once('=')?;
    let name = name.trim();
    let is_token = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&byte));
    is_token.then(|| pair(name, value.trim())).flatten()
}

/// `name: "value"`, as a browser's storage view copies a cookie.
fn exported_pairs(text: &str) -> impl Iterator<Item = (String, Secret)> {
    let starts = std::iter::once(0).chain(
        text.char_indices()
            .filter(|(_, character)| *character == ';' || character.is_whitespace())
            .map(|(index, character)| index + character.len_utf8()),
    );
    starts.filter_map(|start| {
        let rest = &text[start..];
        let end = rest.find(|character: char| {
            !(character.is_ascii_alphanumeric() || "_.-".contains(character))
        })?;
        let (name, rest) = rest.split_at(end);
        let rest = rest.trim_start().strip_prefix(':')?.trim_start();
        let rest = rest.strip_prefix(['"', '\''])?;
        let value = &rest[..rest.find(['"', '\''])?];
        if name.is_empty() {
            return None;
        }
        pair(name, value.trim())
    })
}
