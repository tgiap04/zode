//! The agents of one branch, drawn inside its card.
//!
//! Inside, not beneath: the card's border is what says "these belong to this
//! branch", and a list that starts after the border closes says the opposite.
//! That is why a branch row carries its agents rather than the tree emitting
//! them as rows of their own.

use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use agent_sessions::SubagentSummary;
use gpui::{AnyElement, ClickEvent};
use i18n::{t, tr, tr_plural};
use ui::{CommonAnimationExt as _, Disclosure, Tooltip, prelude::*};

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::{AgentActivity, AgentEntry, RowKey};

/// The design's agent row height, for a row with one line of text.
const AGENT_ROW_HEIGHT: f32 = 32.;
const SUBAGENT_ROW_HEIGHT: f32 = 24.;

/// One running subagent, under the session that spawned it.
///
/// No vendor mark: a subagent is the same vendor as the row above it, and its
/// `kind` names a role, not a provider. The spinner says what the row is for.
/// Only running ones are drawn, so there is no finished state to tell apart.
fn render_subagent(subagent: &SubagentSummary, cx: &App) -> impl IntoElement {
    let id = subagent.id.clone();
    let age = Some(compact_age(subagent.spawned_at));
    h_flex()
        .debug_selector({
            let id = id.clone();
            move || format!("subagent-row:{id}")
        })
        .w_full()
        .h(px(SUBAGENT_ROW_HEIGHT))
        .gap_1p5()
        .pl_2()
        .pr(px(6.))
        // The lane: what says "these belong to the row above" without a box.
        .border_l_1()
        .border_color(cx.theme().colors().border_variant)
        .child(
            div()
                .debug_selector({
                    let id = id.clone();
                    move || format!("subagent-spinner:{id}")
                })
                .child(state_slot(spinner(
                    // Keyed by the subagent, not by where it sits in the list: a row
                    // above this one finishing shifts every position, and a
                    // position-keyed animation would restart the rows still going.
                    (
                        gpui::ElementId::from("subagent-spinner"),
                        SharedString::from(id),
                    ),
                ))),
        )
        .child(
            Label::new(SharedString::from(subagent.kind.clone()))
                .size(LabelSize::Small)
                .flex_none(),
        )
        .child(
            div().flex_1().min_w_0().child(
                Label::new(SharedString::from(subagent.description.clone()))
                    .size(LabelSize::XSmall)
                    .truncate()
                    .color(Color::Muted),
            ),
        )
        .children(age.map(age_label))
}

/// What an agent row is keyed by: the session itself, not its place in the list.
///
/// GPUI keys an element's state -- an animation's clock, a press in flight --
/// by the whole path of ids above it, so the row has to carry the identity and
/// not only the mark inside it. A row above finishing or being deleted shifts
/// every position under it, and anything keyed by position would restart for
/// the sessions that are still going.
fn row_id(entry: &AgentEntry) -> gpui::ElementId {
    match entry {
        AgentEntry::Open { view, .. } => ("agent", view.entity_id()).into(),
        AgentEntry::Past { id, .. } => (
            gpui::ElementId::from("agent"),
            SharedString::from(id.clone()),
        )
            .into(),
    }
}

fn spinner_id(entry: &AgentEntry) -> gpui::ElementId {
    (row_id(entry), "spinner").into()
}

/// The fixed box every state mark sits in. The marks differ in size, and a
/// slot that resized with the state would slide the name sideways every time
/// an agent started or stopped answering.
fn state_slot(mark: AnyElement) -> impl IntoElement {
    div()
        .flex_none()
        .size(IconSize::XSmall.rems())
        .flex()
        .items_center()
        .justify_center()
        .child(mark)
}

/// The one "working" mark: a rotating arc, the same for a session and for a
/// subagent, so the list has a single way of saying "still going".
fn spinner(id: impl Into<gpui::ElementId>) -> AnyElement {
    Icon::new(IconName::LoadCircle)
        .size(IconSize::XSmall)
        .color(Color::Accent)
        .with_keyed_rotate_animation(id, 1)
        .into_any_element()
}

