//! What keeps a retry from using a second reset: the key a reset was asked for
//! with, written down before the request leaves and used again until the
//! provider has said how that one ended. It outlives a restart, and every Zode
//! of this user goes by the same file.
//!
//! It holds no token and names nobody: an account is the hash the saved numbers
//! go by. Orca keeps such a ledger for its own Codex accounts alone
//! (`codex-reset-credit-ledger.ts`); here it is for every reset.

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use agent_toolkit::{accounts::Provider, store};
use anyhow::{Result, anyhow, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    claude_resets::{Kind, OpenGrant, Standing},
    usage_sign_in::{self, SignIn},
};

const VERSION: u32 = 1;
const FILE: &str = "agent_usage_resets.json";
/// Hashed like an account, so that the ledger can tell whether the key that
/// tells accounts apart is the one its attempts were written under.
const KEY_CHECK: &str = "the key of the note of resets";
/// Numbers read sooner than this after a reset may still be those before it.
const SETTLING: TimeDelta = TimeDelta::seconds(60);
/// The longest limit a reset lifts is a week, and a day of slack. An attempt
/// older than this is about a limit that has refilled by itself since.
const HELD_TO: TimeDelta = TimeDelta::days(8);

/// One reset that was asked for and not heard of since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Attempt {
    provider: Provider,
    who: String,
    /// The provider takes two requests with one key for one reset.
    pub(crate) key: String,
    /// Which of Claude's grants it is.
    pub(crate) grant: Option<String>,
    /// What that grant gives back, so that a reset of the same kind is taken
    /// for this one once the grant is gone.
    #[serde(default)]
    pub(crate) kind: Option<Kind>,
    /// The windows alone tell when the limit it was for is lifted. An attempt
    /// that does not say waits for the server's own list.
    #[serde(default)]
    pub(crate) shown_full: bool,
    /// When it was last asked for.
    at: DateTime<Utc>,
    /// It was asked for before, so that it may already have been used.
    #[serde(skip)]
    pub(crate) resumed: bool,
}

/// The last reset an account is known to have used.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Used {
    provider: Provider,
    who: String,
    at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize)]
struct Contents {
    version: u32,
    #[serde(default)]
    key_check: Option<String>,
    attempts: Vec<Attempt>,
    used: Vec<Used>,
}

impl Default for Contents {
    fn default() -> Self {
        Self {
            version: VERSION,
            key_check: None,
            attempts: Vec::new(),
            used: Vec::new(),
        }
    }
}

/// Where the ledger is.
#[derive(Clone)]
pub(crate) struct Ledger {
    file: PathBuf,
    /// The saved numbers, beside which the key is.
    numbers: PathBuf,
}

/// The ledger while this process alone may ask for a reset.
pub(crate) struct Held {
    file: PathBuf,
    numbers: PathBuf,
    _locked: File,
}

pub(crate) enum Begun {
    Ask(Attempt),
    /// The offer was read before the last reset showed in the numbers.
    OfferIsOld,
    /// Another kind of reset was asked for, with this grant, and may be used yet.
    AnotherIsOpen(OpenGrant),
}

/// What became of the open attempt of an account whose numbers were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Looked {
    Closed,
    StillOpen,
    /// There is none: the next reset is one of its own.
    NoneOpen,
    /// Another process is at it.
    Busy,
}

/// What a person said yes to.
#[derive(Default)]
pub(crate) struct Wanted<'a> {
    /// Which of Claude's grants.
    pub(crate) grant: Option<&'a str>,
    /// The person was asked about a reset of this kind, not about one grant.
    pub(crate) kind: Option<Kind>,
    pub(crate) shown_full: bool,
    /// What was spent and held when it was offered.
    pub(crate) standing: Standing,
}

impl Ledger {
    /// The one that goes with the saved numbers in `numbers`.
    pub(crate) fn beside(numbers: &Path) -> Self {
        Self {
            file: numbers.with_file_name(FILE),
            numbers: numbers.to_path_buf(),
        }
    }

    /// `None` while another process is asking for a reset. Held over the whole
    /// request, so it is not the lock of the saved numbers. Blocking.
    pub(crate) fn hold(&self) -> Result<Option<Held>> {
        Ok(
            store::try_lock(&self.file.with_extension("lock"))?.map(|locked| Held {
                file: self.file.clone(),
                numbers: self.numbers.clone(),
                _locked: locked,
            }),
        )
    }

