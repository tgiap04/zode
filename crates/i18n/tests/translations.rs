//! Compares the texts in the source with the files in `assets/languages`.
//!
//! `script/check-translations <language>` prints what this finds.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use serde_json::{Map, Value};

/// Languages that must have every text.
const COMPLETE_LANGUAGES: &[&str] = &["vi"];

#[derive(Default)]
struct Texts {
    plain: BTreeSet<String>,
    with_values: BTreeSet<String>,
    /// The form for many to the form for one.
    plural: BTreeMap<String, String>,
    /// Pairs of a context and a text.
    in_context: BTreeSet<(String, String)>,
    /// What the look-up cannot work with.
    problems: Vec<String>,
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository")
}

fn is_test_file(file: &Path) -> bool {
    file.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        let name = name.strip_suffix(".rs").unwrap_or(&name);
        name == "tests" || name == "test" || name.ends_with("_tests") || name.ends_with("_test")
    })
}

fn texts_in_source() -> Texts {
    let mut texts = Texts::default();
    let crates = repository().join("crates");
    for entry in walkdir::WalkDir::new(&crates) {
        let entry = entry.expect("a readable source folder");
        let file = entry.path();
        let in_crate = file.strip_prefix(&crates).expect("below crates");
        if file.extension().is_none_or(|extension| extension != "rs")
            || in_crate.starts_with("i18n")
            || is_test_file(in_crate)
        {
            continue;
        }
        let source = std::fs::read_to_string(file).expect("a readable source file");
        let has_settings = in_crate.starts_with("settings_ui");
        if !has_settings && !source.contains("i18n") {
            continue;
        }
        let tokens = source
            .parse::<TokenStream>()
            .unwrap_or_else(|error| panic!("{}: {error}", in_crate.display()));
        texts.collect(tokens, in_crate, has_settings);
    }
    texts
}

impl Texts {
    fn collect(&mut self, tokens: TokenStream, file: &Path, has_settings: bool) {
        let tokens = tokens.into_iter().collect::<Vec<_>>();
        for (index, token) in tokens.iter().enumerate() {
            if let TokenTree::Group(group) = token {
                if !is_test_module(&tokens[..index]) {
                    self.collect(group.stream(), file, has_settings);
                }
                continue;
            }
            let TokenTree::Ident(name) = token else {
                continue;
            };
            let name = name.to_string();
            let previous = index.checked_sub(1).and_then(|index| tokens.get(index));
            if is_punctuation(previous, '.') || is_identifier(previous, "fn") {
                continue;
            }
            match tokens.get(index + 1) {
                Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
                    self.collect_call(&name, group, file, has_settings);
                }
                Some(TokenTree::Punct(punctuation)) if punctuation.as_char() == '!' => {
                    if let Some(TokenTree::Group(group)) = tokens.get(index + 2) {
                        self.collect_macro(&name, group, file);
                    }
                }
                Some(TokenTree::Punct(punctuation))
                    if has_settings
                        && punctuation.as_char() == ':'
                        && ["title", "description", "button_text"].contains(&name.as_str()) =>
                {
                    self.plain.extend(field_text(&tokens[index + 2..]));
                }
                _ => {}
            }
        }
    }

    fn collect_call(&mut self, name: &str, group: &Group, file: &Path, has_settings: bool) {
        let literals = literals_in(group);
        match name {
            // A function of the same name that takes something else.
            "mark" if arguments(group).len() == 2 => {}
            "t" | "mark" => match literals.as_slice() {
                [text] => {
                    self.plain.insert(text.clone());
                }
                _ => self.problem(file, format!("{name}({group}) needs one literal")),
            },
            "t_context" => match literals.as_slice() {
                [context, text] => {
                    self.in_context.insert((context.clone(), text.clone()));
                }
                _ => self.problem(file, format!("{name}({group}) needs two literals")),
            },
            "SectionHeader" if has_settings => self.plain.extend(literals),
            _ => {}
        }
    }

    fn collect_macro(&mut self, name: &str, group: &Group, file: &Path) {
        let known = names_of_values(group);
        let literals = literals_before_values(group);
        match (name, literals.as_slice()) {
            ("tr" | "tr_message", [text]) => {
                self.check_placeholders(file, text, &known);
                self.with_values.insert(text.clone());
            }
            ("tr_plural", [one, other]) => {
                let known = known
                    .into_iter()
                    .chain(["count".to_string()])
                    .collect::<BTreeSet<_>>();
                self.check_placeholders(file, one, &known);
                self.check_placeholders(file, other, &known);
                if self
                    .plural
                    .insert(other.clone(), one.clone())
                    .is_some_and(|earlier| earlier != *one)
                {
                    self.problem(file, format!("{other:?} has two forms for one"));
                }
            }
            ("tr" | "tr_message" | "tr_plural", _) => {
                self.problem(file, format!("{name}!{group} is not understood"));
            }
            _ => {}
        }
    }

    fn check_placeholders(&mut self, file: &Path, text: &str, known: &BTreeSet<String>) {
        for name in i18n::placeholders(text) {
            if !known.contains(name) {
                self.problem(file, format!("{text:?} has no value for {{{name}}}"));
            }
        }
    }

    fn problem(&mut self, file: &Path, problem: String) {
        self.problems.push(format!("{}: {problem}", file.display()));
    }
}