/// The state mark of a session row, one per [`AgentActivity`].
fn state_mark(entry: &AgentEntry, activity: AgentActivity, cx: &App) -> AnyElement {
    let icon = |name: IconName, color: Color| {
        Icon::new(name)
            .size(IconSize::XSmall)
            .color(color)
            .into_any_element()
    };
    match activity {
        AgentActivity::Responding => spinner(spinner_id(entry)),
        AgentActivity::AwaitingApproval => icon(IconName::CircleHelp, Color::Warning),
        // The one worth scanning for: done, and nobody has looked yet.
        AgentActivity::Unread => icon(IconName::CircleCheck, Color::Success),
        AgentActivity::Ready => icon(IconName::Check, Color::Muted),
        AgentActivity::Gone => status_dot(Color::Muted, cx),
    }
}

fn state_tooltip(activity: AgentActivity) -> &'static str {
    match activity {
        AgentActivity::Responding => t("Working"),
        AgentActivity::AwaitingApproval => t("Waiting for approval"),
        AgentActivity::Unread => t("Done · unread"),
        AgentActivity::Ready => t("Idle"),
        AgentActivity::Gone => t("Not running"),
    }
}

fn age_label(age: String) -> impl IntoElement {
    div()
        .flex_none()
        .min_w(px(18.))
        .flex()
        .justify_end()
        .child(Label::new(age).size(LabelSize::XSmall).color(Color::Muted))
}

