use gpui::{App, Global};
use settings::{RegisterSetting, Settings, SettingsStore};

#[derive(RegisterSetting)]
struct UiLanguageSetting(settings::UiLanguage);

impl Settings for UiLanguageSetting {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self(
            content
                .workspace
                .ui_language
                .clone()
                .unwrap_or_else(|| settings::UiLanguage(i18n::SYSTEM.into())),
        )
    }
}

/// Observe it to look up again what was translated once and kept: a menu bar, the
/// placeholder of an editor. What is translated in `render` follows by itself.
pub struct ActiveUiLanguage;

impl Global for ActiveUiLanguage {}

/// Makes the interface follow the `ui_language` setting.
///
/// Only the app calls this. Tests of other crates stay in English whatever the
/// language of the machine is.
pub fn follow_setting(cx: &mut App) {
    apply(cx);
    cx.observe_global::<SettingsStore>(apply).detach();
}

fn apply(cx: &mut App) {
    if i18n::set_language(&UiLanguageSetting::get_global(cx).0.0) {
        cx.set_global(ActiveUiLanguage);
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use i18n::t;
    use std::{cell::Cell, rc::Rc};

    fn choose(language: &str, cx: &mut TestAppContext) {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workspace.ui_language = Some(settings::UiLanguage(language.into()));
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_language_changes_while_the_app_runs(cx: &mut TestAppContext) {
        let _english_again = i18n::set_language_for_test("vi");
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            SettingsStore::set_global(cx, settings);
        });
        choose("en", cx);
        cx.update(follow_setting);
        assert_eq!(t("Cancel"), "Cancel");

        let changes = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let changes = changes.clone();
            cx.observe_global::<ActiveUiLanguage>(move |_| changes.set(changes.get() + 1))
                .detach();
        });
        choose("vi", cx);
        assert_eq!(t("Cancel"), "Huỷ");
        assert_eq!(changes.get(), 1);

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workspace.confirm_quit = Some(true);
            });
        });
        cx.run_until_parked();
        assert_eq!(changes.get(), 1, "another setting is not a new language");

        choose("en", cx);
        assert_eq!(t("Cancel"), "Cancel");
        assert_eq!(changes.get(), 2);
    }
}
