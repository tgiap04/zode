//! The languages of the user interface.
//!
//! A text is looked up by its English original where it is written, never where a
//! label shows it: a branch called "Open" must stay "Open".

mod catalogue;

#[cfg(not(any(test, feature = "test-support")))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fmt::Display, sync::LazyLock};

use anyhow::Context as _;
use rust_embed::RustEmbed;

use catalogue::Catalogue;
pub use catalogue::placeholders;

/// The value of the `ui_language` setting that follows the operating system.
pub const SYSTEM: &str = "system";
pub const ENGLISH: &str = "en";

#[derive(RustEmbed)]
#[folder = "../../assets/languages"]
#[include = "*.json"]
struct LanguageFiles;

struct Language {
    code: String,
    catalogue: Catalogue,
}

static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    let mut languages = LanguageFiles::iter()
        .filter_map(|file_name| {
            let code = file_name.strip_suffix(".json")?.to_string();
            let file = LanguageFiles::get(&file_name)?;
            match Catalogue::parse(&file.data).with_context(|| format!("reading {file_name}")) {
                Ok(catalogue) => Some(Language { code, catalogue }),
                Err(error) => {
                    log::error!("{error:#}");
                    None
                }
            }
        })
        .collect::<Vec<_>>();
    languages.sort_by(|left, right| left.code.cmp(&right.code));
    languages
});

const ENGLISH_INDEX: usize = usize::MAX;

/// An index into [`LANGUAGES`], or [`ENGLISH_INDEX`].
#[cfg(not(any(test, feature = "test-support")))]
static CURRENT: AtomicUsize = AtomicUsize::new(ENGLISH_INDEX);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CURRENT_ON_THIS_THREAD: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

fn current() -> Option<&'static Catalogue> {
    #[cfg(any(test, feature = "test-support"))]
    let index = CURRENT_ON_THIS_THREAD.get().unwrap_or(ENGLISH_INDEX);
    #[cfg(not(any(test, feature = "test-support")))]
    let index = CURRENT.load(Ordering::Relaxed);

    if index == ENGLISH_INDEX {
        return None;
    }
    LANGUAGES.get(index).map(|language| &language.catalogue)
}

/// The translation of a fixed text, or the text itself when there is none.
///
/// Takes a literal, so that the translation check can find it. A text that is
/// picked elsewhere is marked there with [`mark`] and looked up with [`translate`].
pub fn t(text: &'static str) -> &'static str {
    translate(text)
}

/// [`t`] for an English word that needs different translations in different places.
pub fn t_context(context: &'static str, text: &'static str) -> &'static str {
    current()
        .and_then(|catalogue| catalogue.text_in_context(context, text))
        .unwrap_or(text)
}

/// Marks a text that is looked up later, with [`translate`].
pub const fn mark(text: &'static str) -> &'static str {
    text
}

/// [`t`] for a text that is not a literal at this place.
pub fn translate(text: &'static str) -> &'static str {
    translated(text).unwrap_or(text)
}

/// The translation of a text of the interface that is not `'static`, or `None`
/// when it has none or the language is English.
pub fn translated(text: &str) -> Option<&'static str> {
    current()?.text(text)
}

/// The translation of a command's name as the command palette shows it, such as
/// `editor: move line up`.
pub fn translated_command(name: &str) -> Option<&'static str> {
    current()?.command(name)
}