impl BranchPanel {
    /// The agents line and, when open, the agents under it.
    ///
    /// `None` when the branch has none: a control that opens on nothing reads
    /// as broken.
    pub(super) fn render_agents(
        &self,
        ix: usize,
        agents: &Arc<[AgentEntry]>,
        expanded: bool,
        toggle_key: Option<RowKey>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if agents.is_empty() {
            return None;
        }
        let count = agents.len();
        // One handler for the chevron and for the line beside it, which are both
        // targets. Without `stop_propagation` the click reaches the card too and
        // checks the branch out -- opening a list is not asking to switch to it.
        let toggle: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)> =
            Rc::new(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if let Some(key) = toggle_key.clone() {
                    panel.toggle_row(key, cx);
                }
            }));

        Some(
            v_flex()
                .w_full()
                .gap_0p5()
                .child(
                    h_flex()
                        .id(("branch-agents", ix))
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .debug_selector(|| "branch-agents-disclosure".into())
                                .child(
                                    Disclosure::new(("branch-agents-toggle", ix), expanded)
                                        .on_click({
                                            let toggle = toggle.clone();
                                            move |event, window, cx| toggle(event, window, cx)
                                        }),
                                ),
                        )
                        .child(
                            Label::new(agents_summary(
                                count,
                                agents
                                    .iter()
                                    .filter(|entry| entry.activity(cx) != AgentActivity::Gone)
                                    .count(),
                            ))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                        )
                        .on_click(move |event, window, cx| toggle(event, window, cx)),
                )
                .when(expanded, |this| {
                    this.children(agents.iter().map(|entry| self.render_agent(entry, cx)))
                })
                .into_any_element(),
        )
    }

    fn render_agent(&self, entry: &AgentEntry, cx: &mut Context<Self>) -> AnyElement {
        let activity = entry.activity(cx);
        let label = entry.label(cx);
        let details = entry.details().clone();
        let age = entry.updated_at().map(compact_age);
        let tooltip = {
            let mut text = tr!(
                "Open session · {activity}",
                activity = state_tooltip(activity)
            );
            if let Some(age) = &age {
                text.push_str(" · ");
                text.push_str(age);
            }
            SharedString::from(text)
        };
        let agent = entry.agent().clone();
        let row_id = row_id(entry);
        let running_subagents = entry.running_subagents(cx);
        let subagents_collapsed = self.subagents_collapsed(&row_id);
        let subagent_count = running_subagents.len();
        let entry = entry.clone();

        let name_color = if activity == AgentActivity::Gone {
            Color::Muted
        } else {
            Color::Default
        };
        let second_line = (details.preview.is_some() || details.model.is_some()).then(|| {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .children(details.preview.map(|preview| {
                            Label::new(preview)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate()
                        })),
                )
                .children(details.model.map(|model| {
                    div().flex_none().max_w(px(96.)).child(
                        Label::new(model)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .buffer_font(cx)
                            .truncate(),
                    )
                }))
        });

        let disclosure = (subagent_count > 0).then(|| {
            let row_id = row_id.clone();
            h_flex()
                .flex_none()
                .gap_0p5()
                .debug_selector(|| "subagent-toggle".into())
                .child(
                    Disclosure::new((row_id.clone(), "subagents"), !subagents_collapsed).on_click(
                        cx.listener(move |panel, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            panel.toggle_subagents(row_id.clone(), cx);
                        }),
                    ),
                )
                .when(subagents_collapsed, |this| {
                    this.child(
                        div()
                            .debug_selector(move || format!("subagent-count:{subagent_count}"))
                            .child(
                                Label::new(format!("+{subagent_count}"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                })
        });

        let row = h_flex()
            .debug_selector({
                let row_id = row_id.clone();
                move || format!("agent-row:{row_id}")
            })
            .id(row_id)
            .w_full()
            .min_h(px(AGENT_ROW_HEIGHT))
            .py_1()
            .items_start()
            .gap_1p5()
            .px(px(6.))
            .rounded(px(7.))
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .child(
                h_flex()
                    .flex_none()
                    .h(rems_from_px(18.))
                    .gap_1p5()
                    .child(
                        div()
                            .debug_selector(move || format!("agent-state:{activity:?}"))
                            .child(state_slot(state_mark(&entry, activity, cx))),
                    )
                    // The vendor's mark in the vendor's colour, standing still:
                    // the state has its own slot, so the logo only says which
                    // agent this is.
                    .child(
                        Icon::new(agent_ui::agent_icon(&agent))
                            .size(IconSize::XSmall)
                            .color(Color::Custom(agent_ui::agent_color(&agent))),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .w_full()
                            .h(rems_from_px(18.))
                            .gap_1()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(label)
                                        .size(LabelSize::Default)
                                        .truncate()
                                        .color(name_color)
                                        .when(activity == AgentActivity::Unread, |label| {
                                            label.weight(gpui::FontWeight::SEMIBOLD)
                                        }),
                                ),
                            )
                            .children(disclosure)
                            .children(age.map(age_label)),
                    )
                    .children(second_line),
            )
            .when(!self.menu_is_open(), |this| {
                this.tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
            })
            .on_click(cx.listener({
                let entry = entry.clone();
                move |panel, _: &ClickEvent, window, cx| {
                    // The row sits inside a branch or checkout card whose own
                    // click switches to it: without this, going to an agent
                    // also asks to switch branch, and Cancel there cannot
                    // undo an agent that has already opened.
                    cx.stop_propagation();
                    panel.open_agent(&entry, window, cx);
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let menu = panel.agent_context_menu(&entry, window, cx);
                    panel.open_context_menu(menu, event.position, window, cx);
                }),
            );

        let subagents = (!subagents_collapsed && subagent_count > 0).then(|| {
            v_flex()
                .w_full()
                // Under the mark column, so the lane starts where the parent's
                // state does.
                .pl(px(13.))
                .children(
                    running_subagents
                        .iter()
                        .map(|subagent| render_subagent(subagent, cx)),
                )
        });

        v_flex()
            .w_full()
            .child(row)
            .children(subagents)
            .into_any_element()
    }

    /// What `collapsed_subagents` knows a session's row by.
    pub(crate) fn subagents_key(entry: &AgentEntry) -> String {
        row_id(entry).to_string()
    }

    /// Forgets the folded state of sessions no longer listed, so the set
    /// does not grow with every session the panel has ever shown.
    pub(crate) fn prune_collapsed_subagents(&mut self, loose: &[AgentEntry]) {
        if self.collapsed_subagents.is_empty() {
            return;
        }
        let listed: collections::HashSet<String> = self
            .repos
            .iter()
            .flat_map(|repo| repo.agents.values().chain(repo.branch_agents.values()))
            .flat_map(|agents| agents.iter())
            .chain(loose)
            .map(Self::subagents_key)
            .collect();
        self.collapsed_subagents.retain(|key| listed.contains(key));
    }

    fn subagents_collapsed(&self, row_id: &gpui::ElementId) -> bool {
        self.collapsed_subagents.contains(&row_id.to_string())
    }

    fn toggle_subagents(&mut self, row_id: gpui::ElementId, cx: &mut Context<Self>) {
        let key = row_id.to_string();
        if !self.collapsed_subagents.remove(&key) {
            self.collapsed_subagents.insert(key);
        }
        cx.notify();
    }

    /// The right-click menu on an agent.
    ///
    /// Deleting an open row closes its tab with the session. A tab that has no
    /// session yet has nothing to delete.
    pub(crate) fn agent_context_menu(
        &self,
        entry: &AgentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<ui::ContextMenu> {
        let panel = cx.entity();
        let entry = entry.clone();
        // Read here, from `self`: the menu is built while the panel is being
        // updated, so its builder cannot read the panel back. Offered only for
        // a session the store can hand over; a tab that has not started one
        // has no transcript to carry.
        let can_hand_over = self.session_of(&entry, cx).is_some();

        ui::ContextMenu::build(window, cx, move |menu, _window, cx| {
            let open = panel.clone();
            let open_entry = entry.clone();
            let delete = panel.clone();
            let delete_entry = entry.clone();
            let has_tab = entry.is_open();
            let can_delete = session_to_delete(&entry, cx).is_some();
            let skip_prompts = skip_prompts_label(&entry, cx);
            let unprompted = panel.clone();
            let unprompted_entry = entry.clone();
            let handoff = panel.clone();
            let handoff_entry = entry.clone();

            menu.item(
                ui::ContextMenuEntry::new(if has_tab { t("Go to Tab") } else { t("Resume") })
                    .icon(if has_tab {
                        IconName::ArrowUpRight
                    } else {
                        IconName::PlayFilled
                    })
                    .icon_position(ui::IconPosition::Start)
                    .handler(move |window, cx| {
                        open.update(cx, |panel, cx| panel.open_agent(&open_entry, window, cx));
                    }),
            )
            .when_some(skip_prompts, |menu, label| {
                menu.item(
                    ui::ContextMenuEntry::new(label)
                        .icon(IconName::PlayFilled)
                        .icon_position(ui::IconPosition::Start)
                        .handler(move |window, cx| {
                            unprompted.update(cx, |panel, cx| {
                                panel.run_agent_without_prompts(&unprompted_entry, window, cx)
                            });
                        }),
                )
            })
            .when(can_hand_over, |menu| {
                menu.submenu(t("Continue in Another Agent"), move |mut menu, _, _| {
                    for agent in project::offered_agents() {
                        let panel = handoff.clone();
                        let entry = handoff_entry.clone();
                        let id = agent.id;
                        menu = menu.entry(agent.display_name, None, move |window, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.continue_in_another_agent(&entry, id, window, cx)
                            });
                        });
                    }
                    menu
                })
            })
            .separator()
            .item(
                ui::ContextMenuEntry::new(t("Delete Session\u{2026}"))
                    .icon(IconName::Trash)
                    .icon_position(ui::IconPosition::Start)
                    .icon_color(Color::Error)
                    .disabled(!can_delete)
                    .handler(move |window, cx| {
                        delete.update(cx, |panel, cx| {
                            panel.delete_agent_session(&delete_entry, window, cx)
                        });
                    }),
            )
        })
    }

    /// Deletes one session, after asking.
    ///
    /// Through `agent_ui::delete_session`, the same call the history panel
    /// makes: what a delete takes and what it warns about belong to the
    /// operation, not to whichever surface asked for it.
    pub(crate) fn delete_agent_session(
        &mut self,
        entry: &AgentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = session_to_delete(entry, cx) else {
            return;
        };
        let (Some(workspace), Some(store)) = (self.workspace.upgrade(), self.session_store.clone())
        else {
            return;
        };
        // For a local or remote project the rows come from the store for its
        // host, so the id is one that host holds, and `delete_session` has the
        // host delete it. A collaboration guest's rows are this machine's
        // sessions that merely share a path, and `delete_session` refuses them.
        let index = store.read(cx).index().clone();
        let Some(session) = index.find(&id) else {
            return;
        };

        // The store is shared, so removing the entry there is what refreshes
        // this panel -- no callback needed.
        agent_ui::delete_session(&workspace, session, window, cx);
    }

    /// The stored session behind a row: a past one's, or the one an open tab
    /// has started.
    fn session_of(&self, entry: &AgentEntry, cx: &App) -> Option<agent_sessions::SessionSummary> {
        let id = session_to_delete(entry, cx)?;
        let store = self.session_store.as_ref()?;
        store.read(cx).index().find(&id).cloned()
    }

    /// Opens `agent` where the row's session ran and puts a prompt at it that
    /// points it at that session's transcript, through
    /// `agent_ui::continue_in_agent`, the same call the history panel makes.
    pub(crate) fn continue_in_another_agent(
        &mut self,
        entry: &AgentEntry,
        agent: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(session), Some(workspace)) =
            (self.session_of(entry, cx), self.workspace.upgrade())
        else {
            return;
        };
        // Deferred for the reason `open_agent` defers: the panel is leased
        // here, and opening a tab reaches the workspace.
        window.defer(cx, move |window, cx| {
            agent_ui::continue_in_agent(&workspace, &session, agent, window, cx);
        });
    }

    /// Restarts an open tab, or resumes a past session, without permission
    /// prompts -- for that one tab, as the tab menu and history panel do.
    pub(crate) fn run_agent_without_prompts(
        &mut self,
        entry: &AgentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry {
            AgentEntry::Open { view, .. } => {
                let view = view.clone();
                // Deferred for the reason `open_agent` defers: the panel is
                // leased here, and starting the agent reaches the workspace.
                window.defer(cx, move |window, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, cx| view.restart_without_prompts(window, cx));
                    }
                });
            }
            AgentEntry::Past { id, .. } => {
                let (Some(workspace), Some(store)) =
                    (self.workspace.upgrade(), self.session_store.clone())
                else {
                    return;
                };
                let index = store.read(cx).index().clone();
                let Some(session) = index.find(id) else {
                    return;
                };
                agent_ui::resume_session_with_prompts(
                    &workspace,
                    session,
                    agent_sessions::Fork::Continue,
                    zode_actions::agent::PermissionPrompts::SkipOnce,
                    window,
                    cx,
                );
            }
        }
    }

    /// Jumps to a running agent's tab, or brings a finished session back.
    ///
    /// Resuming goes through `agent_ui::resume_session`, the same call the
    /// history panel makes: the rules about what may be resumed -- the agent
    /// must support it, the working directory must still exist -- belong to the
    /// operation, not to whichever surface asked for it.
    pub(crate) fn open_agent(
        &mut self,
        entry: &AgentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry {
            AgentEntry::Open { view, .. } => {
                let view = view.clone();
                // Deferred: this runs with the panel leased, and bringing a
                // workspace forward reads the panel back through its dock.
                window.defer(cx, move |window, cx| {
                    // The tab may have closed since the row was drawn.
                    if let Some(view) = view.upgrade() {
                        agent_ui::go_to_tab(&view, window, cx);
                    }
                });
            }
            AgentEntry::Past { id, .. } => {
                let Some(workspace) = self.workspace.upgrade() else {
                    return;
                };
                let Some(store) = self.session_store.clone() else {
                    return;
                };
                let index = store.read(cx).index().clone();
                let Some(session) = index.find(id) else {
                    return;
                };
                agent_ui::resume_session(
                    &workspace,
                    session,
                    agent_sessions::Fork::Continue,
                    window,
                    cx,
                );
            }
        }
    }
}

