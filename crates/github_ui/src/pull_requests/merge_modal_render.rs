use gpui::{IntoElement, Render, Window};
use i18n::{t, tr};
use ui::{Checkbox, Modal, ModalFooter, ModalHeader, Section, ToggleState, prelude::*};

use crate::detail_ui::dialog_width;
use crate::issues::{render_target, target_line};
use crate::pull_requests::merge_modal::{MergeDialog, MergeMode, MergePhase};
use crate::untrusted_text::reveal_hidden_characters;

impl MergeDialog {
    fn summary_line(&self) -> String {
        let pull_request = &self.details.pull_request;
        format!(
            "#{} {} — {} → {}",
            pull_request.number,
            reveal_hidden_characters(&pull_request.title),
            reveal_hidden_characters(&pull_request.head_ref_name),
            reveal_hidden_characters(&pull_request.base_ref_name),
        )
    }

    fn render_methods(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(self.options.methods.iter().copied().map(|method| {
                Button::new(("github-merge-method", method as usize), method.label())
                    .label_size(LabelSize::Small)
                    .toggle_state(self.method == method)
                    .on_click(cx.listener(move |this, _, _window, cx| this.set_method(method, cx)))
            }))
    }

    fn render_wait_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.options.offers_auto_merge.then(|| {
            Checkbox::new(
                "github-merge-when-checks-pass",
                ToggleState::from(self.mode == MergeMode::WhenChecksPass),
            )
            .label(t("Merge when checks pass"))
            .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                this.set_when_checks_pass(*state == ToggleState::Selected, cx)
            }))
            .into_any_element()
        })
    }

    /// What a merge queue means for the choices above.
    fn queue_note(&self) -> Option<&'static str> {
        match self.mode {
            MergeMode::Queue => Some(t(
                "The merge queue tests it with what is ahead of it, then merges it.",
            )),
            MergeMode::WhenChecksPass if self.details.is_merge_queue_enabled => Some(t(
                "GitHub adds it to the merge queue once its requirements are met. The queue \
                 decides how it is merged.",
            )),
            MergeMode::WhenChecksPass => Some(t("GitHub merges it once its requirements are met.")),
            MergeMode::Now => None,
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self.mode {
            MergeMode::Now => self.method.label(),
            MergeMode::WhenChecksPass => t("Merge when checks pass"),
            MergeMode::Queue => t("Add to Merge Queue"),
        }
    }

    fn render_branch_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.mode != MergeMode::Now {
            return None;
        }
        if self.options.github_deletes_branch {
            return Some(
                Label::new(t(
                    "GitHub deletes the head branch after the merge (repository setting).",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            );
        }
        self.options.offers_branch_deletion.then(|| {
            Checkbox::new(
                "github-merge-delete-branch",
                ToggleState::from(self.delete_branch),
            )
            .label(tr!(
                "Delete {head_ref_name} after merging",
                head_ref_name = reveal_hidden_characters(&self.details.pull_request.head_ref_name)
            ))
            .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                this.set_delete_branch(*state == ToggleState::Selected, cx)
            }))
            .into_any_element()
        })
    }

    fn phase_line(&self) -> Option<(String, Color)> {
        match &self.phase {
            MergePhase::Confirming => None,
            MergePhase::Merging => Some((
                match self.mode {
                    MergeMode::Now => t("Merging…"),
                    MergeMode::WhenChecksPass => t("Turning on auto-merge…"),
                    MergeMode::Queue => t("Adding to the merge queue…"),
                }
                .to_string(),
                Color::Muted,
            )),
            MergePhase::Merged { branch_note } => Some((
                match branch_note {
                    Some(note) => tr!("Merged. {note}", note),
                    None => t("Merged.").to_string(),
                },
                Color::Success,
            )),
            MergePhase::AutoMergeEnabled => Some((
                t("Auto-merge is on. GitHub merges it once its requirements are met.").to_string(),
                Color::Success,
            )),
            MergePhase::AddedToQueue => {
                Some((t("Added to the merge queue.").to_string(), Color::Success))
            }
            MergePhase::Unclear(error) => Some((
                tr!("{error} The pull request was reloaded.", error),
                Color::Warning,
            )),
            MergePhase::HeadChanged => Some((
                t("New commits were pushed since this opened. Nothing was merged; the pull request was reloaded.")
                    .to_string(),
                Color::Warning,
            )),
            MergePhase::NoLongerMergeable(reason) => Some((
                tr!("Nothing was merged: {reason} The pull request was reloaded.", reason),
                Color::Warning,
            )),
            MergePhase::Failed(error) => Some((
                format!(
                    "{}: {error}",
                    match self.mode {
                        MergeMode::Now => t("Not merged"),
                        MergeMode::WhenChecksPass => t("Auto-merge was not turned on"),
                        MergeMode::Queue => t("Not added to the queue"),
                    }
                ),
                Color::Error,
            )),
        }
    }
}

