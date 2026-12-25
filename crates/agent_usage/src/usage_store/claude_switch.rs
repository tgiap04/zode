//! What is particular to Claude: the user's switch for asking the server, and
//! how its answer sits beside the numbers a running session brings.

use chrono::{DateTime, Utc};
use gpui::Context;
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, Heard, provider_index};
use crate::{
    Failure, FailureKind, Outcome, WindowKind, claude,
    claude_holds::{self, POLLING_OFF},
    live_claude::{self, Live, Settlement},
    usage_parts::Part,
    usage_result_policy,
    usage_schedule::{Agent, Pace, Plan},
};

/// One read's answer, ready to be folded in.
pub(super) struct Settled {
    /// `None` when the answer is to change nothing.
    pub(super) part: Option<Part>,
    /// The windows of `part` that are a running session's, and their age.
    pub(super) kept: Vec<(WindowKind, DateTime<Utc>)>,
}

/// What to log when Claude's reads start or stop failing: a line a change, so
/// that a refusal that lasts all day is not one a read.
pub(super) fn trouble_change(
    previous: Option<&claude::Unavailable>,
    next: Option<&claude::Unavailable>,
) -> Option<(log::Level, String)> {
    use claude::Unavailable;

    let Some(next) = next else {
        return previous.map(|_| (log::Level::Info, "claude usage: reading again".into()));
    };
    let same = previous.is_some_and(|previous| match (previous, next) {
        (Unavailable::Request(before), Unavailable::Request(after)) => {
            (before.kind, &before.message) == (after.kind, &after.message)
        }
        (before, after) => std::mem::discriminant(before) == std::mem::discriminant(after),
    });
    if same {
        return None;
    }
    let line = match next {
        Unavailable::RateLimited { retry_after } => format!(
            "claude usage: rate limited; the next read waits {}s",
            retry_after.unwrap_or_default().as_secs()
        ),
        Unavailable::Unauthorized(_) | Unavailable::SignInEnded(_) => {
            "claude usage: the endpoint refused the sign-in (401/403); no request is made \
             with that token again"
                .into()
        }
        Unavailable::CredentialsUnanswered => {
            "claude usage: the sign-in was not given; a keychain prompt is not raised again \
             until refresh or a new sign-in"
                .into()
        }
        other => format!("claude usage: no read ({other:?})"),
    };
    Some((log::Level::Warn, line))
}

impl AgentUsageStore {
    pub(super) fn note_claude_answer(
        &mut self,
        answer: &Result<crate::Reading, claude::Unavailable>,
    ) {
        let trouble = answer.as_ref().err();
        if let Some((level, line)) = trouble_change(self.claude_trouble.as_ref(), trouble) {
            log::log!(level, "{line}");
        }
        self.claude_trouble = trouble.cloned();
    }

    /// Takes up the user's switch where it has moved since last looked at.
    pub(super) fn follow_claude_switch(&mut self, cx: &mut Context<Self>) {
        let on = StatusBarSettings::get_global(cx).claude_usage_polling;
        self.holds.set_polling(on);
        if on == self.claude_switch {
            return;
        }
        self.claude_switch = on;
        self.paces[Agent::Claude.source_index()] = Pace::default();
        self.claude_trouble = None;
        // What is out for Claude was dropped, so it answers for nothing.
        self.reading.retain(|agent| *agent != Agent::Claude);
        if on {
            // A list on screen waited for this as the account in use did.
            self.follow_listed_accounts(cx);
            let claude = Plan {
                agents: vec![Agent::Claude],
                full: false,
            };
            if StatusBarSettings::get_global(cx).claude_usage_button {
                self.read(claude, true, false, cx);
            }
        } else {
            self.show_live_only(self.now(cx));
        }
        cx.notify();
    }

