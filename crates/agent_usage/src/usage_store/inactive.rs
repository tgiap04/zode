//! The entry points to the other accounts' numbers, and the sweep that reads
//! them while a list of them is on screen.

use std::path::PathBuf;

use agent_toolkit::accounts::{Accounts, Provider};
use gpui::{App, AppContext as _, AsyncApp, Context, Subscription, WeakEntity};
use project::AgentId;
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, GlobalAgentUsageStore, provider_index};
use crate::{
    Outcome, SourceState, account_switch,
    account_switch_seen::{Seen, SeenAccounts},
    inactive_accounts::{
        AccountsWatch, Candidate, Held, Listing, STOPPED_FOR, Step, next_read, own_home,
        read::{self, Answered, Reader},
    },
    usage_account_gauge::AccountUsage,
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_schedule::Wait,
    usage_sign_in::SignIn,
};

/// What a sweep goes by, as of when it looked.
#[derive(Clone, Copy, Default)]
pub(super) struct Pass {
    /// Changes of account seen when the list was made.
    pub(super) changes: u64,
    /// Refusals Claude had given when the sweep began.
    pub(super) denials: u64,
}

/// What the sweep does next.
pub(super) enum Next {
    /// The account changed while the list was being made.
    Relist,
    Read {
        id: Option<String>,
        home: PathBuf,
        reader: Reader,
    },
    Wait(std::time::Duration),
    Done,
}

fn agent_id(provider: Provider) -> AgentId {
    AgentId::new(match provider {
        Provider::Claude => project::CLAUDE_CODE_AGENT_ID,
        Provider::Codex => project::CODEX_AGENT_ID,
    })
}

impl AgentUsageStore {
    /// What is known of the account `account_id`, `None` for the CLI's own
    /// sign-in. Numbers are only ever those read from that account's home.
    pub(crate) fn account_usage(
        &self,
        provider: Provider,
        account_id: Option<&str>,
    ) -> AccountUsage {
        let index = provider_index(provider);
        let others = &self.others[index];
        let held = others.held.get(&account_id.map(str::to_string));
        let selected = others
            .listing
            .as_ref()
            .map_or(account_id.is_none(), |listing| {
                listing.selected.as_deref() == account_id
            });
        let source = &self.sources[index];
        let agent = agent_id(provider);
        // The read of the account in use covers whatever shares its home.
        if self.reads_home_of(provider, account_id) && (selected || source.fetched_at.is_some()) {
            return AccountUsage {
                source: source.clone(),
                reading: self.is_reading_agent(&agent),
            };
        }
        let due =
            others.sweep.is_some() && !selected && held.is_some_and(|held| held.asked_at.is_none());
        AccountUsage {
            source: held.map_or_else(
                || SourceState::new(agent.clone()),
                |held| held.source.clone(),
            ),
            reading: held.is_some_and(|held| held.reading)
                || due
                || (selected && self.is_reading_agent(&agent)),
        }
    }

    /// Whether the numbers of the account in use were read from the home of the
    /// account `account_id`.
    pub(super) fn reads_home_of(&self, provider: Provider, account_id: Option<&str>) -> bool {
        let own = self.cache.as_ref().map(|cache| own_home(provider, cache));
        let listing = self.others[provider_index(provider)].listing.as_ref();
        let Some(home) = listing
            .and_then(|listing| listing.home_of(account_id))
            .or_else(|| own.filter(|_| account_id.is_none()))
        else {
            // Nothing looked up yet: the CLI's own is taken to be in use.
            return account_id.is_none() && listing.is_none();
        };
        let read = self.read_homes[provider_index(provider)].as_ref();
        read.or(own) == Some(home)
    }

    /// The accounts of `provider` as last looked up.
    pub(crate) fn account_listing(&self, provider: Provider) -> Option<&Listing> {
        self.others[provider_index(provider)].listing.as_ref()
    }

    /// Reads the accounts of `provider` that are not in use, for as long as the
    /// returned watch is held.
    pub(crate) fn read_inactive_accounts(
        &mut self,
        provider: Provider,
        cx: &mut Context<Self>,
    ) -> AccountsWatch {
        let watch = AccountsWatch::new();
        self.others[provider_index(provider)].watch(&watch);
        self.sweep_accounts(provider, cx);
        watch
    }