fn is_punctuation(token: Option<&TokenTree>, wanted: char) -> bool {
    matches!(token, Some(TokenTree::Punct(punctuation)) if punctuation.as_char() == wanted)
}

fn is_identifier(token: Option<&TokenTree>, wanted: &str) -> bool {
    matches!(token, Some(TokenTree::Ident(identifier)) if identifier == wanted)
}

/// Whether what comes next is the body of a `#[cfg(test)] mod tests`.
fn is_test_module(before: &[TokenTree]) -> bool {
    matches!(
        before,
        [.., TokenTree::Group(attribute), TokenTree::Ident(keyword), TokenTree::Ident(_)]
            if keyword == "mod" && attribute.stream().to_string().replace(' ', "") == "cfg(test)"
    )
}

fn text_of(token: &TokenTree) -> Option<String> {
    let TokenTree::Literal(literal) = token else {
        return None;
    };
    syn::parse_str::<syn::LitStr>(&literal.to_string())
        .ok()
        .map(|literal| literal.value())
}

/// The text of `title: "Font".into()` or `description: Some("Its name".into())`.
fn field_text(value: &[TokenTree]) -> Option<String> {
    match value {
        [TokenTree::Ident(some), TokenTree::Group(group), ..] if some == "Some" => {
            text_of(&group.stream().into_iter().next()?)
        }
        [value, ..] => text_of(value),
        [] => None,
    }
}

/// The arguments of a call when all of them are texts, or nothing.
fn literals_in(group: &Group) -> Vec<String> {
    let mut literals = Vec::new();
    for token in group.stream() {
        match text_of(&token) {
            Some(text) => literals.push(text),
            None if is_punctuation(Some(&token), ',') => {}
            None => return Vec::new(),
        }
    }
    literals
}

fn arguments(group: &Group) -> Vec<Vec<TokenTree>> {
    let mut arguments = vec![Vec::new()];
    for token in group.stream() {
        if is_punctuation(Some(&token), ',') {
            arguments.push(Vec::new());
        } else if let Some(argument) = arguments.last_mut() {
            argument.push(token);
        }
    }
    if arguments.last().is_some_and(Vec::is_empty) {
        arguments.pop();
    }
    arguments
}

fn names_of_values(group: &Group) -> BTreeSet<String> {
    arguments(group)
        .iter()
        .filter_map(|argument| match argument.as_slice() {
            [TokenTree::Ident(name)] => Some(name.to_string()),
            [TokenTree::Ident(name), equals, _, ..] if is_punctuation(Some(equals), '=') => {
                Some(name.to_string())
            }
            _ => None,
        })
        .collect()
}

fn literals_before_values(group: &Group) -> Vec<String> {
    arguments(group)
        .iter()
        .filter_map(|argument| match argument.as_slice() {
            [token] => text_of(token),
            _ => None,
        })
        .collect()
}

fn language_file(code: &str) -> Map<String, Value> {
    let file = repository().join(format!("assets/languages/{code}.json"));
    let text = std::fs::read_to_string(&file)
        .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", file.display()))
}

