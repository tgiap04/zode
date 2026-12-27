use gpui::{AnyElement, IntoElement, Render, Window, list};
use i18n::t;
use ui::{Tab, Tooltip, prelude::*};

use crate::branch_panel::panel::BranchPanel;
use project::git_store::RepositoryId;

impl Render for BranchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_session_store(cx);
        // Rebuilding here rather than on each git event means a burst of events
        // costs one rebuild, and a panel nobody is looking at costs none.
        let rebuilding = self.stale;
        self.refresh_if_stale(cx);
        if rebuilding {
            // A branch may have appeared that nothing is known about yet.
            cx.defer_in(window, Self::ask_pull_requests);
        }
        // After the rebuild: it reads the rows the rebuild just produced.
        self.track_agent_activity(cx);

        let empty = self.rows.is_empty();

        v_flex()
            .key_context("BranchPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_header(cx))
            .children(
                self.repos
                    .first()
                    .map(|repo| repo.id)
                    .and_then(|id| self.render_create_repo_prompt(id, cx)),
            )
            .child(if empty {
                self.render_empty(cx)
            } else {
                list(
                    self.list_state.clone(),
                    cx.processor(|panel, ix: usize, _window, cx| match panel.rows.get(ix) {
                        Some(row) => {
                            let row = row.clone();
                            panel.render_row(ix, &row, cx)
                        }
                        None => div().into_any_element(),
                    }),
                )
                .size_full()
                .into_any_element()
            })
            .children(
                self.repos
                    .first()
                    .filter(|_| !empty)
                    .map(|repo| repo.id)
                    .map(|id| self.render_create_worktree_card(id, cx)),
            )
            .children(self.render_context_menu())
    }
}

impl BranchPanel {
    /// Deferred so the menu paints above the list rather than inside its
    /// scroll area.
    fn render_context_menu(&self) -> Option<AnyElement> {
        let (menu, position, _) = self.context_menu.as_ref()?;
        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(*position)
                    .anchor(gpui::Anchor::TopLeft)
                    .child(menu.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Title, and only the actions that belong to the panel itself.
    ///
    /// The rule here is scope, not count: `+` creates a worktree and the reload button
    /// re-reads the list this panel exists to show, so both act on the panel. Fetch, pull
    /// and push act on one repository, which is why they live on the repository row's own
    /// menu -- putting them here made the header look like the panel's toolbar when it was
    /// really one repository's.
    ///
    /// Both buttons are gated on there being a repository, so neither appears offering
    /// something it cannot do.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let repo_id = self.repos.first().map(|repo| repo.id);
        let reloading = self.reloading;

        h_flex()
            .debug_selector(|| "worktrees-header".into())
            .w_full()
            .flex_none()
            .h(Tab::container_height(cx))
            .px_2()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(Label::panel_title(t("Worktrees")))
            .children(repo_id.map(|id| {
                h_flex()
                    .gap_0p5()
                    .child(
                        IconButton::new("reload-worktrees", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .loading(reloading)
                            .tooltip(move |_, cx| {
                                Tooltip::simple(
                                    if reloading {
                                        t("Reloading Worktrees…")
                                    } else {
                                        t("Reload Worktrees")
                                    },
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.reload(cx);
                            })),
                    )
                    // `+` stays rightmost: it was the only button here, and moving it
                    // would relocate a control people already reach for.
                    .child(
                        IconButton::new("create-worktree", IconName::Plus)
                            .style(ButtonStyle::Filled)
                            .icon_size(IconSize::Small)
                            .tooltip(|_, cx| Tooltip::simple(t("Create Worktree"), cx))
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.open_create_worktree_modal(id, window, cx);
                            })),
                    )
            }))
            .into_any_element()
    }

    /// A dashed card at the foot of the list: the same action as the header's `+`, where a
    /// person who has read to the end of the list is looking for it.
    fn render_create_worktree_card(&self, id: RepositoryId, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        div()
            .w_full()
            .flex_none()
            .px_2()
            .py_2()
            .child(
                h_flex()
                    .id("worktrees-create-card")
                    .debug_selector(|| "worktrees-create-card".into())
                    .w_full()
                    .h(px(36.))
                    .gap_1p5()
                    .justify_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border_selected)
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.element_hover))
                    .child(
                        Icon::new(IconName::Plus)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(t("Create worktree for a branch"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.open_create_worktree_modal(id, window, cx);
                    })),
            )
            .into_any_element()
    }

    /// Distinguishes "this project has no git repository" from "the panel is
    /// broken" -- a blank panel says neither.
    fn render_empty(&self, _cx: &Context<Self>) -> AnyElement {
        v_flex()
            .debug_selector(|| "worktrees-empty".into())
            .size_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_1()
            .child(
                div()
                    .debug_selector(|| "worktrees-empty-message".into())
                    .child(Label::new(t("No git repository in this project")).color(Color::Muted)),
            )
            .into_any_element()
    }
}
