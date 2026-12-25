//! Which accounts the list under an agent's card names, and how each stands,
//! from Orca's `ClaudeSwitcherForOwner.tsx` and `CodexSwitcherMenu.tsx`.

use agent_toolkit::accounts::Provider;
use chrono::Utc;
use project::{AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX};
use settings::{AgentUsageDisplay, AgentUsagePercent};

use super::*;
use crate::{Failure, FailureKind, SourceState, inactive_accounts::Listed};

fn listed(id: Option<&str>, label: &str, identity: Option<&str>) -> Listed {
    Listed {
        who: None,
        id: id.map(str::to_string),
        label: label.to_string().into(),
        identity: identity.map(str::to_string),
        home: std::path::PathBuf::from(id.unwrap_or("own")),
    }
}

fn listing(accounts: Vec<Listed>, selected: Option<&str>) -> Listing {
    Listing {
        accounts,
        selected: selected.map(str::to_string),
    }
}

fn nothing_known(_: Option<&str>) -> AccountUsage {
    AccountUsage {
        source: SourceState::new(AgentId::new(CLAUDE.to_string())),
        reading: false,
    }
}

fn failed_with(kind: FailureKind) -> AccountUsage {
    let mut usage = nothing_known(None);
    usage.source.failure = Some(Failure::new(kind, "made up"));
    usage
}

fn codex_failed_with(kind: FailureKind) -> AccountUsage {
    let mut usage = failed_with(kind);
    usage.source.agent = AgentId::new(CODEX.to_string());
    usage
}

fn options() -> ListOptions {
    ListOptions {
        display: AgentUsageDisplay::Compact,
        percent: AgentUsagePercent::Used,
        now: Utc::now(),
    }
}

fn rows(list: AccountList) -> Vec<AccountRow> {
    match list {
        AccountList::Rows(rows) => rows,
        other => panic!("rows, not {other:?}"),
    }
}

fn names(rows: &[AccountRow]) -> Vec<(&str, Group, bool)> {
    rows.iter()
        .map(|row| (row.label.as_ref(), row.group, row.active))
        .collect()
}

#[test]
fn a_single_account_offers_another_and_no_list() {
    let only = listing(vec![listed(None, "System default", None)], None);
    let list = account_list(Provider::Claude, &only, nothing_known, options());
    assert_eq!(list, AccountList::AddAnother);
}

#[test]
fn the_account_in_use_is_marked_and_each_names_who_it_is() {
    let two = listing(
        vec![
            listed(None, "System default", Some("me@made-up.example")),
            listed(
                Some("w"),
                "work@made-up.example",
                Some("work@made-up.example"),
            ),
        ],
        Some("w"),
    );
    let rows = rows(account_list(
        Provider::Claude,
        &two,
        nothing_known,
        options(),
    ));
    assert_eq!(
        names(&rows),
        [
            ("System default", Group::Listed, false),
            ("work@made-up.example", Group::Listed, true)
        ]
    );
    assert_eq!(rows[0].detail, Some("me@made-up.example".into()));
    // Said once.
    assert_eq!(rows[1].detail, None);
    assert!(rows.iter().all(|row| row.gauge.is_some() && !row.sign_in));
}

#[test]
fn claude_accounts_that_need_signing_in_go_last_under_signed_out() {
    let three = listing(
        vec![
            listed(None, "System default", None),
            listed(Some("new"), "new", None),
            listed(Some("lapsed"), "lapsed", Some("l@made-up.example")),
            listed(Some("good"), "good", Some("g@made-up.example")),
        ],
        None,
    );
    let usage = |id: Option<&str>| match id {
        Some("lapsed") => failed_with(FailureKind::MissingCredentials),
        _ => nothing_known(id),
    };
    let rows = rows(account_list(Provider::Claude, &three, usage, options()));
    assert_eq!(
        names(&rows),
        [
            // The CLI's own sign-in is never grouped.
            ("System default", Group::Listed, true),
            ("good", Group::Listed, false),
            ("new", Group::SignedOut, false),
            ("lapsed", Group::SignedOut, false),
        ]
    );
    for row in &rows[2..] {
        assert!(row.sign_in && row.gauge.is_none(), "{}", row.label);
    }
}

