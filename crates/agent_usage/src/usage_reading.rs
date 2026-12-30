//! What a provider's read hands the store: a reading, or why there is none.
//!
//! A provider names the *kind* of failure and leaves the rest to one place
//! each: how long old numbers stay is [`crate::usage_result_policy`], and what
//! the screen says is [`crate::usage_status_copy`].

use i18n::Message;
use std::{num::NonZeroU64, time::Duration};

use chrono::{DateTime, Utc};
use gpui::SharedString;

use crate::{Balance, UsageWindow, usage_outside_text, usage_resets::Resets};

/// One successful read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub windows: Vec<UsageWindow>,
    /// The plan's name as the provider writes it, where it says one.
    pub plan: Option<SharedString>,
    pub balance: Option<Balance>,
    /// The resets the account holds, where the read asked and was told.
    pub resets: Option<Resets>,
    /// Whose it is, for an agent whose account can change under the reading.
    pub account: Option<AccountKey>,
}

/// Tells one account from another without naming it: a hash of each thing its
/// sign-in says of it, the most telling first. The start of each hash is enough,
/// and a [`Failure`] is handed around by value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountKey([Option<NonZeroU64>; 3]);

impl From<[u8; 32]> for AccountKey {
    fn from(hash: [u8; 32]) -> Self {
        Self::by([Some(hash), None, None])
    }
}

impl AccountKey {
    pub(crate) fn by(hashes: [Option<[u8; 32]>; 3]) -> Self {
        Self(hashes.map(|hash| {
            let start = *hash?.first_chunk()?;
            NonZeroU64::new(u64::from_le_bytes(start))
        }))
    }

    /// The most telling thing the sign-in said, which outlasts the others.
    pub(crate) fn most_telling(&self) -> Option<u64> {
        self.0.iter().find_map(|hash| hash.map(NonZeroU64::get))
    }

    /// By the first thing both say: a sign-in can leave out at one read what it
    /// said at another.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(&other.0)
            .find_map(|(ours, theirs)| Some((*ours)? == (*theirs)?))
            .unwrap_or(false)
    }
}

/// Codex's pay-as-you-go credits: a count, not money.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credits {
    /// The digits the server sent, `None` where it sent none.
    pub balance: Option<SharedString>,
    pub unlimited: bool,
}

impl From<Vec<UsageWindow>> for Reading {
    fn from(windows: Vec<UsageWindow>) -> Self {
        Self {
            windows,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    Network,
    Server,
    RateLimited,
    /// The token lapsed or was refused, and the sign-in may still be good.
    StaleToken,
    MissingScope,
    MissingCredentials,
    KeychainUnavailable,
    UsageUnavailable,
    CliUnavailable,
    NoSubscription,
    /// The sign-in is where the user has not yet allowed Zode to look.
    NeedsPermission,
    /// Only the agent's own CLI can renew the sign-in, and will when it runs.
    DelegatedRefresh,
    /// The read is put off, not refused.
    Deferred,
    Parse,
    Unknown,
}

/// Why a read gave no numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    /// The provider's own words: fixed text or an HTTP status, never a token.
    pub message: Box<Message>,
    /// The earliest time worth asking again, when the server named one.
    pub retry_at: Option<DateTime<Utc>>,
    /// The agent bills an API key, which has no plan quota.
    pub api_key_billing: bool,
    /// The remote machine that was asked, `None` for this one.
    pub host: Option<SharedString>,
    /// The plan of an account that answered and has no numbers to give.
    pub plan: Option<SharedString>,
    /// Nothing is to be had, which Orca calls `unavailable`, rather than an
    /// attempt that failed and may go better next time.
    pub unavailable: bool,
    /// Who was asked, as [`Reading::account`].
    pub account: Option<AccountKey>,
    /// There is a sign-in file that cannot be made out now, as while its CLI
    /// writes it, so nothing is said of who is signed in.
    pub(crate) sign_in_unread: bool,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<Message>) -> Self {
        let message = message.into();
        Self {
            kind,
            message: Box::new(Message::new(
                usage_outside_text::message(message.to_string().into()).into(),
                usage_outside_text::message(message.shown().to_string().into()).into(),
            )),
            retry_at: None,
            api_key_billing: false,
            host: None,
            plan: None,
            unavailable: false,
            account: None,
            sign_in_unread: false,
        }
    }

    pub(crate) fn of_unread_sign_in(mut self) -> Self {
        self.sign_in_unread = true;
        self
    }

    pub(crate) fn of_account(mut self, account: AccountKey) -> Self {
        self.account = Some(account);
        self
    }

    /// With the wait the server asked for, counted from `now`.
    pub fn retry_after(mut self, wait: Option<Duration>, now: DateTime<Utc>) -> Self {
        self.retry_at = wait
            .and_then(|wait| chrono::Duration::from_std(wait).ok())
            .and_then(|wait| now.checked_add_signed(wait));
        self
    }

    /// Which of two failures of one read to report: a wait the server asked
    /// for is not lost to what another request answers.
    pub(crate) fn keeping_wait(self, held: Option<Self>) -> Self {
        match held {
            Some(held)
                if held.kind == FailureKind::RateLimited
                    && self.kind != FailureKind::RateLimited =>
            {
                held
            }
            _ => self,
        }
    }

    pub fn on_plan(mut self, plan: Option<SharedString>) -> Self {
        self.plan = plan.map(usage_outside_text::name);
        self
    }

    pub fn unavailable(mut self) -> Self {
        self.unavailable = true;
        self
    }

    pub fn billed_by_api_key(mut self) -> Self {
        self.api_key_billing = true;
        self
    }

    pub fn on_host(mut self, host: Option<&str>) -> Self {
        self.host = host.map(|host| host.to_string().into());
        self
    }
}

#[cfg(test)]
impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::new(FailureKind::Unknown, message.to_string())
    }
}
