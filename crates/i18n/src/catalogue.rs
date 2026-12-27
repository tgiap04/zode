use std::fmt::{Display, Write as _};

use anyhow::Result;
use collections::FxHashMap;
use serde::Deserialize;

/// One file of `assets/languages`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalogue {
    /// The language's name in the language itself.
    name: String,
    plural_rule: PluralRule,
    /// English original to translation.
    texts: FxHashMap<String, String>,
    /// The English form for many to the forms of this language.
    #[serde(default)]
    plurals: FxHashMap<String, PluralForms>,
    /// A context to the texts that mean something else there.
    #[serde(default)]
    contexts: FxHashMap<String, FxHashMap<String, String>>,
    /// The names of the command palette.
    #[serde(default)]
    commands: FxHashMap<String, String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PluralRule {
    /// One form for every number: Vietnamese, Japanese, Chinese.
    Same,
    /// One, and the rest: English, German, Spanish.
    One,
    /// Zero and one, and the rest: French.
    ZeroAndOne,
    /// One, few and many by the last digits: Russian, Ukrainian.
    Slavic,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PluralForms {
    Same(String),
    ByCount {
        one: Option<String>,
        few: Option<String>,
        other: String,
    },
}

impl Catalogue {
    pub(crate) fn parse(file: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(file)?)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn text(&self, text: &str) -> Option<&str> {
        self.texts.get(text).map(String::as_str)
    }

    pub(crate) fn text_in_context(&self, context: &str, text: &str) -> Option<&str> {
        self.contexts.get(context)?.get(text).map(String::as_str)
    }

    pub(crate) fn command(&self, name: &str) -> Option<&str> {
        self.commands.get(name).map(String::as_str)
    }

    pub(crate) fn plural(&self, other: &str, count: u64) -> Option<&str> {
        match self.plurals.get(other)? {
            PluralForms::Same(form) => Some(form),
            PluralForms::ByCount { one, few, other } => {
                let form = match self.plural_rule {
                    PluralRule::Same => None,
                    PluralRule::One => (count == 1).then_some(one),
                    PluralRule::ZeroAndOne => (count <= 1).then_some(one),
                    PluralRule::Slavic => match (count % 10, count % 100) {
                        (_, 11..=14) => None,
                        (1, _) => Some(one),
                        (2..=4, _) => Some(few),
                        _ => None,
                    },
                };
                Some(form.and_then(Option::as_deref).unwrap_or(other))
            }
        }
    }
}

/// Puts the values into a template. A value is never read as a template itself, so a
/// branch named `{name}` comes out as it is.
pub(crate) fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut filled = String::with_capacity(template.len() + 16);
    for part in parts(template) {
        match part {
            Part::Text(text) => filled.push_str(text),
            Part::Placeholder(name) => match values.iter().find(|(known, _)| *known == name) {
                Some((_, value)) => {
                    // The alternate form of a `Message` is the translated one.
                    if write!(filled, "{value:#}").is_err() {
                        log::error!("could not write {name:?} into {template:?}");
                    }
                }
                None => {
                    log::error!("no value for {name:?} in {template:?}");
                    filled.push_str(name);
                }
            },
        }
    }
    filled
}

/// The names between braces in a text with placeholders. `{{` and `}}` are braces.
pub fn placeholders(template: &str) -> impl Iterator<Item = &str> {
    parts(template).filter_map(|part| match part {
        Part::Placeholder(name) => Some(name),
        Part::Text(_) => None,
    })
}

enum Part<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

fn parts(template: &str) -> impl Iterator<Item = Part<'_>> {
    let mut rest = template;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let brace = rest.find(['{', '}']).unwrap_or(rest.len());
        let (text, from_brace) = rest.split_at(brace);
        if !text.is_empty() {
            rest = from_brace;
            return Some(Part::Text(text));
        }
        for (doubled, single) in [("{{", "{"), ("}}", "}")] {
            if let Some(after) = from_brace.strip_prefix(doubled) {
                rest = after;
                return Some(Part::Text(single));
            }
        }
        if let Some((name, after)) = from_brace
            .strip_prefix('{')
            .and_then(|after| after.split_once('}'))
        {
            rest = after;
            return Some(Part::Placeholder(name));
        }
        rest = "";
        Some(Part::Text(from_brace))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalogue(rule: &str) -> Catalogue {
        Catalogue::parse(
            format!(
                r#"{{
                    "name": "Test",
                    "plural_rule": "{rule}",
                    "texts": {{ "Open": "open!" }},
                    "contexts": {{ "state": {{ "Open": "is open" }} }},
                    "plurals": {{
                        "{{count}} files": {{ "one": "one", "few": "few", "other": "other" }},
                        "{{count}} lines": "same"
                    }}
                }}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn forms(rule: &str, counts: &[u64]) -> Vec<String> {
        let catalogue = catalogue(rule);
        counts
            .iter()
            .map(|count| {
                catalogue
                    .plural("{count} files", *count)
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn each_plural_rule_picks_its_forms() {
        assert_eq!(forms("same", &[0, 1, 2]), ["other", "other", "other"]);
        assert_eq!(forms("one", &[0, 1, 2]), ["other", "one", "other"]);
        assert_eq!(forms("zero_and_one", &[0, 1, 2]), ["one", "one", "other"]);
        assert_eq!(
            forms("slavic", &[1, 2, 4, 5, 11, 12, 21, 22, 111]),
            [
                "one", "few", "few", "other", "other", "other", "one", "few", "other"
            ]
        );
        assert_eq!(catalogue("one").plural("{count} lines", 1), Some("same"));
        assert_eq!(catalogue("one").plural("{count} words", 1), None);
    }

    #[test]
    fn a_context_has_its_own_translation() {
        let catalogue = catalogue("same");
        assert_eq!(catalogue.text("Open"), Some("open!"));
        assert_eq!(catalogue.text_in_context("state", "Open"), Some("is open"));
        assert_eq!(catalogue.text_in_context("other", "Open"), None);
        assert_eq!(catalogue.text_in_context("state", "Close"), None);
    }

    #[test]
    fn a_file_with_an_unknown_part_is_refused() {
        assert!(
            Catalogue::parse(br#"{"name": "x", "plural_rule": "same", "texts": {}, "text": {}}"#)
                .is_err()
        );
        assert!(Catalogue::parse(br#"{"name": "x", "plural_rule": "two", "texts": {}}"#).is_err());
    }

    #[test]
    fn values_go_where_their_name_is() {
        assert_eq!(
            fill("{b} then {a} then {b}", &[("a", &1), ("b", &"two")]),
            "two then 1 then two"
        );
        assert_eq!(fill("", &[]), "");
        assert_eq!(fill("no value", &[("a", &1)]), "no value");
    }

    #[test]
    fn a_value_is_not_a_template() {
        assert_eq!(
            fill("Xoá {name}?", &[("name", &"{other}"), ("other", &"wrong")]),
            "Xoá {other}?"
        );
    }

    #[test]
    fn braces_are_written_twice() {
        assert_eq!(fill("{{{name}}} and {{}}", &[("name", &"x")]), "{x} and {}");
        assert_eq!(
            placeholders("{{no}} {yes} {{{also}}}").collect::<Vec<_>>(),
            ["yes", "also"]
        );
    }

    #[test]
    fn a_broken_template_still_shows() {
        assert_eq!(fill("half {name", &[("name", &1)]), "half {name");
        assert_eq!(fill("half name}", &[("name", &1)]), "half name}");
        assert_eq!(fill("{unknown}!", &[("name", &1)]), "unknown!");
    }
}
