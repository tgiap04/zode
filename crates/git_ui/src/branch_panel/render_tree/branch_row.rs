//! A repository's local branches: the heading, one row per branch with the
//! agents that ran on it, and the switch a click on a branch asks for.

use std::sync::Arc;

use git::repository::Branch;
use gpui::{AnyElement, ClickEvent};
use project::git_store::RepositoryId;
use ui::{Disclosure, Tooltip, prelude::*};

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::{AgentEntry, RowKey, TreeRow};

impl BranchPanel {
    pub(super) fn branches_heading(
        &self,
        ix: usize,
        id: RepositoryId,
        count: usize,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(("branches-heading", ix))
            .debug_selector(|| "branches-heading".into())
            .w_full()
            .px_2()
            .pt_1p5()
            .pb_0p5()
            .gap_1()
            .child(Disclosure::new(("branches-disclosure", ix), expanded))
            .child(
                Label::new(format!("Branches · {count}"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.toggle_row(RowKey::Branches(id), cx);
            }))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn branch_row(
        &self,
        ix: usize,
        id: RepositoryId,
        branch: &Branch,
        agents: &Arc<[AgentEntry]>,
        expanded: bool,
        row: &TreeRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name: SharedString = branch.name().to_string().into();
        let age = branch
            .most_recent_commit
            .as_ref()
            .and_then(|commit| u64::try_from(commit.commit_timestamp).ok())
            .map(|seconds| {
                super::agent::compact_age(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
                )
            });
        let tooltip = SharedString::from(format!("Switch this checkout to {name}"));
        let switch_to = name.clone();
        let menu_for = name.clone();
        let is_pinned = self.branch_is_pinned(id, &name, cx);
        let background = cx.theme().colors().panel_background;

        div()
            .w_full()
            .px_2()
            .child(
                v_flex()
                    .id(("branch", ix))
                    .debug_selector({
                        let name = name.clone();
                        move || format!("branch-row:{name}")
                    })
                    .w_full()
                    .px(px(8.))
                    .py_1()
                    .gap_0p5()
                    .rounded(px(7.))
                    .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(name)
                                        .size(LabelSize::Small)
                                        .color(Color::Custom(ui::brand_text_secondary(cx)))
                                        .truncate(),
                                ),
                            )
                            .when(is_pinned, |this| {
                                this.child(
                                    Icon::new(IconName::Pin)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                            })
                            .children(age.map(|age| {
                                Label::new(age)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Disabled)
                            })),
                    )
                    .children(self.render_agents(
                        ix,
                        agents,
                        expanded,
                        row.toggle_key(),
                        background,
                        cx,
                    ))
                    .when(!self.menu_is_open(), |this| {
                        this.tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
                    })
                    .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                        panel.switch_branch(id, switch_to.to_string(), window, cx);
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            let menu = panel.branch_context_menu(id, menu_for.clone(), window, cx);
                            panel.open_context_menu(menu, event.position, window, cx);
                        }),
                    ),
            )
            .into_any_element()
    }
}
