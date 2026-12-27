//! What the cards are made of, and the DeepSeek card. The words are
//! Orca's (MIT), with Zode's name in place of Orca's.

use agent_usage::{DEEPSEEK_AGENT_ID, UsageSource};
use gpui::{AnyElement, Context, Entity, SharedString};
use i18n::{t, tr};
use ui::prelude::*;

use super::{
    super::parts::{card, form, glyph, muted},
    UsageSources,
    secret_field::SecretField,
};

/// What heads a card, and what can be done to all of it.
pub(super) fn header(
    icon: IconName,
    title: &'static str,
    about: &'static str,
    actions: Vec<AnyElement>,
) -> Div {
    h_flex()
        .w_full()
        .gap_3()
        .p_4()
        .child(div().flex_none().child(glyph(icon)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(Label::new(title))
                .child(muted(about)),
        )
        .child(h_flex().flex_none().gap_1p5().children(actions))
}

pub(super) fn link(id: &'static str, label: &'static str, url: &'static str) -> AnyElement {
    Button::new(id, label)
        .tab_index(0isize)
        .end_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::XSmall))
        .on_click(move |_, _, cx| cx.open_url(url))
        .into_any_element()
}

pub(super) fn refresh(
    agent: &'static str,
    label: &'static str,
    usage: Option<&UsageSource>,
) -> AnyElement {
    let reading = usage.is_some_and(UsageSource::is_reading);
    Button::new(SharedString::from(format!("refresh-{agent}")), label)
        .tab_index(0isize)
        .loading(reading)
        .disabled(reading)
        .on_click(move |_, _, cx| agent_usage::refresh_usage_source(agent, cx))
        .into_any_element()
}

/// Two lines on what the usage is asked with.
pub(super) fn standing(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    v_flex()
        .gap_0p5()
        .child(Label::new(title).size(LabelSize::Small))
        .child(muted(detail))
}

/// A secret's field, with where it is kept on a build that keeps it in a file.
pub(super) fn secrets(
    plain_file: bool,
    fields: impl IntoIterator<Item = Entity<SecretField>>,
) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = fields
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect();
    if plain_file {
        rows.push(
            div()
                .debug_selector(|| "usage-plain-file".into())
                .child(muted(t(
                    "This is a dev build: what you save here is kept as plain text in the file \
                     development_credentials in Zode's config folder.",
                )))
                .into_any_element(),
        );
    }
    rows
}

/// The numbers under a card, or how to have them read.
pub(super) fn usage_row(usage: Option<&UsageSource>, cx: &App) -> Option<Div> {
    let usage = usage?;
    if let Some(switch) = usage.switched_off() {
        return Some(form().child(muted(tr!(
            "“{switch}” is off in the status bar's right-click menu, so nothing is read.",
            switch = i18n::translated(switch).unwrap_or(switch)
        ))));
    }
    agent_usage::usage_source_block(usage, cx).map(|block| form().child(block))
}

impl UsageSources {
    pub(super) fn deepseek_card(&self, cx: &mut Context<Self>) -> Div {
        let usage = agent_usage::usage_source(DEEPSEEK_AGENT_ID, cx);
        let (title, detail) = if self.deepseek_key.read(cx).is_saved() {
            (
                t("API key saved"),
                t(
                    "Stored locally and sent only to api.deepseek.com for balance checks. Takes \
                 priority over DEEPSEEK_API_KEY.",
                ),
            )
        } else if self.facts.variable_set {
            (
                t("Using DEEPSEEK_API_KEY from environment"),
                t(
                    "Zode reads DEEPSEEK_API_KEY from this computer’s environment. Save a key below \
                 to override it.",
                ),
            )
        } else {
            (
                t("No DeepSeek API key linked"),
                t("Save a DeepSeek API key below, or set DEEPSEEK_API_KEY in your environment."),
            )
        };
        let actions = vec![
            link(
                "deepseek-get-key",
                t("Get API key"),
                "https://platform.deepseek.com/api_keys",
            ),
            refresh(DEEPSEEK_AGENT_ID, t("Refresh balance"), usage.as_ref()),
        ];
        let body = form()
            .child(standing(title, detail))
            .children(secrets(self.facts.plain_file, [self.deepseek_key.clone()]))
            .child(muted(t(
                "Used read-only against GET api.deepseek.com/user/balance to show your remaining \
                 USD or CNY balance.",
            )));
        let rows = [
            header(
                IconName::AiDeepseek,
                t("DeepSeek API"),
                t("Track your DeepSeek API prepaid balance in the status bar."),
                actions,
            ),
            body,
        ]
        .into_iter()
        .chain(usage_row(usage.as_ref(), cx));
        card(rows, cx)
    }
}
