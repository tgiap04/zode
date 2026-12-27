//! One checkout, drawn as a card.
//!
//! The card is the panel's whole object now: which checkout, where it is, and
//! what has been running in it. Its border encloses the agents too -- that
//! border is what says they belong to this checkout and not the next one.

use std::sync::Arc;

use git::repository::Worktree as GitWorktree;
use gpui::{AnyElement, ClickEvent};
use i18n::t;
use project::git_store::RepositoryId;
use ui::{
    Chip, CommonAnimationExt as _, Indicator, Tooltip, brand_border_hover, brand_raised_highlight,
    design_metrics::worktree_card as metrics, inset_top_highlight, prelude::*,
};

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::{AgentEntry, TreeRow, worktree_label};

/// The checkout being dragged, by path.
///
/// A path and not an index: the list rebuilds while a drag is in flight -- a
/// git event is enough -- and an index would then name a different card.
#[derive(Clone)]
pub(crate) struct DraggedCheckout(pub(crate) std::path::PathBuf);

/// What follows the cursor during a drag.
struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .border_1()
            .border_color(cx.theme().colors().border_focused)
            .child(Label::new(self.0.clone()).size(LabelSize::Small))
    }
}

/// The fill and outline of a checkout's card: the one this window is in is raised under the strong
/// border, the others sit on the editor fill under the ordinary one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CardColors {
    background: gpui::Hsla,
    border: gpui::Hsla,
}

impl CardColors {
    fn resolve(is_current: bool, cx: &App) -> Self {
        let colors = cx.theme().colors();
        if is_current {
            Self {
                background: colors.element_background,
                border: colors.border_focused,
            }
        } else {
            Self {
                background: colors.editor_background,
                border: colors.border,
            }
        }
    }
}

