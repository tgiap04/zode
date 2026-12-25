//! Moving to another account: by itself when the one in use has run out, and
//! what is read once one was chosen, by Zode or by the user.

use std::path::PathBuf;

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use gpui::{AsyncApp, Context, WeakEntity};

use super::{AgentUsageStore, UsageHost, announce_switch, provider_index, resetting::agent_of};
use crate::{
    UsageWindow,
    account_switch::{Sources, switch_if_spent},
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_parts::READS_THIS_MACHINE,
    usage_schedule::{Pace, Plan},
};

impl AgentUsageStore {
    /// Moves off an account that has run out. Asks the other accounts only when
    /// one has, and then not at every tick: a spent account stays so for hours.
    pub(super) fn switch_spent_accounts(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.switch_checks += 1;
        }
        let now = Utc::now();
        if !matches!(self.host, UsageHost::ThisMachine) {
            return;
        }
        let mut spent = self.spent_accounts(now);
        // One under way is let finish: it may have changed the accounts file,
        // and what goes with that is still to come.
        spent.retain(|(_, index, ..)| self._switch[*index].is_none());
        if spent.is_empty() {
            return;
        }
        let cache = self
            .cache
            .clone()
            .or_else(|| READS_THIS_MACHINE.then(UsageCache::of_the_user));
        let Some(cache) = cache else {
            return;
        };
        let sources = Sources::reading(
            &cache,
            cx.default_global::<KeychainPrompts>().clone(),
            cx.http_client(),
            cx.background_executor().clone(),
            self.holds.clone(),
            self.codex_guard.for_read(false),
        )
        .knowing(self.seen_accounts(None))
        .remembering(self.left_spent.clone())
        .not_during(self.resetting.out.since());
        for (provider, index, home, windows) in spent {
            let sources = sources.clone();
            self._switch[index] = Some(cx.spawn(async move |this, cx| {
                leave_spent(&this, &sources, provider, home, windows, now, cx).await;
                this.update(cx, |this, _| this._switch[index] = None).ok();
            }));
        }
    }

    /// Reads afresh after Zode itself moved `provider` to another account.
    pub(crate) fn read_switched_account(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.read_new_account(provider, cx);
    }

    /// Reads `provider` afresh after another of its accounts was chosen: how
    /// long to leave the one before alone says nothing about this one. What is
    /// known of every other agent still holds, the waits their servers named
    /// too, and what is asked of them is left to answer.
    pub(crate) fn read_new_account(&mut self, provider: Provider, cx: &mut Context<Self>) {
        let index = provider_index(provider);
        let agent = agent_of(provider);
        // The hold is of the account left. The other provider's stands.
        self.last_switch_attempts[index] = None;
        // A list on screen keeps the numbers of the account left and ticks the
        // one now in use.
        self.keep_outgoing_numbers();
        self.follow_accounts_of(provider, cx);
        self.paces[index] = Pace::default();
        // A load of the saved numbers is about the account before.
        self._restore = None;
        match provider {
            Provider::Claude => {
                self.claude_trouble = None;
                self.claude_selected = None;
                self.claude_rejected.clear();
                self.claude_generation += 1;
                // With the server not to be asked, no read will say these are
                // another account's.
                if !self.claude_switch {
                    self.claude_ages.clear();
                    self.show_live_only(self.now(cx));
                }
            }
            Provider::Codex => self.codex_generation += 1,
        }
        // What the read under way asked of it is of the account before, so it
        // covers nothing.
        if self.fetching && self.reading.contains(&agent) {
            self.reading.retain(|reading| *reading != agent);
            self.superseded.push(agent);
        }
        let awaited = self
            .reading
            .iter()
            .any(|reading| !self.answered.contains(reading));
        if self.fetching && !awaited {
            self._fetch = None;
            self.stop_reading();
        }
        if !self.may_poll() {
            return;
        }
        // Behind what is still awaited, or with what waited for that: a press
        // still to be answered keeps its try.
        let plan = Plan {
            agents: vec![agent],
            full: false,
        };
        self.queue(plan, &[agent], false, false);
        if !self.fetching
            && let Some(queued) = self.queued.take()
        {
            self.read_queued(queued, cx);
        }
        self.arm(cx);
        cx.notify();
    }
}

/// Moves `provider` off the account at `home`, whose `windows` are spent, and
/// says and reads what goes with that.
async fn leave_spent(
    this: &WeakEntity<AgentUsageStore>,
    sources: &Sources,
    provider: Provider,
    home: Option<PathBuf>,
    windows: Vec<UsageWindow>,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) {
    match sources.may_switch(provider).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            log::warn!("switching accounts failed: {error:#}");
            return;
        }
    }
    let noted = this.update(cx, |this, _| {
        this.last_switch_attempts[provider_index(provider)] = Some(now);
    });
    if noted.is_err() {
        return;
    }
    match switch_if_spent(sources, provider, home, windows, now).await {
        Ok(Some(switched)) => {
            cx.update(|cx| announce_switch(&switched, cx));
            this.update(cx, |this, cx| {
                this.read_switched_account(switched.provider, cx)
            })
            .ok();
        }
        Ok(None) => {}
        Err(error) => log::warn!("switching accounts failed: {error:#}"),
    }
}
