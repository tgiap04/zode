//! What is known of an account that is not asked, or cannot be: the numbers
//! already held of it, as Orca ranks the accounts it keeps in memory.

use std::{collections::HashMap, path::Path};

use agent_toolkit::accounts::{Provider, Quota};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, de::IgnoredAny};
use zeroize::Zeroizing;

use crate::{usage_parts::machine_variable, usage_schedule::age_of, usage_sign_in::identity};

/// Orca's age past which numbers no longer say that an account has room.
const FRESH_FOR: TimeDelta = TimeDelta::minutes(30);

/// What was last read of an account, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) quota: Quota,
    pub(crate) at: DateTime<Utc>,
    /// The last read of the account failed, so these are from before.
    pub(crate) failed: bool,
}

impl Seen {
    /// What these numbers still say at `now`: that a window is spent, until its
    /// reset and however old they are; that there is room, only while fresh and
    /// no read of the account has failed since.
    pub(crate) fn quota_at(self, now: DateTime<Utc>) -> Option<Quota> {
        let recent = age_of(self.at, now).is_some_and(|age| age <= FRESH_FOR);
        let exhausted = self.quota.exhausted(now);
        let spent = exhausted && (recent || self.quota.resets_at.is_some());
        let room = !exhausted && recent && !self.failed;
        (spent || room).then_some(self.quota)
    }
}

/// The numbers held, each by its account, `None` for the CLI's own sign-in.
pub(crate) type SeenAccounts = HashMap<(Provider, Option<String>), Seen>;

/// The part of `.credentials.json` that says there is a token, which is not
/// kept.
#[derive(Deserialize)]
struct Credentials {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<Oauth>,
}

#[derive(Deserialize)]
struct Oauth {
    #[serde(rename = "accessToken")]
    access_token: Option<IgnoredAny>,
}

fn holds_a_token(home: &Path) -> bool {
    std::fs::read_to_string(home.join(".credentials.json"))
        .ok()
        .map(Zeroizing::new)
        .and_then(|text| serde_json::from_str::<Credentials>(&text).ok())
        .and_then(|credentials| credentials.oauth?.access_token)
        .is_some()
}

/// Whether the files under `home` show a Claude sign-in. Nothing is asked of
/// the keychain, whose prompt is not worth raising to rank an account, so on
/// macOS, where the token lives there, who is signed in stands for it.
/// Blocking.
pub(crate) fn claude_is_signed_in(home: &Path) -> bool {
    holds_a_token(home)
        || cfg!(target_os = "macos")
            && identity(
                Provider::Claude,
                home,
                machine_variable(Provider::Claude.home_variable()).as_deref(),
            )
            .is_some()
}
