//! What agents did since Zode started, in every window, newest first. Kept in
//! memory only: it names tabs, which do not outlive the run either.

use crate::agent_view::{AgentView, AgentViewEvent};
use crate::turn_tracker::TurnEvent;
use gpui::{App, Context, EntityId, Global, SharedString, WeakEntity};
use i18n::t;
use project::AgentId;
use std::{collections::VecDeque, time::SystemTime};

/// Entries kept at most; the oldest go first.
pub(crate) const FEED_CAP: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Happening {
    Started,
    Finished,
    Asked,
    Failed,
    Ended,
}

impl Happening {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Started => t("Started"),
            Self::Finished => t("Finished"),
            Self::Asked => t("Asked for permission"),
            Self::Failed => t("Failed"),
            Self::Ended => t("Ended"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct FeedEntry {
    pub(crate) happening: Happening,
    pub(crate) tab_id: EntityId,
    /// Which start of the tab's CLI this is about, so that one run's end is
    /// said once and the next run's is not taken for it.
    pub(crate) launch: u64,
    pub(crate) tab: WeakEntity<AgentView>,
    pub(crate) agent: AgentId,
    pub(crate) title: SharedString,
    pub(crate) at: SystemTime,
}

#[derive(Default)]
pub(crate) struct ActivityFeed {
    entries: VecDeque<FeedEntry>,
}

impl Global for ActivityFeed {}

impl ActivityFeed {
    pub(crate) fn entries(&self) -> impl ExactSizeIterator<Item = &FeedEntry> {
        self.entries.iter()
    }

    fn add(&mut self, entry: FeedEntry) {
        // The tick and the watch for the process's exit both see a CLI go, in
        // either order.
        let before = self
            .entries
            .iter_mut()
            .find(|before| before.tab_id == entry.tab_id);
        if let Some(before) = before
            && before.launch == entry.launch
        {
            match (before.happening, entry.happening) {
                (Happening::Failed | Happening::Ended, Happening::Ended)
                | (Happening::Failed, Happening::Failed) => return,
                (Happening::Ended, Happening::Failed) => {
                    before.happening = Happening::Failed;
                    return;
                }
                _ => {}
            }
        }
        self.entries.push_front(entry);
        self.entries.truncate(FEED_CAP);
    }
}

pub(crate) fn clear(cx: &mut App) {
    cx.default_global::<ActivityFeed>().entries.clear();
}

pub(crate) fn record(view: &AgentView, happening: Happening, cx: &mut Context<AgentView>) {
    let entry = FeedEntry {
        happening,
        tab_id: cx.entity_id(),
        launch: view.launch_and_turns().launch,
        tab: cx.weak_entity(),
        agent: view.agent_id().clone(),
        title: view.tab_label(),
        at: SystemTime::now(),
    };
    cx.default_global::<ActivityFeed>().add(entry);
}

/// Records what a tab does for as long as it lives.
pub(crate) fn watch(cx: &mut Context<AgentView>) {
    let mut interrupted = 0;
    cx.subscribe_self(move |view, event: &AgentViewEvent, cx| {
        let happening = match event {
            AgentViewEvent::Turn(TurnEvent::Started) => Happening::Started,
            AgentViewEvent::Turn(TurnEvent::ApprovalNeeded) => Happening::Asked,
            AgentViewEvent::Turn(TurnEvent::Ended) => {
                // A turn the person broke off is their doing, not news.
                let broken_off = view.launch_and_turns().interrupted;
                if std::mem::replace(&mut interrupted, broken_off) != broken_off {
                    return;
                }
                Happening::Finished
            }
            _ => return,
        };
        record(view, happening, cx);
    })
    .detach();

    let mut failed = false;
    cx.observe_self(move |view, cx| {
        let failed_now = view.has_failed();
        if failed_now && !failed {
            record(view, Happening::Failed, cx);
        }
        failed = failed_now;
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tab: u64, launch: u64, happening: Happening) -> FeedEntry {
        FeedEntry {
            happening,
            tab_id: EntityId::from(tab),
            launch,
            tab: WeakEntity::new_invalid(),
            agent: AgentId::new("claude-acp"),
            title: "tab".into(),
            at: SystemTime::UNIX_EPOCH,
        }
    }

    fn told(feed: &ActivityFeed) -> Vec<(EntityId, Happening)> {
        feed.entries()
            .map(|entry| (entry.tab_id, entry.happening))
            .collect()
    }

    #[test]
    fn the_newest_is_first_and_the_oldest_go_past_the_cap() {
        let mut feed = ActivityFeed::default();
        for tab in 1..=FEED_CAP as u64 + 3 {
            feed.add(entry(tab, 0, Happening::Started));
        }
        assert_eq!(feed.entries().len(), FEED_CAP);
        assert_eq!(
            feed.entries().next().map(|entry| entry.tab_id),
            Some(EntityId::from(FEED_CAP as u64 + 3))
        );
        assert_eq!(
            feed.entries().last().map(|entry| entry.tab_id),
            Some(EntityId::from(4))
        );
    }

    #[test]
    fn a_run_ends_once_and_a_failure_is_what_is_said_of_it() {
        let (one, two) = (EntityId::from(1), EntityId::from(2));
        let mut feed = ActivityFeed::default();
        feed.add(entry(1, 0, Happening::Ended));
        feed.add(entry(2, 0, Happening::Started));
        feed.add(entry(1, 0, Happening::Failed));
        feed.add(entry(1, 0, Happening::Ended));
        feed.add(entry(1, 0, Happening::Failed));
        assert_eq!(
            told(&feed),
            vec![(two, Happening::Started), (one, Happening::Failed)]
        );

        // The tab started again, and that run fails too.
        feed.add(entry(1, 1, Happening::Failed));
        assert_eq!(told(&feed).first(), Some(&(one, Happening::Failed)));
        assert_eq!(feed.entries().len(), 3);
    }
}
