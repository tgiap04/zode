//! The last numbers read for Claude and Codex on this machine, kept on disk so
//! that a start has something to show while the first reads are out.
//!
//! The file names nobody: no token, email, account id or user name. An account
//! is told apart by hashes, keyed with a value kept in a file of its own.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use agent_toolkit::accounts::{self, Provider};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::SharedString;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::{
    Outcome, UsageWindow, WindowKind, account_switch, usage_parts::Part, usage_sign_in::SignIn,
};

/// An older entry says too little about today's quota to be shown.
const MAX_AGE: TimeDelta = TimeDelta::hours(24);

/// One provider's saved numbers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    #[serde(flatten)]
    sign_in: SignIn,
    windows: Vec<SavedWindow>,
    /// The plan these were read under. A balance or a spend is never saved: a
    /// figure of money from an earlier run would be taken for today's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedWindow {
    kind: SavedKind,
    percent: u8,
    /// Absent from what an earlier version saved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    short_of_full: bool,
    resets_at: Option<DateTime<Utc>>,
    label: Option<String>,
    /// Each has its own: a running session brings some up to date and not
    /// others.
    read_at: DateTime<Utc>,
}

/// The kinds Claude and Codex report.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedKind {
    Session,
    Weekly,
    SpanSeconds(u64),
    Unknown,
}

/// Saved numbers that may be shown.
pub(crate) struct Restored {
    pub(crate) provider: Provider,
    pub(crate) home: Option<PathBuf>,
    pub(crate) sign_in: SignIn,
    pub(crate) windows: Vec<UsageWindow>,
    /// When each of the windows was read.
    pub(crate) read_at: Vec<DateTime<Utc>>,
    pub(crate) plan: Option<SharedString>,
}

impl SavedWindow {
    fn of(window: &UsageWindow, read_at: DateTime<Utc>) -> Option<Self> {
        let kind = match window.kind {
            WindowKind::Session => SavedKind::Session,
            WindowKind::Weekly => SavedKind::Weekly,
            WindowKind::Span(length) => SavedKind::SpanSeconds(length.as_secs()),
            WindowKind::Unknown => SavedKind::Unknown,
            WindowKind::Named { .. } => return None,
        };
        Some(Self {
            kind,
            percent: window.percent,
            short_of_full: window.short_of_full,
            resets_at: window.resets_at,
            label: window.label.as_ref().map(ToString::to_string),
            read_at,
        })
    }

    fn into_window(self) -> UsageWindow {
        UsageWindow {
            percent: self.percent.min(100),
            resets_at: self.resets_at,
            label: self.label.map(Into::into),
            kind: match self.kind {
                SavedKind::Session => WindowKind::Session,
                SavedKind::Weekly => WindowKind::Weekly,
                SavedKind::SpanSeconds(seconds) => {
                    WindowKind::Span(std::time::Duration::from_secs(seconds))
                }
                SavedKind::Unknown => WindowKind::Unknown,
            },
            short_of_full: self.short_of_full,
        }
    }
}

impl Entry {
    /// `windows` just read. `None` when there is nothing that could be restored
    /// later.
    pub(crate) fn new(
        sign_in: SignIn,
        windows: &[UsageWindow],
        now: DateTime<Utc>,
    ) -> Option<Self> {
        Self::aged(sign_in, windows.iter().map(|window| (window, now)), now)
    }

    /// Windows each with the time it was read, less those too old at `now` to
    /// be restored.
    pub(crate) fn aged<'a>(
        sign_in: SignIn,
        windows: impl Iterator<Item = (&'a UsageWindow, DateTime<Utc>)>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let windows: Vec<_> = windows
            .filter(|(_, read_at)| now - *read_at < MAX_AGE)
            .filter_map(|(window, read_at)| SavedWindow::of(window, read_at))
            .collect();
        if !sign_in.identifies_an_account() || windows.is_empty() {
            return None;
        }
        Some(Self {
            sign_in,
            windows,
            plan: None,
        })
    }

    /// With the plan the windows were read under.
    pub(crate) fn with_plan(mut self, plan: Option<&SharedString>) -> Self {
        self.plan = plan.map(ToString::to_string);
        self
    }
}

/// What of `entry` may be shown under `selected`, the sign-in in use at `now`,
/// with the time each window was read.
pub(crate) fn restore(
    entry: Entry,
    selected: &SignIn,
    now: DateTime<Utc>,
) -> Option<(Vec<UsageWindow>, Vec<DateTime<Utc>>)> {
    if !selected.identifies_an_account() || entry.sign_in != *selected {
        return None;
    }
    let (windows, read_at): (Vec<_>, Vec<_>) = entry
        .windows
        .into_iter()
        .filter(|window| {
            // Negative when the clock was set back, which leaves the age
            // unknown.
            let age = now - window.read_at;
            age >= TimeDelta::zero()
                && age < MAX_AGE
                && window.resets_at.is_none_or(|resets_at| resets_at > now)
        })
        .map(|window| {
            let read_at = window.read_at;
            (window.into_window(), read_at)
        })
        .unzip();
    (!windows.is_empty()).then_some((windows, read_at))
}

