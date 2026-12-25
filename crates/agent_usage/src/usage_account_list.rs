//! The saved accounts under an agent's card, as data: which is in use, which
//! need signing in, and what each has used. Ported from Orca's
//! `AccountSwitchList.tsx`, `ClaudeSwitcherForOwner.tsx` and
//! `CodexSwitcherMenu.tsx` (MIT).

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use gpui::SharedString;
use settings::{AgentUsageDisplay, AgentUsagePercent};

use crate::{
    FailureKind,
    inactive_accounts::{Listed, Listing},
    usage_account_gauge::{AccountUsage, Gauge, gauge, needs_sign_in},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    Listed,
    /// Claude's, which need signing in.
    SignedOut,
    /// Codex's, which give no reading until signed in again.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccountRow {
    /// `None` for the CLI's own sign-in.
    pub(crate) id: Option<String>,
    pub(crate) label: SharedString,
    pub(crate) detail: Option<SharedString>,
    pub(crate) active: bool,
    pub(crate) group: Group,
    pub(crate) sign_in: bool,
    pub(crate) gauge: Option<Gauge>,
    /// Its figures are being read again.
    pub(crate) refreshing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccountList {
    /// The only account is the one the card above names.
    AddAnother,
    Rows(Vec<AccountRow>),
}

#[derive(Clone, Copy)]
pub(crate) struct ListOptions {
    pub(crate) display: AgentUsageDisplay,
    pub(crate) percent: AgentUsagePercent,
    pub(crate) now: DateTime<Utc>,
}

/// The rows of `listing`, in its order with those that need signing in last.
pub(crate) fn account_list(
    provider: Provider,
    listing: &Listing,
    usage: impl Fn(Option<&str>) -> AccountUsage,
    options: ListOptions,
) -> AccountList {
    let mut lapsed = false;
    let mut rows: Vec<AccountRow> = listing
        .accounts
        .iter()
        .map(|account| {
            let usage = usage(account.id.as_deref());
            let active = account.id == listing.selected;
            lapsed |= active && needs_sign_in(&usage);
            let group = group(provider, account, &usage, active);
            let gauge = (group == Group::Listed)
                .then(|| gauge(&usage, options.display, options.percent, options.now));
            let refreshing =
                usage.reading && matches!(gauge, Some(Gauge::Stacked(_) | Gauge::Single { .. }));
            AccountRow {
                id: account.id.clone(),
                label: account.label.clone(),
                detail: account
                    .identity
                    .as_ref()
                    .filter(|identity| identity.as_str() != account.label.as_ref())
                    .map(|identity| identity.clone().into()),
                active,
                group,
                sign_in: group != Group::Listed,
                gauge,
                refreshing,
            }
        })
        .collect();
    // The card above already names the only account there is.
    if !lapsed && rows.len() == 1 && rows.iter().all(|row| row.active) {
        return AccountList::AddAnother;
    }
    rows.sort_by_key(|row| row.group != Group::Listed);
    AccountList::Rows(rows)
}

/// Where a row stands. Only a saved account that is not in use is set apart.
fn group(provider: Provider, account: &Listed, usage: &AccountUsage, active: bool) -> Group {
    if account.id.is_none() || active {
        return Group::Listed;
    }
    match provider {
        // Who it is may not be on disk, which a reading outweighs.
        Provider::Claude
            if needs_sign_in(usage)
                || (account.identity.is_none()
                    && usage.source.windows.is_empty()
                    && usage.source.fetched_at.is_none()) =>
        {
            Group::SignedOut
        }
        // A login with no usage to read is settled, and no failed one; nor is
        // one that waits for Codex to renew it. Reading it again moves nothing.
        Provider::Codex
            if usage.source.windows.is_empty()
                && usage.source.failure.as_ref().is_some_and(|failure| {
                    !failure.unavailable && failure.kind != FailureKind::DelegatedRefresh
                }) =>
        {
            Group::Unavailable
        }
        Provider::Claude | Provider::Codex => Group::Listed,
    }
}

#[cfg(test)]
#[path = "usage_account_list_tests.rs"]
mod tests;