impl Render for MergeDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let confirming = self.phase == MergePhase::Confirming;
        let target = target_line(&self.login, &self.key.repository, self.visibility);
        let branch_choice = self.render_branch_choice(cx);
        let wait_choice = self.render_wait_choice(cx);
        let queue_note = self.queue_note();
        // A merge queue merges its own way, whatever method is asked for.
        let chooses_method = self.mode != MergeMode::Queue && !self.details.is_merge_queue_enabled;
        let phase_line = self.phase_line();
        v_flex()
            .key_context("GithubMergePullRequest")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| this.cancel(cx)))
            .elevation_3(cx)
            .w(dialog_width(rems(34.), window))
            .child(
                Modal::new("github-merge-pull-request", None)
                    .header(ModalHeader::new().headline(match self.mode {
                        MergeMode::Queue => t("Add to merge queue"),
                        _ => t("Merge pull request"),
                    }))
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_2()
                                .child(render_target(target, self.visibility_error.clone()))
                                .when(self.visibility_error.is_some(), |column| {
                                    column.child(
                                        h_flex()
                                            .debug_selector(|| {
                                                "github-merge-visibility-retry".to_string()
                                            })
                                            .child(
                                                Button::new(
                                                    "github-merge-visibility-retry",
                                                    t("Retry"),
                                                )
                                                .label_size(LabelSize::Small)
                                                .on_click(cx.listener(|this, _, _window, cx| {
                                                    this.retry_visibility(cx)
                                                })),
                                            ),
                                    )
                                })
                                .child(Label::new(self.summary_line()))
                                .child(
                                    Label::new(tr!(
                                        "Into {base_ref_name}",
                                        base_ref_name = reveal_hidden_characters(
                                            &self.details.pull_request.base_ref_name
                                        )
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                                )
                                .when(confirming, |column| {
                                    column
                                        .when(chooses_method, |column| {
                                            column.child(self.render_methods(cx))
                                        })
                                        .children(wait_choice)
                                        .children(branch_choice)
                                        .children(queue_note.map(|note| {
                                            Label::new(note)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted)
                                        }))
                                })
                                .when_some(phase_line, |column, (text, color)| {
                                    column.child(Label::new(text).color(color))
                                }),
                        ),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(
                                        "github-merge-cancel",
                                        if confirming { t("Cancel") } else { t("Close") },
                                    )
                                    .disabled(self.phase == MergePhase::Merging)
                                    .on_click(cx.listener(|this, _, _window, cx| this.cancel(cx))),
                                )
                                .when(confirming, |row| {
                                    row.child(
                                        Button::new("github-merge-confirm", self.confirm_label())
                                            .style(ButtonStyle::Filled)
                                            .disabled(self.visibility.is_none())
                                            .on_click(
                                                cx.listener(|this, _, _window, cx| {
                                                    this.confirm(cx)
                                                }),
                                            ),
                                    )
                                }),
                        ),
                    ),
            )
    }
}
