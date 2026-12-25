//! The accounts Zode moved off because they had run out, so that two spent ones
//! are not gone back and forth between while nothing else is known of them.
//! Orca's account cooldowns (MIT).

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, TimeDelta, Utc};

use crate::account_switch_seen::Seen;

/// Orca's wait where no reset is named.
const WITHOUT_A_RESET: TimeDelta = TimeDelta::hours(5);

/// Each account left, `None` for the CLI's own sign-in, and what it was spent
/// for: `None` is every model, else one model's own limit, in a bucket of its
/// own as in Orca.
type Left = HashMap<(Provider, Option<String>, Option<&'static str>), Hold>;

#[derive(Clone, Copy)]
struct Hold {
    since: DateTime<Utc>,
    until: DateTime<Utc>,
}

/// Until when each account left is taken to be spent.
#[derive(Clone, Default)]
pub(crate) struct LeftSpent(Arc<Mutex<Left>>);

impl LeftSpent {
    /// What every switch of this app goes by. A test gets its own.
    pub(crate) fn of_the_app() -> Self {
        static APP: LazyLock<LeftSpent> = LazyLock::new(LeftSpent::default);
        if cfg!(test) {
            Self::default()
        } else {
            APP.clone()
        }
    }

    pub(crate) fn note(
        &self,
        provider: Provider,
        account: Option<String>,
        model: Option<&'static str>,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) {
        let until = resets_at
            .filter(|resets_at| *resets_at > now)
            .unwrap_or(now + WITHOUT_A_RESET);
        let mut left = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        left.insert((provider, account, model), Hold { since: now, until });
    }

    /// Whether `account` is to be passed over by a session that needs room for
    /// `model`. `seen` is what is held of its numbers, which count every model:
    /// read after it was left and showing room, they end that hold.
    pub(crate) fn holds(
        &self,
        provider: Provider,
        account: &Option<String>,
        model: Option<&'static str>,
        now: DateTime<Utc>,
        seen: Option<Seen>,
    ) -> bool {
        let left = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let held = |model| {
            left.get(&(provider, account.clone(), model))
                .filter(|hold| hold.until > now)
        };
        let room_since = |hold: &Hold| {
            seen.is_some_and(|seen| seen.at > hold.since && !seen.quota.exhausted(now))
        };
        held(None).is_some_and(|hold| !room_since(hold)) || model.is_some() && held(model).is_some()
    }
}