/// The header over a card's agents: how many, and how many of them are running.
fn agents_summary(total: usize, running: usize) -> String {
    if running == 0 {
        tr_plural!(total, "{count} agent", "{count} agents")
    } else if running < total {
        tr_plural!(
            total,
            "{count} agent · {running} running",
            "{count} agents · {running} running",
            running
        )
    } else {
        tr_plural!(
            total,
            "{count} agent · running",
            "{count} agents · all running"
        )
    }
}

/// A quiet 6px dot, for a session with no CLI behind it.
fn status_dot(color: Color, cx: &App) -> AnyElement {
    div()
        .size(px(6.))
        .rounded_full()
        .bg(color.color(cx))
        .into_any_element()
}

/// How long ago, in the space a 360px panel can spare.
///
/// `time_format::TimestampFormat::Relative` says "3 hours ago", which is right
/// in a list with room for it and wrong at the end of a row that already
/// carries a session title. Deliberately coarse: nobody reads this to the
/// minute, and the exact time is in the tooltip of the row it belongs to.
pub(crate) fn compact_age(at: SystemTime) -> String {
    let Ok(elapsed) = SystemTime::now().duration_since(at) else {
        // A timestamp in the future is a clock that moved, not a session from
        // tomorrow. "now" is the least wrong thing to say about it.
        return "now".to_string();
    };
    let seconds = elapsed.as_secs();

    match seconds {
        ..60 => "now".to_string(),
        ..3_600 => format!("{}m", seconds / 60),
        ..86_400 => format!("{}h", seconds / 3_600),
        ..604_800 => format!("{}d", seconds / 86_400),
        _ => format!("{}w", seconds / 604_800),
    }
}