/// The translation of a text with placeholders:
/// `tr!("Delete {name}?", name = branch)`.
///
/// `tr!("Delete {name}?", name)` is short for `name = name`. The compiler checks that
/// the English text and the values belong together.
#[macro_export]
macro_rules! tr {
    ($text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {
        match $crate::translated($text) {
            Some(translation) => $crate::fill(
                translation,
                &[$((
                    stringify!($name),
                    &$crate::shown_value!($name $(, $value)?) as &dyn ::std::fmt::Display,
                )),+],
            ),
            None => ::std::format!($text, $($name = $crate::value_or_name!($name $(, $value)?)),+),
        }
    };
}

/// The translation of a text that depends on a number, which it can show as `{count}`:
/// `tr_plural!(files.len(), "{count} file in {folder}", "{count} files in {folder}", folder = name)`.
#[macro_export]
macro_rules! tr_plural {
    ($count:expr, $one:literal, $other:literal $(, $name:ident $(= $value:expr)?)* $(,)?) => {{
        let count = $crate::PluralCount::plural_count(&$count);
        $crate::fill(
            $crate::plural($one, $other, count),
            &[
                ("count", &count as &dyn ::std::fmt::Display)
                $(, (
                    stringify!($name),
                    &$crate::shown_value!($name $(, $value)?) as &dyn ::std::fmt::Display,
                ))*
            ],
        )
    }};
}

/// The words of an error that is written to a log as well as shown: they read in
/// English, and [`error_text`] shows them translated. It takes what [`tr!`] takes.
#[macro_export]
macro_rules! tr_message {
    ($text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {
        $crate::tr_message_from_one_reading!(
            $text; ; $($name = $crate::value_or_name!($name $(, $value)?),)+
        )
    };
}

/// [`tr_message!`] once its values are told apart. Both texts are written from
/// one reading of each value: a value may be what a call gives, and one that is
/// moved can be given once only. Each is held under a name of this macro's own:
/// under its own name, a value named like a constant would be matched against
/// that constant instead.
#[doc(hidden)]
#[macro_export]
macro_rules! tr_message_from_one_reading {
    ($text:literal; $($name:ident = $held:ident,)*;) => {
        $crate::Message::new(
            ::std::format!($text, $($name = $held),*),
            $crate::tr!($text, $($name = *$held),*),
        )
    };
    ($text:literal; $($name:ident = $held:ident,)*; $next:ident = $value:expr, $($rest:tt)*) => {{
        // A `match` keeps what the value borrows alive, which a `let` would not.
        #[allow(clippy::match_single_binding)]
        let message = match &$value {
            value_held_by_tr_message => $crate::tr_message_from_one_reading!(
                $text; $($name = $held,)* $next = value_held_by_tr_message,; $($rest)*
            ),
        };
        message
    }};
}

/// What [`tr_message!`] makes. `{}` writes the English words, `{:#}` the shown ones, also
/// where the message is a value in the text of another one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    english: String,
    shown: String,
}

impl Message {
    #[doc(hidden)]
    pub fn new(english: String, shown: String) -> Self {
        Self { english, shown }
    }

    /// A name or another text that has no translation.
    pub fn as_is(text: &str) -> Self {
        Self::new(text.to_string(), text.to_string())
    }

    /// An error in the words it has now, for what can only be passed on as a text.
    pub fn of(error: &anyhow::Error) -> Self {
        Self {
            english: format!("{error:#}"),
            shown: error_text(error),
        }
    }

    /// An error without its causes.
    pub fn top_of(error: &anyhow::Error) -> Self {
        let english = error.to_string();
        let shown = error
            .chain()
            .next()
            .map_or_else(|| english.clone(), |link| format!("{link:#}"));
        Self {
            shown: translated(&shown).map_or(shown, str::to_string),
            english,
        }
    }

    /// Several errors as one.
    pub fn joined(errors: &[anyhow::Error], separator: &str) -> Self {
        Self::separated(errors.iter().map(Self::of), separator)
    }

    /// Sentences that follow one another.
    pub fn sentences(messages: &[&Self]) -> Self {
        Self::separated(messages.iter().copied().cloned(), " ")
    }

    pub fn separated(messages: impl IntoIterator<Item = Self>, separator: &str) -> Self {
        let (english, shown): (Vec<_>, Vec<_>) = messages
            .into_iter()
            .map(|message| (message.english, message.shown))
            .unzip();
        Self {
            english: english.join(separator),
            shown: shown.join(separator),
        }
    }

    /// The English words.
    pub fn as_str(&self) -> &str {
        &self.english
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }
}

impl Display for Message {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(if formatter.alternate() {
            &self.shown
        } else {
            &self.english
        })
    }
}

impl std::error::Error for Message {}

/// The English words.
impl std::ops::Deref for Message {
    type Target = str;

    fn deref(&self) -> &str {
        &self.english
    }
}

impl PartialEq<str> for Message {
    fn eq(&self, other: &str) -> bool {
        self.english == other
    }
}

impl PartialEq<&str> for Message {
    fn eq(&self, other: &&str) -> bool {
        self.english == *other
    }
}

impl PartialEq<String> for Message {
    fn eq(&self, other: &String) -> bool {
        self.english == *other
    }
}

/// A text marked with [`mark`], where another branch has values to put in.
impl From<&str> for Message {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self {
            shown: translated(&text).map_or_else(|| text.clone(), str::to_string),
            english: text,
        }
    }
}

