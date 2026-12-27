//! The OpenCode Go card. Its words are Orca's (MIT), with Zode's name in place
//! of Orca's.

use gpui::{ClickEvent, Context};
use i18n::t;
use project::OPENCODE_AGENT_ID;
use ui::prelude::*;

use super::{
    super::parts::{card, form, muted},
    UsageSources,
    cards::{header, secrets, standing, usage_row},
};

impl UsageSources {
    pub(super) fn opencode_card(&self, cx: &mut Context<Self>) -> Div {
        let usage = agent_usage::usage_source(OPENCODE_AGENT_ID, cx);
        let workspace = self.workspace.clone();
        let body = form()
            .child(muted(t(
                "Optional override. Zode checks the key saved by /connect first, then \
                 OPENCODE_API_KEY.",
            )))
            .children(secrets(self.facts.plain_file, [self.opencode_key.clone()]))
            .child(muted(t(
                "Show OpenCode Go usage in the status bar. Only legacy OpenCode Black accounts \
                 need a session cookie.",
            )));
        let cookie = form()
            .child(muted(t(
                "Paste the full opencode.ai Cookie header, including __Host-console_session, for \
                 rate limit fetching.",
            )))
            .children(secrets(
                self.facts.plain_file,
                [self.opencode_cookie.clone()],
            ))
            .child(muted(t(
                "Paste the full Cookie header from your browser's DevTools → Network → any \
                 opencode.ai request, including __Host-console_session (e.g. auth=…; \
                 __Host-console_session=…). The auth cookie still covers workspace discovery; \
                 auth alone is not enough for usage.",
            )));
        let workspace_id = form()
            .child(standing(
                t("OpenCode Go workspace ID"),
                t("Optional workspace ID override if the automatic lookup fails."),
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(t("Workspace ID override")).size(LabelSize::Small))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.workspace.clone()))
                            .child(
                                Button::new("clear-workspace", t("Clear"))
                                    .tab_index(0isize)
                                    .on_click(move |_: &ClickEvent, window, cx| {
                                        workspace.update(cx, |field, cx| {
                                            field
                                                .input
                                                .update(cx, |input, cx| input.clear(window, cx));
                                            field.commit(cx);
                                        })
                                    }),
                            ),
                    ),
            )
            .child(muted(t(
                "Find this in the URL after logging into opencode.ai (e.g. \
                 opencode.ai/workspace/wrk_…/go).",
            )));
        let rows = [
            header(
                IconName::AiOpencode,
                t("OpenCode Go"),
                t("Configure OpenCode Go provider settings."),
                Vec::new(),
            ),
            body,
            cookie,
            workspace_id,
        ]
        .into_iter()
        .chain(usage_row(usage.as_ref(), cx));
        card(rows, cx)
    }
}