/// The session a row's delete takes: a past one's, or the one an open tab
/// has, which the delete closes along with it.
fn session_to_delete(entry: &AgentEntry, cx: &App) -> Option<std::sync::Arc<str>> {
    match entry {
        AgentEntry::Past { id, .. } => Some(id.clone()),
        AgentEntry::Open { view, .. } => view
            .upgrade()?
            .read(cx)
            .session_id()
            .map(std::sync::Arc::from),
    }
}

/// What an agent row's menu offers for running without permission prompts.
///
/// The same two moves the agent tab and the history panel offer, and decided
/// by the same rules: an open tab restarts on its session if `AgentView` says it
/// can, a past session resumes if its agent has a bypass flag at all.
fn skip_prompts_label(entry: &AgentEntry, cx: &App) -> Option<&'static str> {
    match entry {
        AgentEntry::Open { view, .. } => view
            .upgrade()
            .filter(|view| view.read(cx).offers_restart_without_prompts())
            .map(|_| t("Restart Without Permission Prompts")),
        AgentEntry::Past { agent, .. } => agent_ui::agent_can_skip_prompts(agent)
            .then_some(t("Resume Without Permission Prompts")),
    }
}

#[cfg(test)]
mod tests {
    use super::{agents_summary, compact_age, skip_prompts_label};
    use crate::branch_panel::tree::AgentEntry;

