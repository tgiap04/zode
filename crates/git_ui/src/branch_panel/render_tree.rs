//! Drawing one row of the panel.
//!
//! Every decision about *what* is in the list was already made by
//! `tree::build_rows`. This module only turns a `TreeRow` into pixels.

use gpui::{AnyElement, ClickEvent};
use i18n::t;
use ui::{Disclosure, Tab, Tooltip, prelude::*};

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::{RowKey, TreeRow};

mod agent;
mod branch_row;
mod worktree_card;

/// The mark a checkout carries once agents in it stop asking before they act:
/// the same glyph an agent's tab carries for the same fact.
///
/// Lives here rather than in `worktree_card` only because that file was already
/// within fifteen lines of the 200-line guidance.
pub(super) fn bypass_mark(enabled: bool) -> Option<impl IntoElement> {
    enabled.then(|| {
        div()
            .id("agent-permission-bypass")
            .child(ui::permission_bypass_icon())
            .tooltip(Tooltip::text(t(
                "Agents run in this checkout without permission prompts",
            )))
    })
}

impl BranchPanel {
    pub(crate) fn render_row(
        &self,
        ix: usize,
        row: &TreeRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            TreeRow::Repo {
                id,
                name,
                current_branch,
                expanded,
            } => self.repo_row(ix, *id, name.clone(), current_branch.clone(), *expanded, cx),

            TreeRow::Worktree {
                id,
                worktree,
                agents,
                expanded,
            } => self.worktree_card(ix, *id, worktree, agents, *expanded, row, cx),

            TreeRow::Branches {
                id,
                count,
                expanded,
            } => self.branches_heading(ix, *id, *count, *expanded, cx),

            TreeRow::Branch {
                id,
                branch,
                agents,
                expanded,
            } => self.branch_row(ix, *id, branch, agents, *expanded, row, cx),

            TreeRow::LooseAgents { agents, expanded } => {
                self.loose_agents_card(ix, agents, *expanded, row, cx)
            }

            TreeRow::Empty { label } => h_flex()
                .w_full()
                .px_2()
                .py_1p5()
                .child(
                    Label::new(label.clone())
                        .size(LabelSize::Small)
                        .color(Color::Disabled)
                        .italic(),
                )
                .into_any_element(),
        }
    }

    /// The project heading: an icon, the repository name, and the actions that
    /// belong to the repository rather than to one checkout.
    fn repo_row(
        &self,
        ix: usize,
        id: project::git_store::RepositoryId,
        name: SharedString,
        current_branch: Option<SharedString>,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tooltip = current_branch.unwrap_or_else(|| t("detached HEAD").into());
        let group = SharedString::from(format!("repo-row-{ix}"));
        let menu_is_open = self.menu_is_open();

        h_flex()
            .id(("repo", ix))
            .group(group.clone())
            .debug_selector(|| "repo-row".into())
            .w_full()
            .h(Tab::content_height(cx))
            .pl_2()
            .pr_1p5()
            .gap_1()
            .child(div().debug_selector(|| "repo-disclosure".into()).child(
                Disclosure::new(("repo-disclosure", ix), expanded).on_click(cx.listener(
                    move |panel, _: &ClickEvent, _, cx| {
                        panel.toggle_row(RowKey::Repo(id), cx);
                    },
                )),
            ))
            .child(
                Icon::new(IconName::FolderGit)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(name)
                        .weight(gpui::FontWeight::SEMIBOLD)
                        .truncate(),
                ),
            )
            // Shown on hover, except while a menu is up: the menu opens under the
            // pointer, and a button that vanished with the hover would take the
            // thing that opened the menu away from under it.
            .child(
                IconButton::new(("repo-menu", ix), IconName::Ellipsis)
                    .icon_size(IconSize::Small)
                    .when(!menu_is_open, |button| button.visible_on_hover(group))
                    .on_click(cx.listener(move |panel, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let menu = panel.repo_context_menu(id, window, cx);
                        panel.open_context_menu(menu, event.position(), window, cx);
                    })),
            )
            .when(!menu_is_open, |this| {
                this.tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
            })
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.toggle_row(RowKey::Repo(id), cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                    let menu = panel.repo_context_menu(id, window, cx);
                    panel.open_context_menu(menu, event.position, window, cx);
                }),
            )
            .into_any_element()
    }
}