#[test]
fn codex_accounts_that_give_nothing_go_under_usage_unavailable() {
    let three = listing(
        vec![
            listed(None, "System default", None),
            // An API-key login names nobody and is no failed one.
            listed(Some("key"), "key", None),
            listed(Some("lapsed"), "lapsed", None),
        ],
        None,
    );
    let usage = |id: Option<&str>| match id {
        Some("lapsed") => codex_failed_with(FailureKind::StaleToken),
        Some("key") => {
            let mut settled = codex_failed_with(FailureKind::UsageUnavailable);
            if let Some(failure) = &mut settled.source.failure {
                failure.unavailable = true;
            }
            settled
        }
        _ => nothing_known(id),
    };
    let rows = rows(account_list(Provider::Codex, &three, usage, options()));
    assert_eq!(
        names(&rows),
        [
            ("System default", Group::Listed, true),
            ("key", Group::Listed, false),
            ("lapsed", Group::Unavailable, false),
        ]
    );
    assert!(rows[2].sign_in && rows[2].gauge.is_none());
}

/// A spent sign-in is listed even when it is the only account.
#[test]
fn a_lapsed_account_in_use_keeps_its_row() {
    let only = listing(vec![listed(None, "System default", None)], None);
    let usage = |_: Option<&str>| codex_failed_with(FailureKind::StaleToken);
    let list = account_list(Provider::Codex, &only, usage, options());
    assert_eq!(rows(list).len(), 1);
}

/// Who it is may not be on disk, which says nothing against a reading.
#[test]
fn a_claude_account_that_names_nobody_keeps_its_reading() {
    let two = listing(
        vec![
            listed(None, "System default", None),
            listed(Some("read"), "read", None),
        ],
        None,
    );
    let usage = |id: Option<&str>| {
        let mut usage = nothing_known(id);
        if id == Some("read") {
            usage.source.fetched_at = Some(Utc::now());
        }
        usage
    };
    let rows = rows(account_list(Provider::Claude, &two, usage, options()));
    assert_eq!(rows[1].group, Group::Listed);
    assert!(rows[1].gauge.is_some() && !rows[1].sign_in);
}

#[test]
fn a_failed_codex_row_stays_put_while_it_is_read_again() {
    let two = listing(
        vec![
            listed(None, "System default", None),
            listed(Some("lapsed"), "lapsed", None),
        ],
        None,
    );
    let usage = |id: Option<&str>| {
        let mut usage = codex_failed_with(FailureKind::Server);
        usage.reading = id.is_some();
        usage
    };
    let rows = rows(account_list(Provider::Codex, &two, usage, options()));
    assert_eq!(rows[1].group, Group::Unavailable);
}

/// Codex renews that token the next time it runs, so nothing is to be done.
#[test]
fn a_codex_account_waiting_for_codex_stays_listed() {
    let two = listing(
        vec![
            listed(None, "System default", None),
            listed(Some("lapsed"), "lapsed", None),
        ],
        None,
    );
    let usage = |_: Option<&str>| codex_failed_with(FailureKind::DelegatedRefresh);
    let rows = rows(account_list(Provider::Codex, &two, usage, options()));
    assert_eq!(rows[1].group, Group::Listed);
    assert_eq!(
        rows[1].gauge,
        Some(Gauge::Text("Updates when Codex runs".into()))
    );
}

#[test]
fn figures_read_again_are_marked_and_a_first_read_is_not() {
    let two = listing(
        vec![
            listed(None, "System default", None),
            listed(Some("new"), "new", Some("n@made-up.example")),
        ],
        None,
    );
    let usage = |id: Option<&str>| {
        let mut usage = nothing_known(id);
        usage.reading = true;
        if id.is_none() {
            usage.source.windows = vec![crate::UsageWindow {
                percent: 10,
                resets_at: None,
                label: None,
                kind: crate::WindowKind::Session,
                short_of_full: false,
            }];
        }
        usage
    };
    let rows = rows(account_list(Provider::Claude, &two, usage, options()));
    assert!(rows[0].refreshing);
    assert!(!rows[1].refreshing, "it says that it is reading");
}
