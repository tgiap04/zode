use gpui::{AnyElement, IntoElement, Render, Window};
use i18n::{t, tr, tr_plural};
use ui::{
    Callout, Checkbox, ContextMenu, DropdownMenu, DropdownStyle, Modal, ModalFooter, ModalHeader,
    Section, ToggleState, Tooltip, prelude::*,
};

use crate::detail_ui::dialog_width;
use crate::github_filter_chips::compare_page;
use crate::issues::issue_editor_render::{
    composer_field, editor_field, focused_field, render_target_badge,
};
use crate::pull_requests::create_modal::CreatePullRequestDialog;
use crate::pull_requests::create_pull_request::{can_close, issue_reference};
use crate::untrusted_text::reveal_hidden_characters;

impl CreatePullRequestDialog {
    /// `branch → base`, and what will be pushed or left behind.
    fn render_branches(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let into = if self.route.bases.len() > 1 {
            let this = cx.weak_entity();
            let bases = self.route.bases.clone();
            let menu = ContextMenu::build(window, cx, move |menu, _, _| {
                bases.into_iter().fold(menu, |menu, base| {
                    let this = this.clone();
                    menu.entry(base.to_string(), None, move |window, cx| {
                        this.update(cx, |this, cx| this.set_base(base.clone(), window, cx))
                            .ok();
                    })
                })
            });
            DropdownMenu::new("github-create-pr-base", self.base.to_string(), menu)
                .style(DropdownStyle::Outlined)
                .disabled(self.submitting)
                .into_any_element()
        } else {
            Label::new(self.base.to_string())
                .size(LabelSize::Small)
                .into_any_element()
        };
        let from = format!("{}:{}", self.route.head.owner(), self.route.branch);
        let from = reveal_hidden_characters(&from).to_string();
        let uncommitted = self.repository.read(cx).status_summary().count;
        let push = self.route.needs_push.then(|| {
            tr!(
                "The branch is pushed to {head} first.",
                head = self.route.head
            )
        });
        let left_behind = (uncommitted > 0).then(|| {
            tr_plural!(
                uncommitted,
                "{count} file has changes that are not committed and will not be in it.",
                "{count} files have changes that are not committed and will not be in it."
            )
        });
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                Label::new(t("From"))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                div().py_1().child(
                                    Label::new(from)
                                        .size(LabelSize::Small)
                                        .buffer_font(cx)
                                        .truncate(),
                                ),
                            ),
                    )
                    .child(
                        div().pb_1p5().child(
                            Icon::new(IconName::ArrowRight)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .child(div().flex_1().min_w_0().child(editor_field(
                        t("Into"),
                        &self.base_branch,
                        cx,
                    )))
                    .child(div().pb_1().child(into)),
            )
            .children(push.map(|text| Label::new(text).size(LabelSize::Small).color(Color::Muted)))
            .children(left_behind.map(|text| {
                Label::new(text)
                    .size(LabelSize::Small)
                    .color(Color::Warning)
            }))
            .into_any_element()
    }

    fn render_choices(&self, cx: &mut Context<Self>) -> AnyElement {
        let base_branch = self.base_branch_text(cx);
        // GitHub closes issues from the default branch only.
        let is_default = self
            .default_branch
            .as_ref()
            .is_none_or(|default| base_branch.is_empty() || *default == base_branch);
        let issue = self.issue.as_ref().map(|issue| {
            if !can_close(issue) {
                let reference = issue_reference(issue, &self.base);
                return Label::new(tr!("The description will refer to {reference}", reference))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element();
            }
            Checkbox::new(
                "github-create-pr-closes",
                ToggleState::from(self.closes_issue),
            )
            .label({
                let issue = issue_reference(issue, &self.base);
                if is_default {
                    tr!("Close issue {issue} when it is merged", issue)
                } else {
                    tr!(
                        "Close issue {issue} once this reaches the default branch",
                        issue
                    )
                }
            })
            .disabled(self.submitting)
            .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                this.closes_issue = *state == ToggleState::Selected;
                cx.notify();
            }))
            .into_any_element()
        });
        v_flex()
            .gap_1()
            .child(
                Checkbox::new("github-create-pr-draft", ToggleState::from(self.draft))
                    .label(t("Open as a draft"))
                    .disabled(self.submitting)
                    .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                        this.draft = *state == ToggleState::Selected;
                        cx.notify();
                    })),
            )
            .children(issue)
            .into_any_element()
    }

    /// What stands in the way: the pull request that is there already, the
    /// branches chosen, or the last failure.
    fn render_problem(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(open) = self.repeated(cx).cloned() {
            let title = reveal_hidden_characters(&open.title).to_string();
            let callout = Callout::new()
                .severity(Severity::Info)
                .title(tr!(
                    "#{number} is already open for this branch",
                    number = open.number
                ))
                .description(title)
                .actions_slot(
                    Button::new("github-create-pr-open", t("Open it"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_in_app(&open, window, cx);
                            this.cancel(cx);
                        })),
                );
            return Some(callout.into_any_element());
        }
        if let Some(problem) = self.branch_problem(cx) {
            let page = compare_page(&self.base);
            let callout = Callout::new()
                .severity(Severity::Warning)
                .title(t("This branch cannot be opened as it is"))
                .description(problem)
                .actions_slot(
                    Button::new("github-create-pr-compare", t("Compare on GitHub"))
                        .label_size(LabelSize::Small)
                        .on_click(move |_, _, cx| cx.open_url(&page)),
                );
            return Some(callout.into_any_element());
        }
        if let Some(error) = self.lookup_error.clone() {
            let callout = Callout::new()
                .severity(Severity::Warning)
                .title(t("Could not read everything needed from GitHub"))
                .description(error)
                .actions_slot(
                    Button::new("github-create-pr-look-up", t("Try again"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| this.look_up(window, cx))),
                );
            return Some(callout.into_any_element());
        }
        let error = self.error.clone()?;
        Some(
            Callout::new()
                .severity(Severity::Error)
                .title(t("The pull request was not opened"))
                .description(error)
                .into_any_element(),
        )
    }
}

