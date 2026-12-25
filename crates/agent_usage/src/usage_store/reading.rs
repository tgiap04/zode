//! What one read asks, and what comes after it.

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use gpui::Context;
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, LocalAgent, provider_index};

/// What was asked while a read that did not cover it was under way.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Queued {
    pub(super) plan: Plan,
    /// Those of the plan's that Zode or a person asked for, which no wait the
    /// server named holds back.
    pub(super) forced: Vec<Agent>,
    /// A person pressed refresh among them.
    pub(super) pressed: bool,
    /// It was the bar's own button, which then spins.
    pub(super) by_hand: bool,
}
use crate::{
    claude::AskResets,
    usage_keychain::KeychainPrompts,
    usage_parts::{Ask, Wanted, read_parts},
    usage_schedule::{Agent, Pace, Plan},
};

impl AgentUsageStore {
    /// The agents whose quota is read: those shown, and on another machine
    /// only the two that can be asked there.
    pub(super) fn shown_agents(&self, settings: &StatusBarSettings) -> Vec<Agent> {
        let (claude_on, codex_on) = Self::agents_to_fetch(settings);
        let claude = (claude_on && self.claude_switch).then_some(Agent::Claude);
        let codex = codex_on.then_some(Agent::Codex);
        let local = if self.speaks_for_another_machine() {
            Vec::new()
        } else {
            LocalAgent::shown(settings)
        };
        claude
            .into_iter()
            .chain(codex)
            .chain(local.into_iter().map(Agent::Local))
            .collect()
    }

    /// The shown agents with what the schedule knows of each. One that is not
    /// shown is forgotten, so that showing it again reads it at once.
    pub(super) fn states(&mut self, settings: &StatusBarSettings) -> Vec<(Agent, Pace)> {
        let shown = self.shown_agents(settings);
        for (index, pace) in self.paces.iter_mut().enumerate() {
            if !shown.iter().any(|agent| agent.source_index() == index) {
                *pace = Pace::default();
            }
        }
        shown
            .into_iter()
            .map(|agent| (agent, self.paces[agent.source_index()]))
            .collect()
    }

    /// Takes a clock set back into account before the paces are asked.
    pub(super) fn take_up_the_clock(&mut self, now: DateTime<Utc>) {
        for pace in &mut self.paces {
            pace.take_up_the_clock(now);
        }
        self.holds.take_up_the_clock(now);
        self.last_polled_at = self.last_polled_at.map(|polled| polled.min(now));
    }

    /// What a read of `agents` asks, or `None` when there is nothing to ask.
    fn wanted(&self, settings: &StatusBarSettings, agents: &[Agent]) -> Option<Wanted> {
        let ask = |button: bool, agent: Agent| match (button, agents.contains(&agent)) {
            (false, _) => Ask::Off,
            (true, true) => Ask::Read,
            (true, false) => Ask::Skip,
        };
        let (claude_on, codex_on) = Self::agents_to_fetch(settings);
        let claude = if claude_on && !self.claude_switch {
            Ask::Skip
        } else {
            ask(claude_on, Agent::Claude)
        };
        let codex = ask(codex_on, Agent::Codex);
        let local_due: Vec<_> = agents
            .iter()
            .filter_map(|agent| match agent {
                Agent::Local(local) => Some(*local),
                Agent::Claude | Agent::Codex => None,
            })
            .collect();
        (claude == Ask::Read || codex == Ask::Read || !local_due.is_empty()).then(|| Wanted {
            claude,
            codex,
            local_shown: LocalAgent::shown(settings),
            local_due,
            handed: Vec::new(),
            cursor_keychain: settings.cursor_usage_from_keychain,
            cache: self.cache.clone(),
            prompts: KeychainPrompts::default(),
            holds: self.holds.clone(),
            resets: AskResets {
                explicit: false,
                version: self.resetting.version.clone(),
            },
            watch: self.watch.clone(),
            codex_guard: self.codex_guard.clone(),
        })
    }

    /// Reads the agents of `due`, concurrently.
    ///
    /// The reads run on the background executor: they spawn `codex`, may shell
    /// out to the keychain, and wait on HTTP, and any one of those blocking
    /// for a moment is a moment the whole UI does not draw.
    ///
    /// One read is under way at a time. One asked for meanwhile that the read
    /// under way does not cover follows it, when a person asked or it is
    /// `owed`: nothing else would ask for it soon. The rest is due again soon
    /// enough.
    pub(super) fn read(&mut self, due: Plan, forced: bool, owed: bool, cx: &mut Context<Self>) {
        self.read_for(due, forced, false, owed, cx);
    }

