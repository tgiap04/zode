use super::*;
use i18n::{t, tr};

impl GitPanel {
    pub(crate) fn render_remote_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let branch = self.active_repository.as_ref()?.read(cx).branch.clone();
        if !self.can_push_and_pull(cx) {
            return None;
        }
        Some(
            h_flex()
                .gap_1()
                .flex_shrink_0()
                .when_some(branch, |this, branch| {
                    let focus_handle = Some(self.focus_handle(cx));

                    this.children(render_remote_button(
                        "remote-button",
                        &branch,
                        focus_handle,
                        true,
                    ))
                })
                .into_any_element(),
        )
    }

    /// The commit editor, its Commit button and the amend notice, stacked above the file list.
    pub(super) fn render_commit_box(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.active_repository.as_ref()?;
        let focused = self
            .commit_editor
            .focus_handle(cx)
            .contains_focused(window, cx);
        let field = FieldColors::resolve(focused, cx);
        let mut panel_editor_style = panel_editor_style(true, window, cx);
        panel_editor_style.background = field.background;
        let expand_tooltip_focus_handle = self.commit_editor.focus_handle(cx);
        let generate_button = self.render_generate_commit_message_button(cx);
        let corner_buttons = if generate_button.is_some() { 2 } else { 1 };

        Some(
            v_flex()
                .w_full()
                .flex_none()
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(commit_box::GAP))
                        .p(px(commit_box::PADDING_X))
                        .child(
                            div()
                                .id("commit-editor-container")
                                .debug_selector(|| "commit-editor-container".into())
                                .relative()
                                .w_full()
                                .min_h(px(commit_box::EDITOR_MIN_HEIGHT))
                                .px(px(commit_box::PADDING_X))
                                .py_2()
                                .rounded(px(commit_box::RADIUS))
                                .border_1()
                                .border_color(field.border)
                                .bg(field.background)
                                .shadow(field.ring_shadow())
                                .cursor_text()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    window.focus(&this.commit_editor.focus_handle(cx), cx);
                                }))
                                .child(
                                    div()
                                        // Room for the buttons parked in the top right corner.
                                        .map(|this| {
                                            if corner_buttons == 2 {
                                                this.pr_12()
                                            } else {
                                                this.pr_5()
                                            }
                                        })
                                        .on_action(|&zode_actions::editor::MoveUp, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_action(|&zode_actions::editor::MoveDown, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(EditorElement::new(
                                            &self.commit_editor,
                                            panel_editor_style,
                                        )),
                                )
                                .child(
                                    // Side by side: the field is one line tall until the user
                                    // types more, so a stacked button would hang out of it.
                                    h_flex()
                                        .absolute()
                                        .top_1()
                                        .right_1()
                                        .gap_0p5()
                                        .children(generate_button)
                                        .child(
                                            div()
                                                .opacity(0.5)
                                                .hover(|this| this.opacity(1.0))
                                                .child(
                                                    panel_icon_button(
                                                        "expand-commit-editor",
                                                        IconName::Maximize,
                                                    )
                                                    .icon_size(IconSize::Small)
                                                    .tooltip(move |_window, cx| {
                                                        Tooltip::for_action_in(
                                                            t("Open Commit Modal"),
                                                            &git::ExpandCommitEditor,
                                                            &expand_tooltip_focus_handle,
                                                            cx,
                                                        )
                                                    })
                                                    .on_click(cx.listener({
                                                        move |_, _, window, cx| {
                                                            window.dispatch_action(
                                                                git::ExpandCommitEditor
                                                                    .boxed_clone(),
                                                                cx,
                                                            )
                                                        }
                                                    })),
                                                ),
                                        ),
                                ),
                        )
                        .child(self.render_commit_button(cx)),
                )
                .when(self.amend_pending, |this| {
                    this.child(self.render_pending_amend(cx))
                })
                .children(self.render_last_commit(cx)),
        )
    }

    /// The last commit's subject, click-through to its diff and hover card.
    ///
    /// The Uncommit and Open Git Graph buttons that shared the old previous-commit row moved into
    /// the `Changes` overflow menu, but this display has no home until the `Commits` section
    /// exists, and the relocation rule forbids removing it before then.
    // TODO(phase-04): the Commits section supersedes this.
    fn render_last_commit(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let active_repository = self.active_repository.as_ref()?;
        let commit = active_repository
            .read(cx)
            .branch
            .as_ref()?
            .most_recent_commit
            .as_ref()?
            .clone();
        let workspace = self.workspace.clone();
        let this = cx.entity();

        Some(
            h_flex().w_full().flex_none().px_2().py_1().child(
                div()
                    .id("commit-msg-hover")
                    .cursor_pointer()
                    .px_1()
                    .rounded_sm()
                    .overflow_hidden()
                    .line_clamp(1)
                    .hover(|s| s.bg(cx.theme().colors().element_hover))
                    .child(
                        Label::new(tr!("Last: {subject}", subject = commit.subject))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .on_click({
                        let commit = commit.clone();
                        let repo = active_repository.downgrade();
                        move |_, window, cx| {
                            CommitView::open(
                                commit.sha.to_string(),
                                repo.clone(),
                                workspace.clone(),
                                None,
                                None,
                                window,
                                cx,
                            );
                        }
                    })
                    .hoverable_tooltip({
                        let repo = active_repository.clone();
                        move |window, cx| {
                            GitPanelMessageTooltip::new(
                                this.clone(),
                                commit.sha.clone(),
                                repo.clone(),
                                window,
                                cx,
                            )
                            .into()
                        }
                    }),
            ),
        )
    }

    fn render_commit_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_commit, tooltip) = self.configure_commit_button(cx);
        let title = self.commit_button_title();
        let commit_tooltip_focus_handle = self.commit_editor.focus_handle(cx);
        let amend = self.amend_pending();
        let signoff = self.signoff_enabled;

        let label_color = if self.pending_commit.is_some() {
            Color::Disabled
        } else {
            Color::Default
        };

        div()
            .id("commit-wrapper")
            .w_full()
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                this.show_placeholders =
                    *hovered && !this.has_staged_changes() && !this.has_unstaged_conflicts();
                cx.notify()
            }))
            .child(
                h_flex()
                    .id("commit-button-group")
                    .debug_selector(|| "commit-button-group".into())
                    .w_full()
                    .rounded(px(commit_box::RADIUS))
                    .shadow(button_lift_shadows(cx))
                    .child(
                        div().flex_grow().child(
                            ButtonLike::new_rounded_left(ElementId::Name(
                                format!("split-button-left-{}", title).into(),
                            ))
                            .style(ButtonStyle::Brand)
                            .full_width()
                            .size(ButtonSize::Large)
                            .child(
                                Label::new(title)
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::SEMIBOLD)
                                    .color(label_color),
                            )
                            .on_click({
                                let git_panel = cx.weak_entity();
                                move |_, window, cx| {
                                    telemetry::event!("Git Committed", source = "Git Panel");
                                    git_panel
                                        .update(cx, |git_panel, cx| {
                                            git_panel.commit_changes(
                                                CommitOptions {
                                                    amend,
                                                    signoff,
                                                    allow_empty: false,
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }
                            })
                            .disabled(!can_commit || self.modal_open)
                            .tooltip({
                                let handle = commit_tooltip_focus_handle.clone();
                                move |_window, cx| {
                                    if can_commit {
                                        Tooltip::with_meta_in(
                                            tooltip,
                                            Some(if amend { &git::Amend } else { &git::Commit }),
                                            format!(
                                                "git commit{}{}",
                                                if amend { " --amend" } else { "" },
                                                if signoff { " --signoff" } else { "" }
                                            ),
                                            &handle.clone(),
                                            cx,
                                        )
                                    } else {
                                        Tooltip::simple(tooltip, cx)
                                    }
                                }
                            }),
                        ),
                    )
                    .child(
                        div()
                            .h(ButtonSize::Large.rems())
                            .w_px()
                            .bg(cx.theme().colors().border_focused),
                    )
                    .child(self.render_git_commit_menu(
                        ElementId::Name(format!("split-button-right-{}", title).into()),
                        Some(commit_tooltip_focus_handle),
                        cx,
                    )),
            )
    }

    fn render_pending_amend(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .py_1p5()
            .px_2()
            .gap_1p5()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().colors().border.opacity(0.8))
            .child(
                div()
                    .flex_grow()
                    .overflow_hidden()
                    .max_w(relative(0.85))
                    .child(
                        Label::new(t("This will update your most recent commit."))
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
            )
            .child(
                panel_button(t("Cancel"))
                    .size(ButtonSize::Default)
                    .on_click(cx.listener(|this, _, _, cx| this.set_amend_pending(false, cx))),
            )
    }
}
