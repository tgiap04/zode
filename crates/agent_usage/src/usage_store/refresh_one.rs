//! One agent read again on its own, from its row of the popover.

use gpui::Context;
use project::AgentId;
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, LocalAgent};
use crate::{
    usage_agents::MISTRAL_VIBE_AGENT_ID,
    usage_keychain::KeychainPrompts,
    usage_parts::Part,
    usage_schedule::{Agent, Plan},
    usage_secrets,
};

fn agent_named(id: &AgentId) -> Option<Agent> {
    match id.as_ref() {
        project::CLAUDE_CODE_AGENT_ID => Some(Agent::Claude),
        project::CODEX_AGENT_ID => Some(Agent::Codex),
        name => LocalAgent::named(name).map(Agent::Local),
    }
}

impl AgentUsageStore {
    /// Reads `agent` alone for a person who pressed its row's refresh: a held
    /// Codex token gets its try, while Claude's holds still hold, and a prompt
    /// left unanswered or refused may come up again. `forced` asks through a
    /// wait the server named.
    pub(crate) fn refresh_agent(&mut self, agent: &AgentId, forced: bool, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        cx.default_global::<KeychainPrompts>().clear();
        usage_secrets::ask_again(Some(agent.as_ref()), cx);
        if agent.as_ref() == MISTRAL_VIBE_AGENT_ID {
            self.reader_memory.vibe.ask_again();
        }
        if agent.as_ref() == project::CLAUDE_CODE_AGENT_ID {
            self.resetting.claude_asked_for = true;
        }
        self.read_one(agent, forced, cx);
    }

    /// Reads `agent` alone, whoever asks.
    pub(super) fn read_one(&mut self, agent: &AgentId, forced: bool, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        self.follow_claude_switch(cx);
        let shown = self.shown_agents(StatusBarSettings::get_global(cx));
        let Some(agent) = agent_named(agent).filter(|agent| shown.contains(agent)) else {
            return;
        };
        if self.awaits(agent) || self.is_queued(agent) {
            return;
        }
        let now = self.now(cx);
        self.take_up_the_clock(now);
        if !forced && !self.paces[agent.source_index()].may_ask(now) {
            return;
        }
        let plan = Plan {
            agents: vec![agent],
            full: false,
        };
        if self.fetching {
            // What is queued shares one press, which only Codex's guard has a
            // use for.
            self.queue(plan, &[agent], agent == Agent::Codex, false);
        } else {
            self.read_for(plan, forced, true, false, cx);
            // The bar's own button was not the one pressed.
            self.by_hand = false;
        }
        self.arm(cx);
        cx.notify();
    }

    /// Whether this store reads `agent` at all.
    pub(crate) fn reads_agent(&self, agent: &AgentId, settings: &StatusBarSettings) -> bool {
        self.may_poll()
            && agent_named(agent).is_some_and(|agent| self.shown_agents(settings).contains(&agent))
    }

    /// Whether asking for `agent` now would add nothing.
    pub(crate) fn is_reading_agent(&self, agent: &AgentId) -> bool {
        agent_named(agent).is_some_and(|agent| self.awaits(agent) || self.is_queued(agent))
    }

    /// Whether `agent`'s row shows a read as under way.
    pub(crate) fn is_refreshing_agent(&self, agent: &AgentId) -> bool {
        agent_named(agent).is_some_and(|agent| {
            (self.show_progress && self.awaits(agent)) || self.is_queued(agent)
        })
    }

    /// Notes that the read under way has heard about `part`'s agent.
    pub(super) fn note_answered(&mut self, part: &Part) {
        self.answered.push(match part {
            Part::Claude { .. } => Agent::Claude,
            Part::Codex { .. } => Agent::Codex,
            Part::Local(local, _) => Agent::Local(*local),
        });
    }

    fn awaits(&self, agent: Agent) -> bool {
        self.fetching && self.reading.contains(&agent) && !self.answered.contains(&agent)
    }

    fn is_queued(&self, agent: Agent) -> bool {
        self.queued
            .as_ref()
            .is_some_and(|queued| queued.forced.contains(&agent))
    }
}