/// An error and its causes as the interface shows them, where a log has
/// `{error:#}`. Its fixed texts are marked where they are written, with [`mark`] or
/// [`tr_message!`]; what a system or a server said stays as it is.
pub fn error_text(error: &anyhow::Error) -> String {
    if current().is_none() {
        return format!("{error:#}");
    }
    let links = error.chain().map(|link| {
        let shown = format!("{link:#}");
        translated(&shown).map_or(shown, str::to_string)
    });
    links.collect::<Vec<_>>().join(": ")
}

/// An error of a type that the caller leaves open, as a value for [`tr!`]: an
/// [`anyhow::Error`] is shown as [`error_text`] has it.
pub struct AnyError<'a, E>(pub &'a E);

impl<E: Display + 'static> Display for AnyError<'_, E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let error = (self.0 as &dyn std::any::Any).downcast_ref::<anyhow::Error>();
        match error {
            Some(error) if formatter.alternate() => formatter.write_str(&error_text(error)),
            _ => self.0.fmt(formatter),
        }
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! value_or_name {
    ($name:ident) => {
        $name
    };
    ($name:ident, $value:expr) => {
        $value
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! shown_value {
    ($($value:tt)+) => {{
        #[allow(unused_imports)]
        use $crate::ShownValue as _;
        $crate::Value(&$crate::value_or_name!($($value)+)).shown()
    }};
}

/// A value put into a text. `{:#}` of an [`anyhow::Error`] writes the English words of
/// its causes, so the inherent methods below win over the trait's for one.
#[doc(hidden)]
pub struct Value<'a, T: ?Sized>(pub &'a T);

#[doc(hidden)]
pub trait ShownValue {
    fn shown(&self) -> String;
}

impl<T: Display + ?Sized> ShownValue for Value<'_, T> {
    fn shown(&self) -> String {
        format!("{:#}", self.0)
    }
}

impl Value<'_, anyhow::Error> {
    pub fn shown(&self) -> String {
        error_text(self.0)
    }
}

impl Value<'_, &anyhow::Error> {
    pub fn shown(&self) -> String {
        error_text(self.0)
    }
}

impl Value<'_, std::sync::Arc<anyhow::Error>> {
    pub fn shown(&self) -> String {
        error_text(self.0)
    }
}

pub trait PluralCount {
    fn plural_count(&self) -> u64;
}

macro_rules! impl_plural_count {
    ($($number:ty),+) => {
        $(impl PluralCount for $number {
            fn plural_count(&self) -> u64 {
                u64::try_from(*self).unwrap_or(0)
            }
        })+
    };
}

impl_plural_count!(u8, u16, u32, u64, usize, i32, i64);

impl<T: PluralCount> PluralCount for &T {
    fn plural_count(&self) -> u64 {
        (*self).plural_count()
    }
}

#[doc(hidden)]
pub fn plural(one: &'static str, other: &'static str, count: u64) -> &'static str {
    current()
        .and_then(|catalogue| catalogue.plural(other, count))
        .unwrap_or(if count == 1 { one } else { other })
}

#[doc(hidden)]
pub fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    catalogue::fill(template, values)
}

/// The languages besides English, as their code and their own name.
pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    LANGUAGES
        .iter()
        .map(|language| (language.code.as_str(), language.catalogue.name()))
}

/// Shows the interface in the language that a `ui_language` setting names, and says
/// whether that is another one than before. A language without a file is English.
pub fn set_language(setting: &str) -> bool {
    let index = index_for_setting(setting, sys_locale::get_locales);
    // Tests of one process run side by side, each on its own thread.
    #[cfg(any(test, feature = "test-support"))]
    let previous = CURRENT_ON_THIS_THREAD
        .replace(Some(index))
        .unwrap_or(ENGLISH_INDEX);
    #[cfg(not(any(test, feature = "test-support")))]
    let previous = CURRENT.swap(index, Ordering::Relaxed);
    previous != index
}

fn index_for_setting<Locales: Iterator<Item = String>>(
    setting: &str,
    system_locales: impl FnOnce() -> Locales,
) -> usize {
    if setting == SYSTEM {
        system_locales()
            .find_map(|locale| index_of(&locale))
            .unwrap_or(ENGLISH_INDEX)
    } else {
        index_of(setting).unwrap_or_else(|| {
            log::warn!("no translation for ui_language {setting:?}, showing English");
            ENGLISH_INDEX
        })
    }
}

