//! The pages of a pull request's tab beside the conversation: its commits
//! and its checks.

use github::PullRequestDetails;
use gpui::px;
use i18n::{t, tr, tr_plural};
use ui::{Tooltip, prelude::*};

use crate::detail_ui::card_frame;
use crate::issues::updated_label;
use crate::pull_requests::check_link::check_link_host;
use crate::pull_requests::pr_detail_view::PullRequestDetailView;
use crate::pull_requests::pr_labels::{check_duration_label, check_label, login_label, short_oid};
use crate::untrusted_text::reveal_hidden_characters;

pub(super) fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// A card of rows, one hairline between each.
fn list_card(rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    let border = cx.theme().colors().border;
    card_frame(cx)
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .px(px(14.))
                .py(px(8.))
                .when(index > 0, |row| row.border_t_1().border_color(border))
                .child(row)
        }))
        .into_any_element()
}

pub(super) fn more_on_github(total: u64, shown: usize) -> Option<Label> {
    let more = total.saturating_sub(shown as u64);
    (more > 0).then(|| muted(tr!("and {more} more on GitHub", more)))
}

impl PullRequestDetailView {
    pub(crate) fn render_commits_page(
        &self,
        details: &PullRequestDetails,
        now: time::OffsetDateTime,
        cx: &App,
    ) -> AnyElement {
        let rows = details
            .commits
            .iter()
            .map(|commit| {
                h_flex()
                    .gap_3()
                    .child(
                        Label::new(short_oid(&commit.oid))
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(Color::Muted),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(
                                reveal_hidden_characters(&commit.message_headline).into_owned(),
                            )
                            .single_line()
                            .truncate(),
                        ),
                    )
                    .children(commit.author.as_deref().map(|author| {
                        Label::new(login_label(Some(author)))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                    }))
                    .children(
                        commit
                            .authored_date
                            .as_deref()
                            .map(|date| muted(updated_label(date, now))),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .gap_2()
            .when(rows.is_empty(), |column| {
                column.child(muted(t("No commits.")))
            })
            .when(!rows.is_empty(), |column| column.child(list_card(rows, cx)))
            .children(more_on_github(details.commits_total, details.commits.len()))
            .into_any_element()
    }

    pub(crate) fn render_checks_page(
        &self,
        details: &PullRequestDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = details
            .checks
            .iter()
            .enumerate()
            .map(|(index, check)| {
                let (text, color) = check_label(check.state);
                let url = check.url.clone();
                h_flex()
                    .gap_3()
                    .child(Label::new(text).size(LabelSize::Small).color(color))
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(reveal_hidden_characters(&check.name).into_owned())
                                .buffer_font(cx)
                                .single_line()
                                .truncate(),
                        ),
                    )
                    .children(check_duration_label(check).map(muted))
                    .when_some(url, |row, url| {
                        row.child(
                            Button::new(("github-pr-check-link", index), t("Details"))
                                .label_size(LabelSize::XSmall)
                                .tooltip(Tooltip::text(tr!(
                                    "Opens {url}",
                                    url = check_link_host(&url)
                                )))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_check_details(&url, window, cx)
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let failed = super::fix_checks_with_agent::failing(&details.checks).count();
        let fixing = self.fixing_checks.is_some();
        v_flex()
            .w_full()
            .gap_2()
            .when(failed > 0, |column| {
                column.child(
                    h_flex().justify_end().child(
                        Button::new(
                            "github-pr-fix-checks",
                            if fixing {
                                t("Reading Logs\u{2026}")
                            } else {
                                t("Fix with Agent")
                            },
                        )
                        .start_icon(Icon::new(IconName::Sparkle).size(IconSize::Small))
                        .label_size(LabelSize::Small)
                        .disabled(fixing)
                        .tooltip(Tooltip::text(tr_plural!(
                            failed.min(super::fix_checks_with_agent::MAX_CHECKS),
                            "Puts the {count} failing check and the end of its logs at this project's running agent, for you to read over and send",
                            "Puts the {count} failing checks and the end of their logs at this project's running agent, for you to read over and send"
                        )))
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.fix_checks_with_agent(window, cx)
                            }),
                        ),
                    ),
                )
            })
            .when(rows.is_empty(), |column| column.child(muted(t("No checks."))))
            .when(!rows.is_empty(), |column| column.child(list_card(rows, cx)))
            .children(more_on_github(details.checks_total, details.checks.len()))
            .into_any_element()
    }
}