fn section(file: &Map<String, Value>, name: &str) -> Map<String, Value> {
    match file.get(name) {
        Some(Value::Object(section)) => section.clone(),
        None => Map::new(),
        Some(_) => panic!("{name:?} is not an object"),
    }
}

fn placeholder_set(text: &str) -> BTreeSet<&str> {
    i18n::placeholders(text).collect()
}

struct Comparison {
    missing: Vec<String>,
    unused: Vec<String>,
    mismatched: Vec<String>,
}

fn compare(texts: &Texts, file: &Map<String, Value>) -> Comparison {
    let mut comparison = Comparison {
        missing: Vec::new(),
        unused: Vec::new(),
        mismatched: Vec::new(),
    };

    let translations = section(file, "texts");
    let used = texts
        .plain
        .union(&texts.with_values)
        .collect::<BTreeSet<_>>();
    comparison.compare_keys("texts", used.iter().copied(), &translations);
    for text in &texts.with_values {
        if let Some(Value::String(translation)) = translations.get(text)
            && placeholder_set(text) != placeholder_set(translation)
        {
            comparison.mismatch(text, translation);
        }
    }

    let translations = section(file, "plurals");
    comparison.compare_keys("plurals", texts.plural.keys(), &translations);
    for (other, one) in &texts.plural {
        let forms = match translations.get(other) {
            Some(Value::String(form)) => vec![form.as_str()],
            Some(Value::Object(forms)) => forms.values().filter_map(Value::as_str).collect(),
            _ => continue,
        };
        // The form for one may leave the number out: "Delete this file?".
        let mut required = placeholder_set(other);
        let allowed = required.clone();
        required.retain(|name| *name != "count" && placeholder_set(one).contains(name));
        for form in forms {
            let found = placeholder_set(form);
            if !found.is_subset(&allowed) || !required.is_subset(&found) {
                comparison.mismatch(other, form);
            }
        }
    }

    let contexts = section(file, "contexts");
    let translated = contexts
        .iter()
        .flat_map(|(context, texts)| {
            texts
                .as_object()
                .into_iter()
                .flat_map(|texts| texts.keys())
                .map(|text| (context.clone(), text.clone()))
        })
        .collect::<BTreeSet<_>>();
    comparison.missing.extend(
        texts
            .in_context
            .difference(&translated)
            .map(|(context, text)| format!("contexts {context:?} {}", json_text(text))),
    );
    comparison.unused.extend(
        translated
            .difference(&texts.in_context)
            .map(|(context, text)| format!("contexts {context:?} {}", json_text(text))),
    );
    comparison
}

fn json_text(text: &str) -> String {
    Value::from(text).to_string()
}

impl Comparison {
    fn compare_keys<'a>(
        &mut self,
        section: &str,
        used: impl Iterator<Item = &'a String>,
        translations: &Map<String, Value>,
    ) {
        let used = used.collect::<BTreeSet<_>>();
        for text in &used {
            if !translations.contains_key(*text) {
                self.missing.push(format!("{section} {}", json_text(text)));
            }
        }
        for text in translations.keys() {
            if !used.contains(text) {
                self.unused.push(format!("{section} {}", json_text(text)));
            }
        }
    }

    fn mismatch(&mut self, text: &str, translation: &str) {
        self.mismatched
            .push(format!("{} -> {}", json_text(text), json_text(translation)));
    }

    fn report(&self) -> String {
        [
            ("Not translated", &self.missing),
            ("No longer used", &self.unused),
            ("Placeholders differ", &self.mismatched),
        ]
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(title, lines)| format!("{title} ({}):\n  {}\n", lines.len(), lines.join("\n  ")))
        .collect()
    }
}