impl Render for CreatePullRequestDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((askpass, _)) = &self.askpass {
            return div()
                .w(dialog_width(rems(34.), window))
                .child(askpass.clone())
                .into_any_element();
        }
        let can_create = self.can_create(cx);
        let writing = self.writing.is_some();
        let target = render_target_badge(
            self.signed_in.session.login(),
            &self.base,
            self.visibility,
            self.lookup_error.clone(),
            cx,
        );
        let branches = self.render_branches(window, cx);
        let choices = self.render_choices(cx);
        let problem = self.render_problem(cx);
        let submit = match (self.submitting, self.draft) {
            (true, _) => t("Opening…"),
            (false, true) => t("Create draft"),
            (false, false) => t("Create pull request"),
        };
        v_flex()
            .key_context("GithubCreatePullRequest")
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| this.cancel(cx)))
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| this.submit(window, cx)),
            )
            // Linux and Windows: Ctrl-↩ is the description's own newline, so
            // it is caught on the way down while Ctrl is held.
            .capture_action(
                cx.listener(|this, _: &editor::actions::Newline, window, cx| {
                    if window.modifiers().secondary() {
                        this.submit(window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .debug_selector(|| "github-create-pull-request-dialog".into())
            .elevation_3(cx)
            .w(dialog_width(rems(42.), window))
            .child(
                Modal::new("github-create-pull-request", None)
                    .header(
                        ModalHeader::new()
                            .icon(Icon::new(IconName::PullRequest).color(Color::Muted))
                            .headline(t("New pull request"))
                            .child(div().pt_1().child(target)),
                    )
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_3()
                                .child(branches)
                                .child(focused_field(
                                    t("Title"),
                                    &self.title,
                                    self.title_error,
                                    window,
                                    cx,
                                ))
                                .child(composer_field(t("Description"), self.description.clone()))
                                .child(choices)
                                .children(problem),
                        ),
                    )
                    .footer(
                        ModalFooter::new()
                            .start_slot(
                                Button::new(
                                    "github-create-pr-write",
                                    if writing {
                                        t("Stop writing")
                                    } else {
                                        t("Write with Agent")
                                    },
                                )
                                .start_icon(
                                    Icon::new(IconName::Sparkle)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                                .loading(writing)
                                .disabled(self.submitting)
                                .tooltip(Tooltip::text(t(
                                    "The commit box's agent writes the title and description \
                                     from the branch's changes",
                                )))
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.write_with_agent(window, cx),
                                )),
                            )
                            .end_slot(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("github-create-pr-cancel", t("Cancel"))
                                            .style(ButtonStyle::Subtle)
                                            .disabled(self.submitting)
                                            .on_click(
                                                cx.listener(|this, _, _window, cx| this.cancel(cx)),
                                            ),
                                    )
                                    .child(
                                        Button::new("github-create-pr-submit", submit)
                                            .style(ButtonStyle::Filled)
                                            .loading(self.submitting)
                                            .disabled(!can_create)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit(window, cx)
                                            })),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
