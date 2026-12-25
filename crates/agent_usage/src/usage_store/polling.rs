//! When the store reads: what triggers a read and the one timer. What is due
//! is [`crate::usage_schedule`]'s to say.

use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{App, Context};
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, UsageHost};
use crate::{
    usage_keychain::KeychainPrompts,
    usage_schedule::{Trigger, next_wake, plan, regular_due},
    usage_secrets,
};

/// How often the countdowns are drawn again while a window is watched, which
/// reads nothing.
pub(super) const REDRAW_INTERVAL: Duration = Duration::from_secs(60);

impl AgentUsageStore {
    /// The wall clock, which a test can tie to its executor's.
    #[cfg_attr(not(test), allow(unused_variables))]
    pub(super) fn now(&self, cx: &App) -> DateTime<Utc> {
        #[cfg(test)]
        if let Some((at, since)) = self.clock {
            let passed = cx
                .background_executor()
                .now()
                .saturating_duration_since(since);
            return at + chrono::TimeDelta::from_std(passed).unwrap_or_default();
        }
        Utc::now()
    }

    pub(super) fn may_poll(&self) -> bool {
        Self::may_read_usage()
            && !matches!(
                self.host,
                UsageHost::Unreachable | UsageHost::Remote { released: true, .. }
            )
    }

    /// A window gained focus.
    ///
    /// Every indicator in that window reports the same activation, so this is
    /// called once per indicator for one event. The read the first call starts
    /// is what the others find under way.
    pub(crate) fn window_activated(&mut self, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        self.follow_claude_switch(cx);
        // A store that has read nothing leaves its first read to the timer.
        if self.last_polled_at.is_some() {
            let unwatched = self._poll.is_none();
            self.run(Trigger::Activation, cx);
            // Time away is not owed to the regular poll.
            let now = self.now(cx);
            if unwatched
                && self
                    .last_polled_at
                    .is_some_and(|last| regular_due(last, now))
            {
                self.last_polled_at = Some(now);
            }
        }
        self.look_for_new_sign_ins(cx);
        self.arm(cx);
    }

    /// A window lost focus.
    ///
    /// Asks gpui which window is active rather than keeping a set of them here.
    /// A set would go stale: closing a window fires no deactivation — the
    /// observers run from the platform's active-status change alone — so a
    /// window closed while active would leave its id behind for ever and the
    /// application would keep polling on behalf of a window nobody has.
    ///
    /// Moving between two windows keeps polling, because the other one is active
    /// by the time this runs.
    pub(crate) fn window_deactivated(&mut self, cx: &mut Context<Self>) {
        if !Self::should_keep_polling(cx) {
            self._poll = None;
        }
    }

    /// Whether anyone is still looking.
    ///
    /// The single question the deactivation path and the timer both ask, so the
    /// two cannot drift apart on what "still wanted" means.
    pub(crate) fn should_keep_polling(cx: &App) -> bool {
        cx.active_window().is_some()
    }

    /// A person pressed refresh.
    pub(crate) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        cx.default_global::<KeychainPrompts>().clear();
        usage_secrets::ask_again(None, cx);
        self.reader_memory.vibe.ask_again();
        // A read already under way answers this press too, so it is shown
        // rather than asked for a second time.
        if self.fetching {
            self.show_progress = true;
            self.by_hand = true;
            cx.notify();
        }
        self.run_owing(Trigger::Manual, true, false, cx);
        self.arm(cx);
    }

    /// Reads what `trigger` makes due, if anything.
    pub(super) fn run(&mut self, trigger: Trigger, cx: &mut Context<Self>) {
        self.run_owing(trigger, false, trigger == Trigger::Scheduled, cx);
    }

    /// As [`Self::run`], where `pressed` says that a person pressed refresh,
    /// and `owed` that what a read under way does not cover is to follow it.
    pub(super) fn run_owing(
        &mut self,
        trigger: Trigger,
        pressed: bool,
        owed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.may_poll() {
            return;
        }
        self.follow_claude_switch(cx);
        let now = self.now(cx);
        self.take_up_the_clock(now);
        let states = self.states(StatusBarSettings::get_global(cx));
        let due = plan(&states, trigger, now);
        self.read_for(due, trigger == Trigger::Manual, pressed, owed, cx);
    }

    /// Sets the one timer, which runs only while a window is watched.
    ///
    /// Assigning over `_poll` drops the timer before, so this can be called
    /// freely without stacking them.
    pub(super) fn arm(&mut self, cx: &mut Context<Self>) {
        if !self.may_poll() || !Self::should_keep_polling(cx) {
            self._poll = None;
            return;
        }
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((now, at)) = this.update(cx, |this, cx| {
                    let now = this.now(cx);
                    this.take_up_the_clock(now);
                    let states = this.states(StatusBarSettings::get_global(cx));
                    (now, next_wake(&states, this.last_polled_at, now))
                }) else {
                    return;
                };
                let wait = (at - now).to_std().unwrap_or_default();
                cx.background_executor()
                    .timer(wait.min(REDRAW_INTERVAL))
                    .await;
                // The backstop for a window closed while active, which fires no
                // deactivation for anyone to notice.
                if !cx.update(|cx| Self::should_keep_polling(cx)) {
                    return;
                }
                let carry_on = this
                    .update(cx, |this, cx| {
                        // The countdowns are worked out as the bar is drawn.
                        cx.notify();
                        let now = this.now(cx);
                        if !this.claude_switch {
                            this.show_live_only(now);
                        }
                        if now >= at {
                            this.wake(cx);
                        }
                    })
                    .is_ok();
                if !carry_on {
                    return;
                }
            }
        }));
    }

    /// The timer has come to the time it was set for.
    fn wake(&mut self, cx: &mut Context<Self>) {
        let now = self.now(cx);
        let first = self.last_polled_at.is_none();
        let trigger = match self.last_polled_at {
            None => Trigger::Activation,
            Some(last) if regular_due(last, now) => Trigger::Scheduled,
            Some(_) => Trigger::Retry,
        };
        if trigger != Trigger::Retry {
            self.last_polled_at = Some(now);
        }
        // The next regular poll is counted from the first wake, so what a read
        // under way leaves out of it is owed now.
        self.run_owing(trigger, false, first || trigger == Trigger::Scheduled, cx);
    }
}
