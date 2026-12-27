//! Every agent tab in the app, in every window, sorted by what it needs from
//! you: an answer, a look at what it finished, nothing yet, or nothing at all.

use agent_ui::AgentView;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    Subscription, Window,
};
use i18n::t;
use ui::{CommonAnimationExt as _, ListItem, ListItemSpacing, prelude::*};
use workspace::{ModalView, Workspace};

use crate::branch_panel::{AgentActivity, tab_activity};

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &zode_actions::agent::OpenDashboard, window, cx| {
            workspace.toggle_modal(window, cx, AgentDashboard::new);
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Bucket {
    NeedsYou,
    Done,
    Working,
    Idle,
}

impl Bucket {
    const ALL: [Bucket; 4] = [
        Bucket::NeedsYou,
        Bucket::Done,
        Bucket::Working,
        Bucket::Idle,
    ];

    fn of(activity: AgentActivity) -> Self {
        match activity {
            AgentActivity::AwaitingApproval => Bucket::NeedsYou,
            AgentActivity::Unread => Bucket::Done,
            AgentActivity::Responding => Bucket::Working,
            AgentActivity::Ready | AgentActivity::Gone => Bucket::Idle,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Bucket::NeedsYou => t("Needs You"),
            Bucket::Done => t("Done"),
            Bucket::Working => t("Working"),
            Bucket::Idle => t("Idle"),
        }
    }
}

pub struct AgentDashboard {
    focus_handle: FocusHandle,
    tabs: Vec<Entity<AgentView>>,
    _tabs_changed: Subscription,
    _tab_observers: Vec<Subscription>,
}

impl AgentDashboard {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut dashboard = Self {
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            _tabs_changed: agent_ui::observe_tabs(cx, |this, cx| this.reload(cx)),
            _tab_observers: Vec::new(),
        };
        dashboard.reload(cx);
        dashboard
    }

    /// Takes the tabs again and redraws whenever one of them changes, so a mark
    /// moves between sections while the dashboard is open.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.tabs = agent_ui::all_agent_tabs(cx);
        self._tab_observers = self
            .tabs
            .iter()
            .map(|tab| cx.observe(tab, |_, _, cx| cx.notify()))
            .collect();
        cx.notify();
    }

    fn go_to(&mut self, tab: Entity<AgentView>, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        agent_ui::go_to_tab(&tab, window, cx);
    }

    fn render_row(
        &self,
        ix: usize,
        tab: &Entity<AgentView>,
        activity: AgentActivity,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = tab.read(cx);
        let label = view.tab_label();
        let place: Option<SharedString> = view.workspace().upgrade().and_then(|workspace| {
            workspace
                .read(cx)
                .root_paths(cx)
                .first()
                .and_then(|root| root.file_name())
                .map(|name| name.to_string_lossy().into_owned().into())
        });
        let agent_id = view.agent_id().to_string();
        let tab = tab.clone();
        ListItem::new(("agent-dashboard-row", ix))
            .spacing(ListItemSpacing::Sparse)
            .start_slot(mark(ix, activity))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(agent_ui::agent_icon(&agent_id))
                            .size(IconSize::Small)
                            .color(Color::Custom(agent_ui::agent_color(&agent_id))),
                    )
                    .child(Label::new(label).truncate())
                    .when_some(place, |row, place| {
                        row.child(Label::new(place).size(LabelSize::Small).color(Color::Muted))
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.go_to(tab.clone(), window, cx)))
    }
}

fn mark(ix: usize, activity: AgentActivity) -> AnyElement {
    let icon = |name: IconName, color: Color| {
        Icon::new(name)
            .size(IconSize::XSmall)
            .color(color)
            .into_any_element()
    };
    match activity {
        AgentActivity::Responding => Icon::new(IconName::LoadCircle)
            .size(IconSize::XSmall)
            .color(Color::Accent)
            .with_keyed_rotate_animation(("agent-dashboard-spinner", ix), 1)
            .into_any_element(),
        AgentActivity::AwaitingApproval => icon(IconName::CircleHelp, Color::Warning),
        AgentActivity::Unread => icon(IconName::CircleCheck, Color::Success),
        AgentActivity::Ready => icon(IconName::Check, Color::Muted),
        AgentActivity::Gone => icon(IconName::Circle, Color::Disabled),
    }
}

/// `tabs` grouped by bucket, buckets in [`Bucket::ALL`] order and tabs in the
/// order given; empty buckets left out.
fn group<T>(tabs: Vec<(T, AgentActivity)>) -> Vec<(Bucket, Vec<(T, AgentActivity)>)> {
    let mut groups: Vec<(Bucket, Vec<(T, AgentActivity)>)> = Bucket::ALL
        .iter()
        .map(|bucket| (*bucket, Vec::new()))
        .collect();
    for (tab, activity) in tabs {
        let bucket = Bucket::of(activity);
        if let Some((_, members)) = groups.iter_mut().find(|(each, _)| *each == bucket) {
            members.push((tab, activity));
        }
    }
    groups.retain(|(_, members)| !members.is_empty());
    groups
}

impl Focusable for AgentDashboard {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for AgentDashboard {}
impl ModalView for AgentDashboard {}

impl Render for AgentDashboard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<(Entity<AgentView>, AgentActivity)> = self
            .tabs
            .iter()
            .map(|tab| (tab.clone(), tab_activity(tab.read(cx), cx)))
            .collect();
        let groups = group(tabs);
        let mut ix = 0;
        let mut sections = Vec::with_capacity(groups.len());
        for (bucket, members) in groups {
            let mut section = v_flex().child(
                h_flex()
                    .px_2()
                    .pt_2()
                    .gap_1()
                    .child(
                        Label::new(bucket.title())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(members.len().to_string())
                            .size(LabelSize::Small)
                            .color(Color::Disabled),
                    ),
            );
            for (tab, activity) in members {
                section = section.child(self.render_row(ix, &tab, activity, cx));
                ix += 1;
            }
            sections.push(section);
        }
        v_flex()
            .key_context("AgentDashboard")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .w(rems(30.))
            .max_h(rems(36.))
            .elevation_3(cx)
            .p_1()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .child(Label::new(t("Agents")).size(LabelSize::Default)),
            )
            .when(sections.is_empty(), |this| {
                this.child(
                    div().px_2().pb_2().child(
                        Label::new(t("No agent is open in any window"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
            .child(
                v_flex()
                    .id("agent-dashboard-sections")
                    .overflow_y_scroll()
                    .children(sections),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_are_grouped_by_what_they_need_and_keep_their_order() {
        let groups = group(vec![
            ("idle", AgentActivity::Ready),
            ("asking", AgentActivity::AwaitingApproval),
            ("ended", AgentActivity::Gone),
            ("busy", AgentActivity::Responding),
            ("finished", AgentActivity::Unread),
            ("asking too", AgentActivity::AwaitingApproval),
        ]);
        let names: Vec<(Bucket, Vec<&str>)> = groups
            .into_iter()
            .map(|(bucket, members)| (bucket, members.into_iter().map(|(name, _)| name).collect()))
            .collect();
        assert_eq!(
            names,
            [
                (Bucket::NeedsYou, vec!["asking", "asking too"]),
                (Bucket::Done, vec!["finished"]),
                (Bucket::Working, vec!["busy"]),
                (Bucket::Idle, vec!["idle", "ended"]),
            ]
        );
    }

    #[test]
    fn empty_buckets_are_left_out() {
        let groups = group(vec![("busy", AgentActivity::Responding)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, Bucket::Working);
        assert!(group::<&str>(Vec::new()).is_empty());
    }
}