    /// [`Self::read`], where `pressed` says that a person pressed refresh,
    /// which `forced` alone does not: Zode forces reads of its own.
    pub(super) fn read_for(
        &mut self,
        due: Plan,
        forced: bool,
        pressed: bool,
        owed: bool,
        cx: &mut Context<Self>,
    ) {
        if due.agents.is_empty() {
            return;
        }
        if self.fetching {
            let covered = due.agents.iter().all(|agent| self.reading.contains(agent));
            if (forced || owed) && !covered {
                let forced = if forced {
                    due.agents.clone()
                } else {
                    Vec::new()
                };
                self.queue(due, &forced, pressed, pressed);
            }
            return;
        }

        let prompts = cx.default_global::<KeychainPrompts>().clone();
        let Some(mut wanted) = self.wanted(StatusBarSettings::get_global(cx), &due.agents) else {
            return;
        };
        let Some(target) = self.fetch_target(cx) else {
            return;
        };

        self.show_progress = forced || !self.has_read;
        self.has_read = true;
        self.by_hand = pressed;
        self.fetching = true;
        #[cfg(test)]
        {
            self.reads.push(due.agents.clone());
        }
        self.reading = due.agents;
        self.answered.clear();
        self.superseded.clear();
        // Stamped here rather than on the answer: this is the moment the
        // requests go out.
        if due.full {
            self.last_polled_at = Some(self.now(cx));
        }
        cx.notify();

        wanted.prompts = prompts;
        wanted.handed = self.hand_out(&wanted.local_due, cx);
        wanted.codex_guard = wanted.codex_guard.for_read(pressed);
        if wanted.claude == Ask::Read {
            let signed_in = self.signed_in[provider_index(Provider::Claude)].as_ref();
            wanted.resets.explicit = self.resetting.takes_claude_asked_for(signed_in) || pressed;
        }
        let parts = read_parts(
            target,
            wanted,
            cx.http_client(),
            cx.background_executor().clone(),
        );
        self.apply_parts(parts, cx);
    }

    pub(super) fn queue(&mut self, due: Plan, forced: &[Agent], pressed: bool, by_hand: bool) {
        let queued = self.queued.get_or_insert_default();
        for agent in forced {
            if !queued.forced.contains(agent) {
                queued.forced.push(*agent);
            }
        }
        queued.pressed |= pressed;
        queued.by_hand |= by_hand;
        queued.plan.full |= due.full;
        for agent in due.agents {
            if !queued.plan.agents.contains(&agent) {
                queued.plan.agents.push(agent);
            }
        }
    }

    /// Asks what was queued, of the agents still shown. Where nobody asked in
    /// person, a wait the server named meanwhile holds.
    pub(super) fn read_queued(&mut self, queued: Queued, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        self.follow_claude_switch(cx);
        let shown = self.shown_agents(StatusBarSettings::get_global(cx));
        let now = self.now(cx);
        self.take_up_the_clock(now);
        let Queued {
            mut plan,
            forced,
            pressed,
            by_hand,
        } = queued;
        plan.agents.retain(|agent| {
            shown.contains(agent)
                && (forced.contains(agent) || self.paces[agent.source_index()].may_ask(now))
        });
        // Taking up the switch may have begun a read, which this one follows.
        if self.fetching {
            if !plan.agents.iter().all(|agent| self.reading.contains(agent)) {
                self.queue(plan, &forced, pressed, by_hand);
            }
            return;
        }
        self.read_for(plan, !forced.is_empty(), pressed, true, cx);
        // A row's press is a person's, and still not the bar's button.
        self.by_hand = by_hand;
    }

    /// Ends a read after its last answer.
    pub(crate) fn finish_read(&mut self, cx: &mut Context<Self>) {
        self.stop_reading();
        self.account_changes += 1;
        self.switch_spent_accounts(cx);
        if let Some(queued) = self.queued.take() {
            self.read_queued(queued, cx);
        }
        if std::mem::take(&mut self.sign_in_unread) {
            self.look_for_new_sign_ins(cx);
        }
        // A failure just answered may be due again before the timer is set for.
        self.arm(cx);
        cx.notify();
    }
}