    /// Reads one account again for a person who asked. The account in use is
    /// asked as from its row of the popover. Another Codex account is asked
    /// again within its minute; Claude's is not, and no wait is lifted.
    pub(crate) fn refresh_account(
        &mut self,
        provider: Provider,
        account_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.reads_home_of(provider, account_id) {
            self.refresh_agent(&agent_id(provider), true, cx);
            return;
        }
        let others = &mut self.others[provider_index(provider)];
        let Some(held) = others.held.get_mut(&account_id.map(str::to_string)) else {
            return;
        };
        if provider == Provider::Codex {
            held.asked_at = None;
            held.pressed = true;
        }
        self.sweep_accounts(provider, cx);
        cx.notify();
    }

    /// Puts the account `account_id` in use for new sessions.
    pub(crate) fn select_account(
        &mut self,
        provider: Provider,
        account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(cache) = self.cache.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let chosen = account_id.clone();
            let saved = cx
                .background_spawn(async move {
                    agent_toolkit::store::update(&cache.accounts_file, |known: &mut Accounts| {
                        known.select(provider, chosen.as_deref())
                    })
                })
                .await;
            if let Err(error) = saved {
                log::warn!("agent usage: the account could not be chosen: {error:#}");
                return;
            }
            this.update(cx, |this, cx| {
                // Before the list says who is in use, so that the numbers on
                // screen stay with whose they are.
                this.read_new_account(provider, cx);
                if let Some(listing) = &mut this.others[provider_index(provider)].listing {
                    listing.selected = account_id;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Lists again the accounts on screen, so that they say which is in use.
    pub(super) fn follow_listed_accounts(&mut self, cx: &mut Context<Self>) {
        for provider in Provider::ALL {
            self.follow_accounts_of(provider, cx);
        }
    }

    pub(super) fn follow_accounts_of(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.account_changes += 1;
        let others = &mut self.others[provider_index(provider)];
        others.changes += 1;
        if others.is_watched() {
            self.sweep_accounts(provider, cx);
        }
        cx.notify();
    }

    /// Keeps the numbers of the accounts being switched from with them.
    pub(super) fn keep_outgoing_numbers(&mut self) {
        for provider in Provider::ALL {
            let index = provider_index(provider);
            let Some(listing) = self.others[index].listing.clone() else {
                continue;
            };
            for account in &listing.accounts {
                if self.sources[index].fetched_at.is_some()
                    && self.reads_home_of(provider, account.id.as_deref())
                {
                    self.keep_read(provider, account.id.clone());
                }
            }
        }
    }

    /// Holds the numbers of the account in use as those of `id` too.
    fn keep_read(&mut self, provider: Provider, id: Option<String>) {
        let index = provider_index(provider);
        let source = self.sources[index].clone();
        let held = self.others[index]
            .held
            .entry(id)
            .or_insert_with(|| Held::new(agent_id(provider)));
        held.asked_at = source.fetched_at;
        held.source = source;
    }

    fn sweep_accounts(&mut self, provider: Provider, cx: &mut Context<Self>) {
        // Accounts are kept on this machine, so only its store has them.
        if self.speaks_for_another_machine() || !self.may_poll() {
            return;
        }
        if provider == Provider::Claude {
            self.follow_claude_switch(cx);
        }
        let index = provider_index(provider);
        let Some(cache) = self.cache.clone() else {
            return;
        };
        if self.others[index].sweep.is_some() {
            return;
        }
        self.others[index].sweep = Some(cx.spawn(async move |this, cx| {
            sweep(&this, provider, cache, cx).await;
            // Gone with the store.
            this.update(cx, |this, cx| {
                this.others[index].sweep = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether the user has `provider`'s usage read at all.
    fn reads_accounts(&self, provider: Provider, cx: &App) -> bool {
        let (claude, codex) = Self::agents_to_fetch(StatusBarSettings::get_global(cx));
        self.may_poll()
            && match provider {
                Provider::Claude => claude && self.claude_switch,
                Provider::Codex => codex,
            }
    }

    /// What is held of the accounts' numbers, for a switch that cannot or need
    /// not ask about them.
    /// For a session that needs `model`, whose own window counts too.
    pub(super) fn seen_accounts(&self, model: Option<&str>) -> SeenAccounts {
        Provider::ALL
            .into_iter()
            .flat_map(|provider| {
                let held = self.others[provider_index(provider)].held.iter();
                held.filter_map(move |(id, held)| {
                    let quota = account_switch::quota_for(&held.source.windows, model)?;
                    let at = held.source.fetched_at?;
                    let failed = held.source.failure.is_some();
                    Some(((provider, id.clone()), Seen { quota, at, failed }))
                })
            })
            .collect()
    }

    /// Takes up `listing` and picks the account to ask next.
    pub(super) fn next_account(
        &mut self,
        provider: Provider,
        listing: Listing,
        pass: Pass,
        cx: &mut Context<Self>,
    ) -> Next {
        let index = provider_index(provider);
        if self.others[index].changes != pass.changes {
            return Next::Relist;
        }
        let now = self.now(cx);
        self.others[index]
            .held
            .retain(|id, _| listing.home_of(id.as_deref()).is_some());
        for account in &listing.accounts {
            self.others[index]
                .held
                .entry(account.id.clone())
                .or_insert_with(|| Held::new(agent_id(provider)))
                .follow_identity(account.who.as_deref());
        }
        let changed = self.others[index].listing.as_ref() != Some(&listing);
        self.others[index].listing = Some(listing.clone());
        // Numbers already read of an account no longer in use stand for a read
        // of it.
        for account in &listing.accounts {
            let never_asked = self.others[index]
                .held
                .get(&account.id)
                .is_some_and(|held| held.asked_at.is_none() && !held.pressed);
            if account.id != listing.selected
                && never_asked
                && self.sources[index].fetched_at.is_some()
                && self.reads_home_of(provider, account.id.as_deref())
            {
                self.keep_read(provider, account.id.clone());
            }
        }
        if changed {
            cx.notify();
        }

        if !self.others[index].is_watched() || !self.reads_accounts(provider, cx) {
            return self.done_sweeping(provider);
        }
        // A refusal of the account in use, or of any other asker, since the
        // sweep began.
        if provider == Provider::Claude && self.holds.denials() != pass.denials {
            let until = now + STOPPED_FOR;
            self.others[index].stop_until(now, until);
        }
        let rate_limited_until = match provider {
            Provider::Claude => self.holds.others_stopped_until(now),
            Provider::Codex => None,
        };
        let selected_home = listing.home_of(listing.selected.as_deref());
        let others = &mut self.others[index];
        others.stopped_until = others.stopped_until.and_then(|wait| wait.as_of(now));
        let candidates: Vec<Candidate> = listing
            .accounts
            .iter()
            .map(|account| {
                let held = others.held.get(&account.id);
                Candidate {
                    selected: account.id == listing.selected,
                    shares_selected_home: selected_home == Some(&account.home),
                    asked_at: held.and_then(|held| held.asked_at),
                    retry_at: held
                        .and_then(|held| held.source.failure.as_ref())
                        .and_then(|failure| failure.retry_at),
                }
            })
            .collect();
        let stopped_until = others.stopped_until.map(Wait::ends).max(rate_limited_until);
        let account = match next_read(&candidates, others.last_sent_at, stopped_until, now) {
            Step::Read(at) => listing.accounts.get(at),
            Step::Wait(wait) => return Next::Wait(wait),
            Step::Done => None,
        };
        let Some(account) = account else {
            return self.done_sweeping(provider);
        };
        let prompts = cx.default_global::<KeychainPrompts>().clone();
        let Some(held) = self.others[index].held.get_mut(&account.id) else {
            return Next::Done;
        };
        held.reading = true;
        held.asked_at = Some(now);
        let pressed = std::mem::take(&mut held.pressed);
        cx.notify();
        Next::Read {
            id: account.id.clone(),
            home: account.home.clone(),
            reader: Reader {
                http_client: cx.http_client(),
                executor: cx.background_executor().clone(),
                prompts,
                holds: self.holds.clone(),
                guard: self.codex_guard.for_read(pressed),
            },
        }
    }

    /// A press the sweep ends without serving is not kept: a later read is not
    /// the one that was asked for.
    fn done_sweeping(&mut self, provider: Provider) -> Next {
        for held in self.others[provider_index(provider)].held.values_mut() {
            held.pressed = false;
        }
        Next::Done
    }

    fn account_answered(
        &mut self,
        provider: Provider,
        id: Option<String>,
        who: SignIn,
        answered: Answered,
        cx: &mut Context<Self>,
    ) {
        let now = self.now(cx);
        let others = &mut self.others[provider_index(provider)];
        if answered.sent {
            others.last_sent_at = Some(now);
        }
        if answered.stops {
            others.stop_until(now, now + STOPPED_FOR);
        }
        let mut read_now = None;
        if let Some(held) = others.held.get_mut(&id) {
            held.reading = false;
            let good = matches!(answered.outcome, Outcome::Windows(_));
            held.source.apply(answered.outcome.with_plain_names(), now);
            read_now = good.then(|| (held.source.agent.clone(), held.source.windows.clone()));
        }
        if let Some((agent, windows)) = read_now
            && let Some(account) = who.history_account()
        {
            self.record_history(&agent, account, &windows, cx);
        }
        cx.notify();
    }
}

/// Asks one account after another until none is due, the list is closed or the
/// provider refuses.
async fn sweep(
    this: &WeakEntity<AgentUsageStore>,
    provider: Provider,
    cache: UsageCache,
    cx: &mut AsyncApp,
) {
    let Ok(denials) = this.update(cx, |this, _| this.holds.denials()) else {
        return;
    };
    loop {
        let Ok(changes) = this.update(cx, |this, _| this.others[provider_index(provider)].changes)
        else {
            return;
        };
        let listed = cx
            .background_spawn({
                let cache = cache.clone();
                async move { Listing::load(provider, &cache) }
            })
            .await;
        let listing = match listed {
            Ok(listing) => listing,
            Err(error) => {
                log::warn!("agent usage: the accounts could not be listed: {error:#}");
                return;
            }
        };
        let pass = Pass { changes, denials };
        let next = this.update(cx, |this, cx| {
            this.next_account(provider, listing, pass, cx)
        });
        match next {
            Ok(Next::Read { id, home, reader }) => {
                let own = id.is_none();
                let claude_home = cache.claude_home.clone();
                let cache = cache.clone();
                let (who, answered) = cx
                    .background_spawn(async move {
                        // Whose the token is, before it is asked with.
                        let who = cache.sign_in(provider, (!own).then_some(home.as_path()));
                        let answered = read::read(provider, &home, own, &claude_home, reader).await;
                        (who, answered)
                    })
                    .await;
                let noted = this.update(cx, |this, cx| {
                    this.account_answered(provider, id, who, answered, cx)
                });
                if noted.is_err() {
                    return;
                }
            }
            Ok(Next::Relist) => {}
            Ok(Next::Wait(wait)) => cx.background_executor().timer(wait).await,
            Ok(Next::Done) | Err(_) => return,
        }
    }
}

/// What is known of the account `account_id` of `provider`, `None` for the CLI's
/// own sign-in. `None` where no usage is read at all.
pub fn account_usage(
    provider: Provider,
    account_id: Option<&str>,
    cx: &App,
) -> Option<AccountUsage> {
    let store = &cx.try_global::<GlobalAgentUsageStore>()?.0;
    Some(store.read(cx).account_usage(provider, account_id))
}

/// Lists again the accounts on screen, for the one who added or signed in to
/// one.
pub fn list_accounts_again(cx: &mut App) {
    if let Some(store) = cx.try_global::<GlobalAgentUsageStore>() {
        store
            .0
            .clone()
            .update(cx, |store, cx| store.follow_listed_accounts(cx));
    }
}

/// Reads this machine's accounts of `provider` that are not in use, for as long
/// as the returned watch is held. Call it when a list of them opens, not from
/// drawing it.
pub fn read_inactive_accounts(provider: Provider, cx: &mut App) -> AccountsWatch {
    AgentUsageStore::global(cx).update(cx, |store, cx| store.read_inactive_accounts(provider, cx))
}

/// Reads one account again, for the person who pressed its refresh.
pub fn refresh_account_usage(provider: Provider, account_id: Option<&str>, cx: &mut App) {
    AgentUsageStore::global(cx).update(cx, |store, cx| {
        store.refresh_account(provider, account_id, cx)
    });
}

/// Draws `T` again when what is known of an account changes.
pub fn observe_account_usage<T: 'static>(cx: &mut Context<T>) -> Subscription {
    on_account_usage(cx, |_, cx| cx.notify())
}

/// Runs `changed` when what is known of an account, or what is saved to read
/// it with, changes.
pub fn on_account_usage<T: 'static>(
    cx: &mut Context<T>,
    mut changed: impl FnMut(&mut T, &mut Context<T>) + 'static,
) -> Subscription {
    let store = AgentUsageStore::global(cx);
    cx.observe(&store, move |this, _, cx| changed(this, cx))
}

#[cfg(test)]
#[path = "inactive_race_tests.rs"]
mod race_tests;

/// Puts a week's use on the account in use of `provider`, for the tests of the
/// crate that draws it.
#[cfg(any(test, feature = "test-support"))]
pub fn plant_account_usage(provider: Provider, weekly_percent: u8, cx: &mut App) {
    let windows = vec![crate::UsageWindow {
        percent: weekly_percent,
        resets_at: None,
        label: None,
        kind: crate::WindowKind::Weekly,
        short_of_full: false,
    }];
    AgentUsageStore::global(cx).update(cx, |store, cx| {
        let index = provider_index(provider);
        store.sources[index].apply(crate::Outcome::Windows(windows.into()), chrono::Utc::now());
        cx.notify();
    });
}