    /// Leaves of Claude's numbers only what a running session brought and has
    /// not reset, which is all there is to show while the server is not asked.
    pub(super) fn show_live_only(&mut self, now: DateTime<Utc>) {
        let index = provider_index(agent_toolkit::accounts::Provider::Claude);
        let source = &mut self.sources[index];
        let ages = &self.claude_ages;
        let mut live = source.windows.clone();
        live.retain(|window| ages.from_report(window));
        let live = usage_result_policy::current(live, now);
        if live.is_empty() {
            self.claude_ages.clear();
            source.apply(
                Outcome::Clear(
                    Failure::new(FailureKind::UsageUnavailable, POLLING_OFF).unavailable(),
                ),
                now,
            );
        } else {
            source.windows = live;
            source.plan = None;
            source.balance = None;
            source.resets = None;
            source.api_spend = None;
            source.failure = None;
        }
        self.heard[index] = Heard::Answer;
    }

    /// Settles a read of the server against what a running session brought
    /// since, for the same account.
    pub(super) fn settle(&mut self, part: Part, now: DateTime<Utc>) -> Settled {
        let dropped = Settled {
            part: None,
            kept: Vec::new(),
        };
        let Part::Claude {
            outcome,
            answer,
            home,
            sign_in,
        } = part
        else {
            return Settled {
                part: Some(part),
                kept: Vec::new(),
            };
        };
        // A request the switch stopped, and any answer while it is off.
        if answer.as_ref().is_some_and(|answer| {
            !self.claude_switch || *answer == Err(claude_holds::switched_off())
        }) {
            return dropped;
        }
        let index = provider_index(agent_toolkit::accounts::Provider::Claude);
        let same_account = home
            .as_ref()
            .is_none_or(|home| *home == self.read_homes[index])
            && sign_in.as_ref().is_none_or(|sign_in| {
                self.signed_in[index]
                    .as_ref()
                    .is_none_or(|held| held == sign_in)
            });
        let mut during_read = std::mem::take(&mut self.claude_reported_in_flight);
        let whose = sign_in.clone().or_else(|| self.signed_in[index].clone());
        let windows = self.windows_beside(&outcome, &mut during_read, whose.as_ref());
        let live = self.sources[index]
            .reported_at
            .filter(|_| same_account)
            .map(|reported_at| Live {
                windows: &windows,
                reported_at,
                during_read: &during_read,
            });
        // Where a session's numbers outlive a failed read, the money read
        // before it goes with them, as Orca's does: it ages from the last
        // report, not from its own read.
        let unrenewed = match &outcome {
            Outcome::Keep(failure) => Some(failure.clone()),
            _ => None,
        };
        let (outcome, kept) = match live_claude::settle(outcome, live, now) {
            Settlement::Server(outcome) => (outcome, Vec::new()),
            Settlement::Mixed { outcome, kept } => (outcome, kept),
            Settlement::Shown { retry_at } => {
                if let Some(answer) = &answer {
                    self.note_claude_answer(answer);
                }
                self.paces[Agent::Claude.source_index()].note_outlived(retry_at, now);
                let source = &mut self.sources[index];
                source.windows =
                    usage_result_policy::current(std::mem::take(&mut source.windows), now);
                if let Some(failure) = &unrenewed {
                    source.expire_balance(failure, now);
                }
                return dropped;
            }
        };
        let kept = kept
            .into_iter()
            .filter_map(|kind| {
                let window = source_window(&self.sources[index].windows, kind)?;
                let read_at = self
                    .claude_ages
                    .read_at(window)
                    .or(self.sources[index].reported_at)?;
                Some((kind, read_at))
            })
            .collect();
        Settled {
            part: Some(Part::Claude {
                outcome,
                answer,
                home,
                sign_in,
            }),
            kept,
        }
    }

    /// Dates the windows a read left to the running session as that session's.
    pub(super) fn keep_reported(&mut self, kept: Vec<(WindowKind, DateTime<Utc>)>) {
        let index = provider_index(agent_toolkit::accounts::Provider::Claude);
        for (kind, read_at) in kept {
            self.claude_ages.reported(kind, read_at);
            let source = &mut self.sources[index];
            source.reported_at = source.reported_at.max(Some(read_at));
        }
    }
}

fn source_window(windows: &[crate::UsageWindow], kind: WindowKind) -> Option<&crate::UsageWindow> {
    windows
        .iter()
        .find(|window| window.kind == kind && window.label.is_none())
}