/// Finds `pt-BR` for `pt_BR.UTF-8`, and `vi` for `vi-VN`.
fn index_of(locale: &str) -> Option<usize> {
    let locale = locale
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-");
    let language = locale.split('-').next().unwrap_or_default();
    [locale.as_str(), language].into_iter().find_map(|wanted| {
        if wanted.eq_ignore_ascii_case(ENGLISH) {
            return Some(ENGLISH_INDEX);
        }
        LANGUAGES
            .iter()
            .position(|language| language.code.eq_ignore_ascii_case(wanted))
    })
}

/// The language of the current test alone. English comes back when the guard drops,
/// also after a test that changed the `ui_language` setting.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn set_language_for_test(code: &str) -> TestLanguage {
    CURRENT_ON_THIS_THREAD.set(Some(index_of(code).expect("a language with a file")));
    TestLanguage(std::marker::PhantomData)
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestLanguage(std::marker::PhantomData<*const ()>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestLanguage {
    fn drop(&mut self) {
        CURRENT_ON_THIS_THREAD.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_for(setting: &str, system: &[&str]) -> usize {
        let system = system
            .iter()
            .map(|locale| locale.to_string())
            .collect::<Vec<_>>();
        index_for_setting(setting, || system.into_iter())
    }

    fn vietnamese() -> usize {
        LANGUAGES
            .iter()
            .position(|language| language.code == "vi")
            .expect("assets/languages/vi.json")
    }

    #[test]
    fn english_returns_the_original_itself() {
        let text = "Open Folder";
        assert!(std::ptr::eq(t(text), text));
        assert_eq!(translated(text), None);
        let name = "main";
        assert_eq!(tr!("Delete {name}?", name), "Delete main?");
    }

    #[test]
    fn a_language_translates_what_it_has_and_shows_the_rest_in_english() {
        let _language = set_language_for_test("vi");
        assert_eq!(t("Cancel"), "Huỷ");
        let missing = "A text that no file has";
        assert!(std::ptr::eq(translate(missing), missing));
        assert_eq!(
            tr!("No file has this about {name}", name = "main"),
            "No file has this about main"
        );
    }

    #[test]
    fn a_test_language_ends_with_its_guard_and_stays_on_its_thread() {
        let language = set_language_for_test("vi");
        std::thread::spawn(|| assert_eq!(t("Cancel"), "Cancel"))
            .join()
            .unwrap();
        drop(language);
        assert_eq!(t("Cancel"), "Cancel");
    }

    #[test]
    fn a_message_is_logged_in_english_and_shown_translated() {
        let _language = set_language_for_test("vi");
        let constant = Message::from("Cancel");
        assert_eq!(constant.to_string(), "Cancel");
        assert_eq!(constant.shown(), "Huỷ");
        let unknown = Message::from("a server said this".to_string());
        assert_eq!(unknown.shown(), "a server said this");

        let message = tr_message!("Remove {name}?", name = "main");
        assert_eq!(message.to_string(), "Remove main?");
        assert_eq!(message.shown(), tr!("Remove {name}?", name = "main"));
        assert_ne!(message.shown(), "Remove main?");

        let nested = tr_message!("Remove {name}?", name = Message::from("Cancel"));
        assert_eq!(nested.to_string(), "Remove Cancel?");
        assert_eq!(nested.shown(), tr!("Remove {name}?", name = "Huỷ"));
    }

    #[test]
    fn a_message_reads_each_of_its_values_once() {
        let mut reads = 0;
        let mut name = || {
            reads += 1;
            "main"
        };
        let message = tr_message!("Remove {name}?", name = name());
        assert_eq!(message.to_string(), "Remove main?");
        assert_eq!(reads, 1);

        let moved = vec!["main".to_string()];
        let message = tr_message!(
            "Remove {name}?",
            name = moved.into_iter().collect::<String>()
        );
        assert_eq!(message.to_string(), "Remove main?");

        let _language = set_language_for_test("vi");
        let folder = std::path::PathBuf::from("src");
        let error = anyhow::Error::from(Message::from("Cancel"));
        let message = tr_message!(
            "could not read {path}: {error}",
            path = folder.display(),
            error
        );
        assert_eq!(message.to_string(), "could not read src: Cancel");
        assert_eq!(message.shown(), "không đọc được src: Huỷ");
    }

    /// A value that is a constant is named like one, and is not a pattern.
    #[test]
    fn a_message_takes_a_value_named_like_a_constant() {
        const BLOCK_BYTES: usize = 16;
        let message = tr_message!(
            "a block is {BLOCK_BYTES} bytes, this one is {count}, of {BLOCK_BYTES}",
            BLOCK_BYTES,
            count = 3
        );
        assert_eq!(
            message.to_string(),
            "a block is 16 bytes, this one is 3, of 16"
        );
        let renamed = tr_message!("a block is {size} bytes", size = BLOCK_BYTES);
        assert_eq!(renamed.to_string(), "a block is 16 bytes");
    }

    #[test]
    fn an_error_is_shown_translated_wherever_the_message_is_in_it() {
        use anyhow::Context as _;

        #[derive(Debug)]
        struct Typed;
        impl Display for Typed {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                Display::fmt(&Message::from("Cancel"), formatter)
            }
        }
        impl std::error::Error for Typed {}

        let error = Err::<(), _>(anyhow::Error::from(Typed))
            .context(mark("Open Folder"))
            .with_context(|| tr_message!("Remove {name}?", name = "main"))
            .context("from outside")
            .unwrap_err();
        let english = "from outside: Remove main?: Open Folder: Cancel";
        assert_eq!(error_text(&error), english);

        let _language = set_language_for_test("vi");
        let shown = Err::<(), _>(anyhow::Error::from(Typed))
            .context(mark("Open Folder"))
            .with_context(|| tr_message!("Remove {name}?", name = "main"))
            .context("from outside")
            .unwrap_err();
        assert_eq!(format!("{shown:#}"), english);
        assert_eq!(
            error_text(&shown),
            format!(
                "from outside: {}: {}: Huỷ",
                tr!("Remove {name}?", name = "main"),
                t("Open Folder")
            )
        );
        assert_eq!(Message::of(&shown).to_string(), english);
        assert_eq!(Message::of(&shown).shown(), error_text(&shown));
        let top = Message::top_of(&shown);
        assert_eq!(top.to_string(), "from outside");
        assert_eq!(top.shown(), "from outside");
        let top = Message::top_of(&anyhow::anyhow!(mark("Cancel")).context(mark("Open Folder")));
        assert_eq!(top.to_string(), "Open Folder");
        assert_eq!(top.shown(), t("Open Folder"));
        let in_a_text = tr!("Error: {err}", err = shown);
        assert_eq!(in_a_text, format!("Lỗi: {}", error_text(&shown)));
        assert_eq!(tr!("Error: {err}", err = &shown), in_a_text);
        assert_eq!(tr!("Error: {err}", err = AnyError(&shown)), in_a_text);
    }

    #[test]
    fn plurals_choose_the_form_by_the_count() {
        let files = |count: usize| tr_plural!(count, "{count} file", "{count} files");
        assert_eq!(files(0), "0 files");
        assert_eq!(files(1), "1 file");
        assert_eq!(files(2), "2 files");
        let folder = "src";
        assert_eq!(
            tr_plural!(
                1_i32,
                "Delete the file in {folder}?",
                "Delete {count} files in {folder}?",
                folder
            ),
            "Delete the file in src?"
        );
    }

    #[test]
    fn the_system_language_is_the_first_one_with_a_file() {
        assert_eq!(index_for("system", &["vi-VN", "en-US"]), vietnamese());
        assert_eq!(index_for("system", &["vi_VN.UTF-8"]), vietnamese());
        assert_eq!(index_for("system", &["tlh", "vi"]), vietnamese());
        assert_eq!(index_for("system", &["en-GB", "vi-VN"]), ENGLISH_INDEX);
        assert_eq!(index_for("system", &["tlh"]), ENGLISH_INDEX);
        assert_eq!(index_for("system", &[]), ENGLISH_INDEX);
    }

    #[test]
    fn a_named_language_does_not_ask_the_system() {
        assert_eq!(index_for("vi", &["en-US"]), vietnamese());
        assert_eq!(index_for("en", &["vi-VN"]), ENGLISH_INDEX);
        assert_eq!(index_for("tlh", &["vi-VN"]), ENGLISH_INDEX);
        assert_eq!(index_for("", &["vi-VN"]), ENGLISH_INDEX);
    }
}
