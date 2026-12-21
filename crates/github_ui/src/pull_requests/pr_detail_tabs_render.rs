//! The pages of a pull request's tab beside the conversation: its commits,
//! its checks and its changed files.

use github::PullRequestDetails;
use gpui::px;
use ui::{Tooltip, prelude::*};

use crate::detail_ui::card_frame;
use crate::issues::updated_label;
use crate::pull_requests::check_link::check_link_host;
use crate::pull_requests::pr_detail_view::PullRequestDetailView;
use crate::pull_requests::pr_labels::{
    check_duration_label, check_label, file_change_label, login_label, short_oid,
};
use crate::untrusted_text::reveal_hidden_characters;

fn muted(text: impl Into<SharedString>) -> Label {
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

fn more_on_github(total: u64, shown: usize) -> Option<Label> {
    let more = total.saturating_sub(shown as u64);
    (more > 0).then(|| muted(format!("and {more} more on GitHub")))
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
            .when(rows.is_empty(), |column| column.child(muted("No commits.")))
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
                            Button::new(("github-pr-check-link", index), "Details")
                                .label_size(LabelSize::XSmall)
                                .tooltip(Tooltip::text(format!("Opens {}", check_link_host(&url))))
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
                                "Reading Logs\u{2026}"
                            } else {
                                "Fix with Agent"
                            },
                        )
                        .start_icon(Icon::new(IconName::Sparkle).size(IconSize::Small))
                        .label_size(LabelSize::Small)
                        .disabled(fixing)
                        .tooltip(Tooltip::text(format!(
                            "Puts the {} failing check{} and the end of {} logs at this project's \
                             running agent, for you to read over and send",
                            failed.min(super::fix_checks_with_agent::MAX_CHECKS),
                            if failed == 1 { "" } else { "s" },
                            if failed == 1 { "its" } else { "their" },
                        )))
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.fix_checks_with_agent(window, cx)
                            }),
                        ),
                    ),
                )
            })
            .when(rows.is_empty(), |column| column.child(muted("No checks.")))
            .when(!rows.is_empty(), |column| column.child(list_card(rows, cx)))
            .children(more_on_github(details.checks_total, details.checks.len()))
            .into_any_element()
    }

    pub(crate) fn render_files_page(&self, details: &PullRequestDetails, cx: &App) -> AnyElement {
        let rows = details
            .files
            .iter()
            .map(|file| {
                h_flex()
                    .gap_3()
                    .child(
                        Label::new(format!("+{}", file.additions))
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(Color::Success),
                    )
                    .child(
                        Label::new(format!("−{}", file.deletions))
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(Color::Error),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(reveal_hidden_characters(&file.path).into_owned())
                                .size(LabelSize::Small)
                                .buffer_font(cx)
                                .single_line()
                                .truncate(),
                        ),
                    )
                    .child(muted(file_change_label(file.change)))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .gap_2()
            .when(rows.is_empty(), |column| {
                column.child(muted("No changed files."))
            })
            .when(!rows.is_empty(), |column| column.child(list_card(rows, cx)))
            .children(more_on_github(details.files_total, details.files.len()))
            .into_any_element()
    }
}
