use gpui::{AnyElement, DismissEvent, Render, Window};
use i18n::{t, tr, tr_plural};
use itertools::Itertools as _;
use ui::{Checkbox, Modal, ModalFooter, ModalHeader, Section, ToggleState, Tooltip, prelude::*};

use super::*;

impl SeveralRepositoriesModal {
    fn render_row(&self, index: usize, take: Take, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[index];
        let repository = row.repository.read(cx);
        let changes = Changes::of(repository);
        let running = self.running.is_some();
        let done = matches!(row.progress, Progress::Done(_));
        let state: AnyElement = match &row.progress {
            Progress::Running => h_flex()
                .gap_1()
                .child(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(t("Working…"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
            Progress::Done(outcome) => render_outcome(index, outcome),
            Progress::Waiting | Progress::Failed(_) => {
                let (text, color) = if row.committed {
                    (t("Committed, not pushed").to_string(), Color::Muted)
                } else {
                    change_summary(changes, take)
                };
                Label::new(text)
                    .size(LabelSize::Small)
                    .color(color)
                    .into_any_element()
            }
        };
        let target = (self.after == After::PullRequest && !done).then(|| {
            pull_request_host(repository, cx)
                .and_then(|host| host.target(repository))
                .map_or(t("\u{2192} not on GitHub").to_string(), |target| {
                    format!("\u{2192} {target}")
                })
        });
        let failure = match &row.progress {
            Progress::Failed(error) => Some(error.clone()),
            _ => None,
        };
        v_flex()
            .py_1()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Checkbox::new(
                                    ("several-repositories-choice", index),
                                    ToggleState::from(row.chosen),
                                )
                                .disabled(running || done)
                                .label(repository.display_name())
                                .on_click(cx.listener(
                                    move |this, state: &ToggleState, _window, cx| {
                                        this.rows[index].chosen = *state == ToggleState::Selected;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                Label::new(branch_label(repository))
                                    .size(LabelSize::Small)
                                    .buffer_font(cx)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .children(target.map(|target| {
                                Label::new(target)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate()
                            })),
                    )
                    .child(div().flex_none().child(state)),
            )
            .children(failure.map(|error| {
                div()
                    .id(("several-repositories-error", index))
                    .pl_6()
                    .max_h_32()
                    .overflow_y_scroll()
                    .child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            }))
            .into_any_element()
    }

    fn render_options(&self, take: Take, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let check = |id: &'static str, label: &'static str, on: bool| {
            Checkbox::new(id, ToggleState::from(on))
                .label(label)
                .disabled(running)
        };
        v_flex()
            .gap_1()
            .when(take != Take::Staged, |column| {
                column.child(
                    check(
                        "several-repositories-new-files",
                        t("Add new files too"),
                        self.with_new_files,
                    )
                    .on_click(cx.listener(
                        |this, state: &ToggleState, _window, cx| {
                            this.with_new_files = *state == ToggleState::Selected;
                            cx.notify();
                        },
                    )),
                )
            })
            .child(
                check(
                    "several-repositories-push",
                    t("Push"),
                    self.after != After::Nothing,
                )
                .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                    this.after = match state {
                        ToggleState::Selected => After::Push,
                        _ => After::Nothing,
                    };
                    cx.notify();
                })),
            )
            .child(
                check(
                    "several-repositories-pull-requests",
                    t("Push and open a pull request into each default branch"),
                    self.after == After::PullRequest,
                )
                .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                    this.after = match state {
                        ToggleState::Selected => After::PullRequest,
                        _ => After::Push,
                    };
                    cx.notify();
                })),
            )
            .when(self.after == After::PullRequest, |column| {
                column.child(
                    v_flex()
                        .pl_6()
                        .gap_1()
                        .child(
                            check("several-repositories-draft", t("As drafts"), self.draft)
                                .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                                    this.draft = *state == ToggleState::Selected;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Label::new(t(
                                "Opened with the account signed in to Zode's GitHub tab. A fork's \
                                 goes to the repository it was made from.",
                            ))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        ),
                )
            })
            .into_any_element()
    }
}

