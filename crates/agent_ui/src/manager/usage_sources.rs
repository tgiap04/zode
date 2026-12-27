//! The "Usage sources" of the accounts page: a card for each agent whose usage
//! is asked with a key or cookie the user saves, then one for each that is read
//! through its own CLI's sign-in. What is saved goes to the
//! system's credential store and is never shown again.

mod cards;
mod glm_card;
mod minimax_card;
mod opencode_card;
mod secret_field;
mod setting_field;
mod sign_in_cards;

use agent_usage::{AgentUsageSettings, SavedSecret};
use gpui::{AnyElement, Context, Entity, Render, Subscription, Window};
use i18n::t;
use settings::{Settings as _, SettingsStore};
use ui::prelude::*;

use self::{
    secret_field::{SecretField, Words},
    setting_field::SettingField,
};

/// What the cards say of this run of Zode and of the machine it is on.
#[derive(Clone, Copy, Default)]
pub(super) struct Facts {
    /// `DEEPSEEK_API_KEY` is set.
    pub(super) variable_set: bool,
    /// What is saved is kept as plain text, as on a dev build.
    pub(super) plain_file: bool,
}

impl Facts {
    pub(super) fn of_this_run(cx: &App) -> Self {
        Self {
            variable_set: agent_usage::usage_variable_is_set(SavedSecret::DeepSeekApiKey),
            plain_file: zode_credentials_provider::keeps_credentials_in_plain_file(cx),
        }
    }
}

pub(super) struct UsageSources {
    facts: Facts,
    deepseek_key: Entity<SecretField>,
    minimax_cookie: Entity<SecretField>,
    minimax_key: Entity<SecretField>,
    opencode_key: Entity<SecretField>,
    opencode_cookie: Entity<SecretField>,
    glm_key: Entity<SecretField>,
    group_id: Entity<SettingField>,
    models: Entity<SettingField>,
    workspace: Entity<SettingField>,
    cookie_steps_shown: bool,
    advanced_shown: bool,
    _subscriptions: Vec<Subscription>,
}

impl UsageSources {
    pub(super) fn new(facts: Facts, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut secret = |secret, words| cx.new(|cx| SecretField::new(secret, words, window, cx));
        let deepseek_key = secret(
            SavedSecret::DeepSeekApiKey,
            Words {
                title: t("API key"),
                placeholder: t("Paste your DeepSeek API key (sk-...)"),
                forget: t("Forget key"),
            },
        );
        let minimax_cookie = secret(
            SavedSecret::MiniMaxCookie,
            Words {
                title: t("MiniMax session cookie"),
                placeholder: t("Paste the Cookie header from DevTools"),
                forget: t("Forget cookie"),
            },
        );
        let minimax_key = secret(
            SavedSecret::MiniMaxApiKey,
            Words {
                title: t("MiniMax API key"),
                placeholder: t("Paste your MiniMax API key"),
                forget: t("Forget key"),
            },
        );
        let opencode_key = secret(
            SavedSecret::OpenCodeGoApiKey,
            Words {
                title: t("OpenCode Go API key"),
                placeholder: t("Leave blank to use the key saved by /connect or OPENCODE_API_KEY"),
                forget: t("Clear"),
            },
        );
        let opencode_cookie = secret(
            SavedSecret::OpenCodeGoCookie,
            Words {
                title: t("OpenCode Go session cookie"),
                placeholder: "auth=…; __Host-console_session=…",
                forget: t("Clear"),
            },
        );
        let glm_key = secret(
            SavedSecret::GlmCodingPlanApiKey,
            Words {
                title: t("API key"),
                placeholder: t("Paste your GLM Coding Plan API key"),
                forget: t("Forget key"),
            },
        );
        let group_id = cx.new(|cx| {
            SettingField::new(
                t("Use group ID from cookie"),
                |settings| &settings.minimax.group_id,
                |content, value| {
                    content.minimax.get_or_insert_default().group_id = Some(value);
                },
                window,
                cx,
            )
        });
        let models = cx.new(|cx| {
            SettingField::new(
                "general",
                |settings| &settings.minimax.models,
                |content, value| {
                    content.minimax.get_or_insert_default().models = Some(value);
                },
                window,
                cx,
            )
        });
        let workspace = cx.new(|cx| {
            SettingField::new(
                t("wrk_… (leave blank for automatic lookup)"),
                |settings| &settings.opencode_go_workspace_id,
                |content, value| {
                    content.opencode_go.get_or_insert_default().workspace_id = Some(value);
                },
                window,
                cx,
            )
        });
        let mut subscriptions = vec![
            agent_usage::observe_account_usage(cx),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        subscriptions.extend(
            [
                &deepseek_key,
                &minimax_cookie,
                &minimax_key,
                &opencode_key,
                &opencode_cookie,
                &glm_key,
            ]
            .map(|field| cx.observe(field, |_, _, cx| cx.notify())),
        );
        Self {
            facts,
            deepseek_key,
            minimax_cookie,
            minimax_key,
            opencode_key,
            opencode_cookie,
            glm_key,
            group_id,
            models,
            workspace,
            cookie_steps_shown: false,
            advanced_shown: false,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for UsageSources {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = AgentUsageSettings::get_global(cx).clone();
        let cards: [AnyElement; 4] = [
            self.deepseek_card(cx).into_any_element(),
            self.minimax_card(&settings, cx).into_any_element(),
            self.opencode_card(cx).into_any_element(),
            self.glm_card(&settings, cx).into_any_element(),
        ];
        // Nothing else moves the focus on tab here, and the buttons are reached
        // no other way without a mouse.
        super::parts::section(t("Usage sources"))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .children(cards)
            .children(self.sign_in_cards(cx))
    }
}

#[cfg(test)]
#[path = "usage_sources_tests.rs"]
mod tests;