    fn past(agent: &'static str) -> AgentEntry {
        AgentEntry::Past {
            label: "Fix the parser".into(),
            agent: agent.into(),
            id: "0b1c".into(),
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            details: Default::default(),
        }
    }

    /// A past session of an agent with a bypass flag can be resumed without
    /// prompts; one of an agent without a flag is not offered it, since its
    /// only outcome would be a refusal.
    #[gpui::test]
    fn a_past_session_offers_resuming_without_prompts_only_with_a_flag(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            assert_eq!(
                skip_prompts_label(&past(project::CLAUDE_CODE_AGENT_ID), cx),
                Some("Resume Without Permission Prompts")
            );
            assert_eq!(
                skip_prompts_label(&past("some-agent-nobody-mapped"), cx),
                None
            );
        });
    }

    /// A row whose tab has closed since it was drawn offers nothing to restart.
    #[gpui::test]
    fn an_open_row_whose_tab_is_gone_offers_no_restart(cx: &mut gpui::TestAppContext) {
        let entry = AgentEntry::Open {
            label: "Claude Code".into(),
            agent: project::CLAUDE_CODE_AGENT_ID.into(),
            view: gpui::WeakEntity::new_invalid(),
            details: Default::default(),
        };
        cx.update(|cx| assert_eq!(skip_prompts_label(&entry, cx), None));
    }

    #[test]
    fn the_agents_header_says_how_many_are_running() {
        assert_eq!(agents_summary(1, 0), "1 agent");
        assert_eq!(agents_summary(3, 0), "3 agents");
        assert_eq!(agents_summary(1, 1), "1 agent · running");
        assert_eq!(agents_summary(3, 3), "3 agents · all running");
        assert_eq!(agents_summary(3, 2), "3 agents · 2 running");
    }

    use std::time::{Duration, SystemTime};

    fn ago(secs: u64) -> String {
        compact_age(SystemTime::now() - Duration::from_secs(secs))
    }

    #[test]
    fn under_a_minute_reads_as_now() {
        assert_eq!(ago(0), "now");
        assert_eq!(ago(59), "now");
    }

    #[test]
    fn the_unit_changes_at_each_boundary() {
        assert_eq!(ago(60), "1m");
        assert_eq!(ago(3_599), "59m");
        assert_eq!(ago(3_600), "1h");
        assert_eq!(ago(86_399), "23h");
        assert_eq!(ago(86_400), "1d");
        assert_eq!(ago(604_799), "6d");
        assert_eq!(ago(604_800), "1w");
    }

    /// A clock that jumped backwards must not produce a panic or a wrapped
    /// number -- `duration_since` fails rather than returning a negative.
    #[test]
    fn a_timestamp_in_the_future_reads_as_now() {
        assert_eq!(
            compact_age(SystemTime::now() + Duration::from_secs(3_600)),
            "now"
        );
    }
}