/// What the commit takes from a repository, and what it leaves.
pub(super) fn change_summary(changes: Changes, take: Take) -> (String, Color) {
    if changes.conflicts > 0 {
        return (
            tr_plural!(
                changes.conflicts,
                "{count} file in conflict",
                "{count} files in conflict"
            ),
            Color::Error,
        );
    }
    let taken = take.count(changes);
    if !changes.any() {
        return (t("No changes").to_string(), Color::Muted);
    }
    let text = if take == Take::Staged {
        tr_plural!(taken, "{count} file staged", "{count} files staged")
    } else if take == Take::Tracked && changes.new > 0 {
        tr_plural!(
            taken,
            "{count} file, {left_out} new left out",
            "{count} files, {left_out} new left out",
            left_out = changes.new
        )
    } else {
        tr_plural!(taken, "{count} file", "{count} files")
    };
    (text, Color::Muted)
}

impl Render for SeveralRepositoriesModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((askpass, _)) = &self.askpass {
            return div().w(rems(34.)).child(askpass.clone()).into_any_element();
        }
        let take = self.take(cx);
        let rows: Vec<AnyElement> = (0..self.rows.len())
            .map(|index| self.render_row(index, take, cx))
            .collect();
        let options = self.render_options(take, cx);
        let differing = self.differing_branches(cx);
        let running = self.running.is_some();
        let all_done = self.all_done();
        let failed = self
            .rows
            .iter()
            .any(|row| matches!(row.progress, Progress::Failed(_)));
        let confirm = match (running, failed) {
            (true, _) => t("Working…"),
            (false, true) => t("Try Again"),
            (false, false) => t("Commit"),
        };
        v_flex()
            .key_context("SeveralRepositoriesModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _window, cx| cx.emit(DismissEvent)))
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| this.run(window, cx)),
            )
            // Ctrl-Enter is the message's own newline on Linux and Windows.
            .capture_action(
                cx.listener(|this, _: &editor::actions::Newline, window, cx| {
                    if window.modifiers().secondary() {
                        this.run(window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .debug_selector(|| "several-repositories-modal".into())
            .elevation_3(cx)
            .w(rems(40.))
            .child(
                Modal::new("several-repositories", None)
                    .header(ModalHeader::new().headline(t("Commit in several repositories")))
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .id("several-repositories-list")
                                        .max_h_64()
                                        .overflow_y_scroll()
                                        .children(rows),
                                )
                                .children(differing.map(|branches| {
                                    Label::new(tr!(
                                        "They are on different branches: {branches}.",
                                        branches = branches.join(", ")
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Warning)
                                }))
                                .child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(cx.theme().colors().border)
                                        .bg(cx.theme().colors().editor_background)
                                        .child(self.message.clone()),
                                )
                                .child(options),
                        ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(
                                        "several-repositories-close",
                                        if all_done { t("Close") } else { t("Cancel") },
                                    )
                                    .disabled(running)
                                    .on_click(
                                        cx.listener(|_, _, _window, cx| cx.emit(DismissEvent)),
                                    ),
                                )
                                .when(!all_done, |row| {
                                    row.child(
                                        Button::new("several-repositories-run", confirm)
                                            .style(ButtonStyle::Filled)
                                            .loading(running)
                                            .disabled(!self.can_run(cx))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.run(window, cx)
                                            })),
                                    )
                                }),
                        ),
                    ),
            )
            .into_any_element()
    }
}

fn render_outcome(index: usize, outcome: &Outcome) -> AnyElement {
    let steps = [
        outcome.committed.then_some(t("Committed")),
        outcome.pushed.then_some(t("Pushed")),
    ];
    h_flex()
        .gap_1p5()
        .child(
            Icon::new(IconName::Check)
                .size(IconSize::Small)
                .color(Color::Success),
        )
        .child(
            Label::new(steps.into_iter().flatten().join(", "))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .children(outcome.pull_request.as_ref().map(|pull_request| {
            let url = pull_request.url.clone();
            let tooltip = if pull_request.was_open {
                t("It was open already")
            } else {
                t("Opens the pull request in the browser")
            };
            Button::new(
                ("several-repositories-pull-request", index),
                format!("#{}", pull_request.number),
            )
            .label_size(LabelSize::Small)
            .tooltip(Tooltip::text(tooltip))
            .on_click(move |_, _, cx| {
                if url.starts_with("https://") {
                    cx.open_url(&url);
                }
            })
        }))
        .into_any_element()
}
