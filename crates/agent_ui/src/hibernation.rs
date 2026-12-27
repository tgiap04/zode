//! When an idle agent may be put to sleep: its CLI ended, to be started again
//! on the same session when its tab is next looked at.

use std::time::{Duration, Instant, SystemTime};

/// What an agent's tab knows about itself, taken at one moment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts {
    /// The session has an id the CLI resumes, and a turn of it is on disk.
    pub(crate) resumable: bool,
    pub(crate) turn_over: bool,
    pub(crate) answering: bool,
    pub(crate) awaiting_approval: bool,
    pub(crate) subagent_running: bool,
    /// Another agent waits on this one, or it on another.
    pub(crate) engaged: bool,
    /// Something was typed since the last turn began: it may be sitting unsent
    /// at the prompt, where nothing but the CLI has it.
    pub(crate) draft: bool,
    /// The tab is on screen, or was opened to have a result looked at.
    pub(crate) visible: bool,
}

impl Facts {
    pub(crate) fn may_sleep(&self) -> bool {
        self.resumable
            && self.turn_over
            && !self.answering
            && !self.awaiting_approval
            && !self.subagent_running
            && !self.engaged
            && !self.draft
            && !self.visible
    }
}

/// How long the tab has been one that may sleep.
#[derive(Debug, Default)]
pub(crate) struct IdleWatch {
    since: Option<Instant>,
    turn_running: bool,
    /// The first and the latest turn of this launch by the wall clock, which
    /// is what a store and the process table are written in.
    pub(crate) first_turn_on_clock: Option<SystemTime>,
    pub(crate) turn_on_clock: Option<SystemTime>,
    /// Whether the hooks say a turn is going on, for an agent whose turns come
    /// from them: nothing else about such a tab knows.
    pub(crate) hooked_turn_running: bool,
    /// The look at the store and the processes an agent with hooks takes
    /// before it sleeps.
    pub(crate) check: Option<gpui::Task<()>>,
    /// What a test says the processes under the CLI show, in place of the
    /// machine's own.
    #[cfg(test)]
    pub(crate) processes_for_tests: Option<bool>,
    /// When the turn last seen running was first seen to.
    pub(crate) turn_began: Option<Instant>,
    /// Whether something was typed and unsent when the permission dialog now or
    /// last on screen came up. What is typed while one is up answers it.
    pub(crate) draft_before_approval: bool,
    /// What was at the prompt then.
    pub(crate) unsent_before_approval: Option<terminal::UnsentInput>,
    /// Whether a turn of this launch or of the session it resumed is on disk.
    pub(crate) had_turn: bool,
    /// The agent was running before this tab was there, and no turn of it has
    /// ended since: what is at its prompt or still going on is not known.
    pub(crate) found_running: bool,
}

impl IdleWatch {
    pub(crate) fn saw_turn(&mut self, running: bool, now: Instant) {
        if running && !self.turn_running {
            self.turn_began = Some(now);
            self.had_turn = true;
            let on_clock = SystemTime::now();
            self.turn_on_clock = Some(on_clock);
            self.first_turn_on_clock.get_or_insert(on_clock);
        }
        self.turn_running = running;
    }

    pub(crate) fn start_over(&mut self) {
        self.since = None;
    }

    /// Whether it is time. Any reason to stay awake starts the wait over.
    pub(crate) fn is_due(&mut self, facts: Facts, after: Duration, now: Instant) -> bool {
        if !facts.may_sleep() {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        now.saturating_duration_since(since) >= after
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER: Duration = Duration::from_secs(60);
    const IDLE: Facts = Facts {
        resumable: true,
        turn_over: true,
        answering: false,
        awaiting_approval: false,
        subagent_running: false,
        engaged: false,
        draft: false,
        visible: false,
    };

    #[test]
    fn an_idle_agent_sleeps_once_the_wait_is_over() {
        let start = Instant::now();
        let mut watch = IdleWatch::default();
        assert!(!watch.is_due(IDLE, AFTER, start));
        assert!(!watch.is_due(IDLE, AFTER, start + AFTER - Duration::from_millis(1)));
        assert!(watch.is_due(IDLE, AFTER, start + AFTER));
    }

    #[test]
    fn a_turn_is_dated_from_when_it_was_first_seen() {
        let start = Instant::now();
        let mut watch = IdleWatch::default();
        watch.saw_turn(false, start);
        assert_eq!(watch.turn_began, None);
        watch.saw_turn(true, start);
        watch.saw_turn(true, start + AFTER);
        watch.saw_turn(false, start + AFTER);
        assert_eq!(watch.turn_began, Some(start), "it outlasts the turn");
        assert!(watch.had_turn);
        watch.saw_turn(true, start + AFTER * 2);
        assert_eq!(watch.turn_began, Some(start + AFTER * 2));
    }

    #[test]
    fn each_reason_to_stay_awake_starts_the_wait_over() {
        let reasons = [
            Facts {
                resumable: false,
                ..IDLE
            },
            Facts {
                turn_over: false,
                ..IDLE
            },
            Facts {
                answering: true,
                ..IDLE
            },
            Facts {
                awaiting_approval: true,
                ..IDLE
            },
            Facts {
                subagent_running: true,
                ..IDLE
            },
            Facts {
                engaged: true,
                ..IDLE
            },
            Facts {
                draft: true,
                ..IDLE
            },
            Facts {
                visible: true,
                ..IDLE
            },
        ];
        for reason in reasons {
            let start = Instant::now();
            let mut watch = IdleWatch::default();
            watch.is_due(IDLE, AFTER, start);
            assert!(!watch.is_due(reason, AFTER, start + AFTER), "{reason:?}");
            assert!(!watch.is_due(IDLE, AFTER, start + AFTER), "{reason:?}");
            assert!(watch.is_due(IDLE, AFTER, start + AFTER * 2), "{reason:?}");
        }
    }
}