impl BranchPanel {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn worktree_card(
        &self,
        ix: usize,
        id: RepositoryId,
        worktree: &GitWorktree,
        agents: &Arc<[AgentEntry]>,
        expanded: bool,
        row: &TreeRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label: SharedString = worktree_label(worktree).into();
        let path: SharedString = worktree.path.display().to_string().into();
        let is_current = self.is_current_checkout(worktree, cx);
        let is_pinned = self.pinned(cx).contains(&worktree.path);
        let reloading_sessions = self.is_reloading_sessions(&worktree.path);
        let bypass_on = self.bypass_host(cx).is_some_and(|host| {
            agent_ui::PermissionBypassStore::global(cx)
                .read(cx)
                .is_enabled(&host, &worktree.path)
        });
        let toggle_key = row.toggle_key();
        let switch_to = worktree.clone();
        let menu_for = worktree.clone();
        let drag_path = worktree.path.clone();
        let drop_path = worktree.path.clone();
        let drag_label = label.clone();

        let CardColors { background, border } = CardColors::resolve(is_current, cx);
        let hover_border = brand_border_hover(cx);
        let highlight = brand_raised_highlight(cx);
        let tooltip = path.clone();

        // Wrapped rather than given margins directly: the card has to be
        // `w_full` to fill the panel instead of shrinking to its text, and a
        // `w_full` element with margins overflows its parent.
        div()
            .w_full()
            .px_2()
            .py_1()
            .child(
                v_flex()
                    .id(("worktree", ix))
                    .debug_selector(|| "worktree-card".into())
                    .relative()
                    .w_full()
                    .px(px(metrics::PADDING_X))
                    .py(px(metrics::PADDING_Y))
                    .gap(px(metrics::GAP))
                    .rounded(px(metrics::RADIUS))
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .when(!is_current, |this| {
                        this.hover(|style| style.border_color(hover_border))
                    })
                    .when(is_current, |this| {
                        this.child(inset_top_highlight(highlight, px(metrics::RADIUS - 1.)))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(Indicator::dot().color(if is_current {
                                Color::Success
                            } else {
                                Color::Disabled
                            }))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(label)
                                        .truncate()
                                        .weight(if is_current {
                                            gpui::FontWeight::SEMIBOLD
                                        } else {
                                            gpui::FontWeight::MEDIUM
                                        })
                                        .color(if is_current {
                                            Color::Default
                                        } else {
                                            Color::Custom(ui::brand_text_secondary(cx))
                                        }),
                                ),
                            )
                            .when(reloading_sessions, |this| {
                                this.child(
                                    Icon::new(IconName::LoadCircle)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted)
                                        .with_keyed_rotate_animation(
                                            ("worktree-sessions-reloading", ix),
                                            2,
                                        ),
                                )
                            })
                            // "main" rather than "current": which checkout the
                            // window is in is already said by the dot and the
                            // background, while which one is the repository's
                            // own is a fact about the repository.
                            .children(super::bypass_mark(bypass_on))
                            .when(is_pinned, |this| {
                                this.child(
                                    Icon::new(IconName::Pin)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                            })
                            .when(worktree.is_prunable, |this| {
                                this.child(
                                    div()
                                        .debug_selector(|| "worktree-path-missing".into())
                                        .child(
                                            Chip::new(t("Path missing"))
                                                .label_size(LabelSize::XSmall)
                                                .label_color(Color::Error)
                                                .bg_color(gpui::transparent_black())
                                                .border_color(cx.theme().status().error_border)
                                                .tooltip(Tooltip::text(
                                                    t("Git cannot find this checkout on disk. `git worktree prune` removes the entry."),
                                                )),
                                        ),
                                )
                            })
                            .when(worktree.is_main, |this| {
                                this.child(
                                    Chip::new("main")
                                        .label_size(LabelSize::XSmall)
                                        .label_color(Color::Muted),
                                )
                            }),
                    )
                    .child(
                        Label::new(path)
                            .size(LabelSize::Caption)
                            .buffer_font(cx)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .children(self.render_card_pull_request(ix, id, worktree.branch_name(), cx))
                    .children(self.render_checkout_notes(ix, &worktree.path, cx))
                    .children(self.render_listening_ports(ix, &worktree.path, cx))
                    .children(self.render_agents(ix, agents, expanded, toggle_key, cx))
                    .when(!self.menu_is_open(), |this| {
                        this.tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
                    })
                    .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                        panel.switch_to_worktree(&switch_to, window, cx);
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            let menu = panel.checkout_context_menu(id, &menu_for, window, cx);
                            panel.open_context_menu(menu, event.position, window, cx);
                        }),
                    )
                    .on_drag(DraggedCheckout(drag_path), move |_, _, _, cx| {
                        cx.new(|_| DragPreview(drag_label.clone()))
                    })
                    .drag_over::<DraggedCheckout>(|style, _, _, cx| {
                        style.border_color(cx.theme().colors().drop_target_background)
                    })
                    .on_drop(
                        cx.listener(move |panel, dragged: &DraggedCheckout, _window, cx| {
                            panel.reorder_checkout(&dragged.0, &drop_path, cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    /// The agents that ran in this workspace outside every checkout. Drawn as a
    /// card like a checkout's so it reads as one more place agents ran, but
    /// with nothing to switch to: it is no checkout, so a click does nothing
    /// beyond what its own rows do.
    pub(super) fn loose_agents_card(
        &self,
        ix: usize,
        agents: &Arc<[AgentEntry]>,
        expanded: bool,
        row: &TreeRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let CardColors { background, border } = CardColors::resolve(false, cx);
        div()
            .w_full()
            .px_2()
            .py_1()
            .child(
                v_flex()
                    .id(("loose-agents", ix))
                    .debug_selector(|| "loose-agents-card".into())
                    .w_full()
                    .px(px(metrics::PADDING_X))
                    .py(px(metrics::PADDING_Y))
                    .gap(px(metrics::GAP))
                    .rounded(px(metrics::RADIUS))
                    .border_1()
                    .border_dashed()
                    .border_color(border)
                    .bg(background)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Folder)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(t("Outside any branch or worktree"))
                                    .truncate()
                                    .weight(gpui::FontWeight::MEDIUM)
                                    .color(Color::Custom(ui::brand_text_secondary(cx))),
                            ),
                    )
                    .children(self.render_agents(ix, agents, expanded, row.toggle_key(), cx)),
            )
            .into_any_element()
    }

    /// Whether this window is looking at this checkout.
    ///
    /// Through the same `checkout_containing` the agent list uses, and for the
    /// same reason it exists: a bare prefix test says yes for every checkout a
    /// root sits under, and a worktree kept inside the repository sits under
    /// the main one too -- so both cards claimed to be the current checkout,
    /// and "start an agent here" (`context_menu.rs`) could take the shortcut
    /// meant for the checkout you are standing in while pointed at a different
    /// one. Sharing the answer is what keeps the card's mark and the agent list
    /// from disagreeing about where "here" is.
    pub(crate) fn is_current_checkout(&self, worktree: &GitWorktree, cx: &App) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let roots = workspace.read(cx).root_paths(cx);
        self.repos
            .iter()
            .filter(|repo| {
                repo.worktrees
                    .iter()
                    .any(|listed| listed.path == worktree.path)
            })
            .any(|repo| {
                crate::branch_panel::data::checkout_containing(&repo.worktrees, &roots)
                    .is_some_and(|here| here.path == worktree.path)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use theme::{DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME, GlobalTheme, ThemeRegistry};

    #[gpui::test]
    fn the_current_checkout_is_raised_under_the_strong_border(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            for name in [DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME] {
                let theme = ThemeRegistry::global(cx)
                    .get(name)
                    .expect("the base themes are registered");
                GlobalTheme::update_theme(cx, Arc::new((*theme).clone()));
                let colors = cx.theme().colors().clone();

                let current = CardColors::resolve(true, cx);
                assert_eq!(current.background, colors.element_background, "{name}");
                assert_eq!(current.border, colors.border_focused, "{name}");

                let other = CardColors::resolve(false, cx);
                assert_eq!(other.background, colors.editor_background, "{name}");
                assert_eq!(other.border, colors.border, "{name}");
                assert_ne!(
                    current.border, other.border,
                    "{name}: the border must tell them apart"
                );
            }
        });
    }
}
