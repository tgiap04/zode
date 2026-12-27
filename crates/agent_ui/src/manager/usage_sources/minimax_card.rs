//! The MiniMax card. Its words are Orca's (MIT), with Zode's name in place of
//! Orca's.

use agent_usage::{AgentUsageSettings, MINIMAX_AGENT_ID};
use gpui::Context;
use i18n::{t, tr};
use settings::MiniMaxEndpoint;
use ui::{ToggleButtonGroup, ToggleButtonSimple, prelude::*};

use super::{
    super::parts::{card, form, muted},
    UsageSources,
    cards::{header, link, secrets, standing, usage_row},
};

impl UsageSources {
    pub(super) fn minimax_card(
        &self,
        settings: &AgentUsageSettings,
        cx: &mut Context<Self>,
    ) -> Div {
        let usage = agent_usage::usage_source(MINIMAX_AGENT_ID, cx);
        let endpoint = settings.minimax.endpoint;
        let console = match endpoint {
            MiniMaxEndpoint::Overseas => "https://platform.minimax.io/console/usage",
            MiniMaxEndpoint::Cn => "https://platform.minimax.cn/console/usage",
        };
        let saved = self.minimax_cookie.read(cx).is_saved() || self.minimax_key.read(cx).is_saved();
        let endpoints = ToggleButtonGroup::single_row(
            "minimax-endpoint",
            [
                ToggleButtonSimple::new(t("Overseas (platform.minimax.io)"), |_, _, cx| {
                    write_endpoint(MiniMaxEndpoint::Overseas, cx)
                }),
                ToggleButtonSimple::new(
                    t("China (platform.minimax.cn / minimaxi.com)"),
                    |_, _, cx| write_endpoint(MiniMaxEndpoint::Cn, cx),
                ),
            ],
        )
        .selected_index(usize::from(endpoint == MiniMaxEndpoint::Cn))
        .tab_index(&mut 0);
        let setup = form()
            .child(standing(
                if saved {
                    t("Stored locally")
                } else {
                    t("Credentials not set")
                },
                t("Stored locally and sent to the selected MiniMax endpoint for usage refreshes."),
            ))
            .child(standing(
                t("MiniMax endpoint"),
                t(
                    "Choose your region. Both overseas (platform.minimax.io) and China accept \
                 cookies or API keys.",
                ),
            ))
            // The group numbers its buttons from 0, which a group of its own
            // keeps in place among the rest.
            .child(div().tab_group().child(endpoints));
        let steps = self.cookie_steps_shown.then(|| {
            v_flex()
                .gap_0p5()
                .child(Label::new(t("How to copy the cookie")).size(LabelSize::Small))
                .children(
                    [
                        tr!("1. Open {console} in your browser and sign in.", console),
                        t("2. Open DevTools.").into(),
                        t("3. Go to the Network tab and enable Preserve log.").into(),
                        t("4. Reload the page.").into(),
                        t(
                            "5. Filter for remains and select the coding_plan/remains or \
                         token_plan/remains_percent request.",
                        )
                        .into(),
                        t("6. Under Request Headers, copy the Cookie value.").into(),
                        t("7. Paste it here and click Save.").into(),
                    ]
                    .map(muted),
                )
        });
        let cookie = form()
            .children(secrets(
                self.facts.plain_file,
                [self.minimax_cookie.clone()],
            ))
            .child(muted(t(
                "Open the selected console, sign in, then copy the Cookie request header from \
                 DevTools (Network → any remains request → Cookie).",
            )))
            .child(muted(t("Cookie expires when you sign out in the browser.")))
            .child(
                Button::new("minimax-how-to-copy", t("How to copy"))
                    .tab_index(0isize)
                    .toggle_state(self.cookie_steps_shown)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cookie_steps_shown = !this.cookie_steps_shown;
                        cx.notify();
                    })),
            )
            .children(steps)
            .children(
                usage
                    .as_ref()
                    .and_then(|usage| usage.refreshed())
                    .map(|at| muted(tr!("Last refresh: {time}", time = at))),
            );
        let key = form()
            .child(muted(t(
                "Paste the API key from your MiniMax console → API keys. Stored locally and sent \
                 to the selected MiniMax endpoint for usage refreshes. The API key takes priority \
                 over the cookie.",
            )))
            .children(secrets(self.facts.plain_file, [self.minimax_key.clone()]));
        let advanced = form()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        // A `Disclosure` takes no tab stop, so this is drawn
                        // as one.
                        IconButton::new(
                            "minimax-advanced",
                            if self.advanced_shown {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                        )
                        .icon_color(Color::Muted)
                        .icon_size(IconSize::Small)
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.advanced_shown = !this.advanced_shown;
                            cx.notify();
                        })),
                    )
                    .child(standing(
                        t("Advanced"),
                        t("Change only if MiniMax reports usage for the wrong workspace or model."),
                    )),
            )
            .when(self.advanced_shown, |advanced| {
                advanced
                    .child(standing(
                        t("Group ID override"),
                        t("Optional. Leave blank to use minimax_group_id_v2 from the cookie."),
                    ))
                    .child(self.group_id.clone())
                    .child(standing(
                        t("Usage model names"),
                        t(
                            "Optional comma-separated model names. Leave as general unless MiniMax \
                         returns a model-specific error.",
                        ),
                    ))
                    .child(self.models.clone())
            });
        let actions = vec![link("minimax-console", t("Open console"), console)];
        let rows = [
            header(
                IconName::AiMinimaxCode,
                t("MiniMax"),
                t("Configure MiniMax usage tracking for your account."),
                actions,
            ),
            setup,
            cookie,
            key,
            advanced,
        ]
        .into_iter()
        .chain(usage_row(usage.as_ref(), cx));
        card(rows, cx)
    }
}

fn write_endpoint(endpoint: MiniMaxEndpoint, cx: &mut App) {
    settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
        content
            .agent_usage
            .get_or_insert_default()
            .minimax
            .get_or_insert_default()
            .endpoint = Some(endpoint);
    });
}