#[test]
fn every_text_in_the_source_can_be_looked_up() {
    let problems = texts_in_source().problems;
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn translations_are_complete() {
    let texts = texts_in_source();
    let reports = COMPLETE_LANGUAGES
        .iter()
        .map(|code| (code, compare(&texts, &language_file(code)).report()))
        .filter(|(_, report)| !report.is_empty())
        .map(|(code, report)| format!("assets/languages/{code}.json\n{report}"))
        .collect::<Vec<_>>();
    assert!(reports.is_empty(), "{}", reports.join("\n"));
}

/// Prints the state of the language in `ZODE_LANGUAGE`, which may be incomplete.
#[test]
#[ignore = "run by script/check-translations"]
fn report_one_language() {
    let code = std::env::var("ZODE_LANGUAGE").expect("ZODE_LANGUAGE");
    let report = compare(&texts_in_source(), &language_file(&code)).report();
    assert!(report.is_empty(), "assets/languages/{code}.json\n{report}");
}

fn texts_of(source: &str) -> Texts {
    let mut texts = Texts::default();
    let tokens = source.parse().expect("Rust tokens");
    texts.collect(tokens, Path::new("example.rs"), true);
    texts
}

fn file_of(json: &str) -> Map<String, Value> {
    serde_json::from_str(json).expect("an object")
}

#[test]
fn the_check_finds_each_kind_of_text() {
    let texts = texts_of(
        r#"
        fn t(text: &str) {}
        fn view() {
            Label::new(t("One"));
            vec![i18n::mark("Two",)];
            this.mark(index, activity);
            mark(index, activity);
            i18n::t_context("state", "Open");
            tr!("Delete {name}?", name = branch.name(a, b));
            tr_plural!(files.len(), "one", "{count} in {folder}", folder);
            bail!(tr_message!("{name} is gone", name));
            other.t("not this");
            SettingItem { title: "Font", description: "Its\n name", files: "none" };
            ActionLink { title: "Keymap".into(), description: Some("Edit it".into()) };
            SettingsPageItem::SectionHeader("Text");
        }
        #[cfg(test)]
        mod tests { fn test() { t("not in a test"); } }
        "#,
    );
    assert_eq!(texts.problems, Vec::<String>::new());
    assert_eq!(
        texts.plain.iter().collect::<Vec<_>>(),
        [
            "Edit it",
            "Font",
            "Its\n name",
            "Keymap",
            "One",
            "Text",
            "Two"
        ]
    );
    assert_eq!(
        texts.with_values.iter().collect::<Vec<_>>(),
        ["Delete {name}?", "{name} is gone"]
    );
    assert_eq!(texts.plural["{count} in {folder}"], "one");
    assert!(
        texts
            .in_context
            .contains(&("state".to_string(), "Open".to_string()))
    );
}

#[test]
fn the_check_refuses_what_it_cannot_look_up() {
    for source in [
        "t(label)",
        r#"t_context("state", name)"#,
        r#"tr!("{size:.1} MB", size = size)"#,
        r#"tr_plural!(count, "{file}", "{count} files")"#,
        r#"tr_plural!(a, "a", "b") ; tr_plural!(a, "c", "b")"#,
    ] {
        assert_eq!(texts_of(source).problems.len(), 1, "{source}");
    }
}

#[test]
fn the_check_reports_missing_unused_and_mismatched_translations() {
    let texts = texts_of(
        r#"t("Here"); t("Missing"); tr!("Delete {name}?", name = a);
        tr_plural!(n, "this file of {folder}", "{count} files of {folder}", folder = f);
        t_context("state", "Open"); t_context("state", "Closed")"#,
    );
    let comparison = compare(
        &texts,
        &file_of(
            r#"{
                "texts": { "Here": "a", "Unused": "b", "Delete {name}?": "c {nam}" },
                "plurals": { "{count} files of {folder}": "{count}" },
                "contexts": { "state": { "Open": "d", "Draft": "e" } }
            }"#,
        ),
    );
    assert_eq!(
        comparison.missing,
        [r#"texts "Missing""#, r#"contexts "state" "Closed""#]
    );
    assert_eq!(
        comparison.unused,
        [r#"texts "Unused""#, r#"contexts "state" "Draft""#]
    );
    assert_eq!(comparison.mismatched.len(), 2);

    let complete = compare(
        &texts_of(r#"tr_plural!(n, "this file", "{count} files")"#),
        &file_of(r#"{ "plurals": { "{count} files": { "one": "a", "other": "{count} b" } } }"#),
    );
    assert_eq!(complete.report(), "");
}