/// What `part` changes in the file: the provider's new entry, or `None` to
/// delete the one there.
pub(crate) fn change(part: &Part, now: DateTime<Utc>) -> Option<(Provider, Option<Entry>)> {
    let (provider, outcome, sign_in) = match part {
        Part::Claude {
            outcome, sign_in, ..
        } => (Provider::Claude, outcome, sign_in),
        Part::Codex {
            outcome, sign_in, ..
        } => (Provider::Codex, outcome, sign_in),
        Part::Local(..) => return None,
    };
    match outcome {
        Outcome::Windows(reading) => Some((
            provider,
            sign_in
                .clone()
                .and_then(|sign_in| Entry::new(sign_in, &reading.windows, now))
                .map(|entry| entry.with_plan(reading.plan.as_ref())),
        )),
        Outcome::Clear(_) => Some((provider, None)),
        // The numbers saved are still the last ones read.
        Outcome::Keep(_) | Outcome::Absent => None,
    }
}

/// The file, and what says whose numbers go into it. Everything here blocks.
#[derive(Clone)]
pub(crate) struct UsageCache {
    pub(crate) file: PathBuf,
    pub(crate) accounts_file: PathBuf,
    pub(crate) accounts_root: PathBuf,
    /// Where each CLI keeps its own sign-in.
    pub(crate) claude_home: PathBuf,
    pub(crate) codex_home: PathBuf,
}

impl UsageCache {
    pub(crate) fn of_the_user() -> Self {
        Self {
            file: paths::state_dir().join("agent_usage.json"),
            accounts_file: accounts::file(),
            accounts_root: accounts::root(),
            claude_home: Provider::Claude.default_home(),
            codex_home: Provider::Codex.default_home(),
        }
    }

    /// Everything under `directory`, for a test.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn under(directory: &Path) -> Self {
        Self {
            file: directory.join("state").join("agent_usage.json"),
            accounts_file: directory.join("accounts").join("accounts.json"),
            accounts_root: directory.join("accounts"),
            claude_home: directory.join("claude"),
            codex_home: directory.join("codex"),
        }
    }

    /// The account home new sessions use, `None` for the CLI's own sign-in.
    pub(crate) fn selected_home(&self, provider: Provider) -> Result<Option<PathBuf>> {
        account_switch::selected_home_in(provider, &self.accounts_file, &self.accounts_root)
    }

    /// Who the numbers read from `home` belong to. See [`SignIn::read`].
    pub(crate) fn sign_in(&self, provider: Provider, home: Option<&Path>) -> SignIn {
        let own_home = match provider {
            Provider::Claude => &self.claude_home,
            Provider::Codex => &self.codex_home,
        };
        SignIn::read(
            provider,
            home,
            own_home,
            &self.file.with_extension("key"),
            &self.lock_file(),
        )
    }

    /// Held over a change to the files here, which other Zode processes make
    /// too.
    fn lock_file(&self) -> PathBuf {
        self.file.with_extension("lock")
    }

    /// What can be shown from the file at `now`.
    pub(crate) fn restorable(&self, now: DateTime<Utc>) -> Vec<Restored> {
        self.load()
            .into_iter()
            .filter_map(|(provider, entry)| {
                let home = match self.selected_home(provider) {
                    Ok(home) => home,
                    Err(error) => {
                        log::warn!("agent usage: the saved numbers are not restored: {error:#}");
                        return None;
                    }
                };
                let sign_in = self.sign_in(provider, home.as_deref());
                let plan = entry.plan.clone().map(SharedString::from);
                let (windows, read_at) = restore(entry, &sign_in, now)?;
                Some(Restored {
                    provider,
                    home,
                    sign_in,
                    windows,
                    read_at,
                    plan,
                })
            })
            .collect()
    }

    /// Writes `entry` for `provider`, or deletes the one there. Blocking.
    pub(crate) fn record(&self, provider: Provider, entry: Option<Entry>) -> Result<()> {
        // The file is rewritten whole, so another process's change made between
        // the load and the save would be lost.
        let _locked = agent_toolkit::store::lock(&self.lock_file())?;
        let _exclusive = agent_toolkit::store::exclusive();
        let mut saved = self.load();
        match entry {
            Some(entry) => {
                saved.insert(provider, entry);
            }
            None => {
                if saved.remove(&provider).is_none() {
                    return Ok(());
                }
            }
        }
        agent_toolkit::store::save(&self.file, &saved)
    }

    /// A file that cannot be read holds nothing to restore, and is replaced by
    /// the next entry.
    fn load(&self) -> BTreeMap<Provider, Entry> {
        agent_toolkit::store::load(&self.file)
            .log_err()
            .unwrap_or_default()
    }
}
