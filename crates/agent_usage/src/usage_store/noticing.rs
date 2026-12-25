//! Changes made elsewhere that do not wait for the next read: a sign-in in a
//! terminal, and the settings.

use agent_toolkit::accounts::Provider;
use gpui::{AppContext as _, Context};
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, provider_index};
use crate::{
    AgentUsageSettings,
    usage_schedule::{Agent, Plan},
    usage_secrets,
};

impl AgentUsageStore {
    /// Reads at once an agent that is failing and has been signed in again
    /// since, so that a login in a terminal does not wait for the next poll.
    pub(super) fn look_for_new_sign_ins(&mut self, cx: &mut Context<Self>) {
        if self.speaks_for_another_machine() {
            return;
        }
        let failing: Vec<_> = [Provider::Claude, Provider::Codex]
            .into_iter()
            .filter(|provider| self.sources[provider_index(*provider)].failure.is_some())
            .collect();
        if failing.is_empty() {
            return;
        }
        let watch = self.watch.clone();
        cx.spawn(async move |this, cx| {
            let changed = cx
                .background_spawn(async move { watch.changed(&failing) })
                .await;
            this.update(cx, |this, cx| this.read_signed_in_anew(changed, cx))
                .ok();
        })
        .detach();
    }

    fn read_signed_in_anew(&mut self, changed: Vec<Provider>, cx: &mut Context<Self>) {
        // The read under way may have taken the sign-in from before this one
        // was written, so it is looked at again once that read ends.
        if self.fetching {
            self.sign_in_unread |= !changed.is_empty();
            return;
        }
        let now = self.now(cx);
        let shown = self.shown_agents(StatusBarSettings::get_global(cx));
        let agents: Vec<_> = changed
            .into_iter()
            .map(|provider| match provider {
                Provider::Claude => Agent::Claude,
                Provider::Codex => Agent::Codex,
            })
            .filter(|agent| shown.contains(agent) && self.paces[agent.source_index()].may_ask(now))
            .collect();
        for agent in &agents {
            self.paces[agent.source_index()].forget_check();
        }
        self.read(
            Plan {
                agents,
                full: false,
            },
            false,
            true,
            cx,
        );
    }

    /// Has a change of settings take effect at once rather than at the next
    /// read: the Claude switch, and an agent newly shown.
    pub(crate) fn follow_settings(&mut self, cx: &mut Context<Self>) {
        // A switch already off is taken up before anything saved is put up.
        self.follow_claude_switch(cx);
        self.last_shown = self.shown_agents(StatusBarSettings::get_global(cx));
        self.read_options = Some(AgentUsageSettings::get_global(cx).clone());
        self._settings = Some(
            cx.observe_global::<settings::SettingsStore>(|this, cx| this.settings_changed(cx)),
        );
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        self.follow_read_options(cx);
        let shown = self.shown_agents(StatusBarSettings::get_global(cx));
        let newly: Vec<_> = shown
            .iter()
            .copied()
            .filter(|agent| !self.last_shown.contains(agent))
            .collect();
        self.follow_claude_switch(cx);
        // What is no longer read holds no copy of its key either.
        for agent in self
            .last_shown
            .iter()
            .filter(|agent| !shown.contains(agent))
        {
            if let Agent::Local(local) = agent {
                usage_secrets::forget(local.row().id, cx);
            }
        }
        self.last_shown = self.shown_agents(StatusBarSettings::get_global(cx));
        if !newly.is_empty() {
            // A list already on screen has had nothing to ask until now.
            self.follow_listed_accounts(cx);
        }
        if !newly.is_empty() && Self::should_keep_polling(cx) {
            self.read(
                Plan {
                    agents: newly,
                    full: false,
                },
                false,
                true,
                cx,
            );
        }
    }
}