    /// Closes the attempt of `sign_in` where numbers read at `read_at`, long
    /// enough after it, show by `shows_over` that nothing more is to be heard
    /// of it. Blocking.
    pub(crate) fn close_shown_over(
        &self,
        provider: Provider,
        sign_in: &SignIn,
        read_at: DateTime<Utc>,
        shows_over: impl Fn(&Attempt) -> bool,
    ) -> Result<Looked> {
        let Some(who) = sign_in.person() else {
            return Ok(Looked::NoneOpen);
        };
        let is_theirs = |attempt: &Attempt| attempt.provider == provider && attempt.who == who;
        // Looked at without the lock first: most reads find nothing open.
        if !load(&self.file)?.attempts.iter().any(is_theirs) {
            return Ok(Looked::NoneOpen);
        }
        let Some(held) = self.hold()? else {
            return Ok(Looked::Busy);
        };
        let mut contents = held.load()?;
        let Some(index) = contents.attempts.iter().position(is_theirs) else {
            return Ok(Looked::NoneOpen);
        };
        let attempt = &mut contents.attempts[index];
        let looked = if attempt.at > read_at {
            // The clock was set back: the wait is counted from now.
            attempt.at = read_at;
            Looked::StillOpen
        } else if read_at - attempt.at >= SETTLING && shows_over(attempt) {
            contents.attempts.remove(index);
            Looked::Closed
        } else {
            return Ok(Looked::StillOpen);
        };
        store::save(&held.file, &contents)?;
        Ok(looked)
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> &Path {
        &self.file
    }
}

impl Held {
    /// A ledger that cannot be made sense of is an error: what it says of a
    /// reset under way must not be lost.
    fn load(&self) -> Result<Contents> {
        let contents = load(&self.file)?;
        ensure!(
            contents.version == VERSION,
            "the note of resets is of another version"
        );
        Ok(contents)
    }

    /// The attempt to ask with for what `sign_in` wants, offered from numbers
    /// read at `offered_at`: the one still open, or a new one, written down
    /// before this returns. An open one is not replaced while the limit it was
    /// for may stand, though its grant has fewer uses or is gone: that it was
    /// used is not known before the provider says so.
    pub(crate) fn begin(
        &self,
        provider: Provider,
        sign_in: &SignIn,
        wanted: Wanted,
        offered_at: DateTime<Utc>,
    ) -> Result<Begun> {
        let Some(who) = sign_in.person() else {
            anyhow::bail!("it cannot be told who is signed in");
        };
        let mut contents = self.load()?;
        let now = Utc::now();
        // Before the key is looked at: under another one an attempt is never
        // closed, and would block every reset from then on.
        contents
            .attempts
            .retain(|attempt| now - attempt.at < HELD_TO);
        let key_check = usage_sign_in::hashed(KEY_CHECK, &self.numbers);
        if contents.key_check != key_check {
            // Under another key the same person goes by another name, and the
            // open attempt would not be found.
            ensure!(
                contents.attempts.is_empty() || contents.key_check.is_none(),
                "{FILE} has a reset open under another key than the one there is now"
            );
            contents.key_check = key_check;
        }
        // A time ahead of the clock, which was set back, is no wait.
        let too_soon = |at: DateTime<Utc>| at <= now && offered_at < at + SETTLING;
        let open = contents
            .attempts
            .iter()
            .position(|attempt| attempt.provider == provider && attempt.who == who);
        if let Some(index) = open {
            let open = &mut contents.attempts[index];
            let needed = open
                .grant
                .as_deref()
                .is_none_or(|grant| wanted.standing.may_need(grant, open.kind));
            if needed {
                // Never the other one: it is not what the person was asked about.
                if let Some(grant) = &open.grant
                    && Some(grant.as_str()) != wanted.grant
                    && (open.kind.is_none() || open.kind != wanted.kind)
                {
                    return Ok(Begun::AnotherIsOpen(OpenGrant {
                        id: grant.clone(),
                        kind: open.kind,
                    }));
                }
                open.at = now;
                let attempt = Attempt {
                    resumed: true,
                    ..open.clone()
                };
                store::save(&self.file, &contents)?;
                return Ok(Begun::Ask(attempt));
            }
            if too_soon(open.at) {
                return Ok(Begun::OfferIsOld);
            }
            // Its limit is lifted, and another one stands.
            contents.attempts.remove(index);
        }
        if contents
            .used
            .iter()
            .any(|used| used.provider == provider && used.who == who && too_soon(used.at))
        {
            return Ok(Begun::OfferIsOld);
        }
        let attempt = Attempt {
            provider,
            who: who.to_string(),
            key: uuid::Uuid::new_v4().to_string(),
            grant: wanted.grant.map(str::to_string),
            kind: wanted.kind,
            shown_full: wanted.shown_full,
            at: now,
            resumed: false,
        };
        contents.attempts.push(attempt.clone());
        store::save(&self.file, &contents)?;
        Ok(Begun::Ask(attempt))
    }

    /// Forgets `attempt`, which is over. `used_at` where it used a reset.
    pub(crate) fn close(&self, attempt: &Attempt, used_at: Option<DateTime<Utc>>) -> Result<()> {
        let mut contents = self.load()?;
        contents.attempts.retain(|open| open.key != attempt.key);
        if let Some(at) = used_at {
            contents
                .used
                .retain(|used| (used.provider, &used.who) != (attempt.provider, &attempt.who));
            contents.used.push(Used {
                provider: attempt.provider,
                who: attempt.who.clone(),
                at,
            });
        }
        store::save(&self.file, &contents)
    }
}

/// The ledger's own words name the file and no folder above it, which has the
/// user's name in it.
fn load(file: &Path) -> Result<Contents> {
    store::load(file).map_err(|error| anyhow!("{FILE} is not readable: {}", error.root_cause()))
}

#[cfg(test)]
#[path = "reset_ledger_tests.rs"]
mod tests;
