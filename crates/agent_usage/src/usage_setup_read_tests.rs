//! The bar's look at which agents are set up, and the wake it keeps.

use agent_toolkit::accounts::{Accounts, Provider};
use chrono::{TimeDelta, Utc};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use project::AgentId;

use crate::{
    AgentUsageIndicator,
    status_bar_items::TOGGLEABLE_ITEMS,
    still_waits,
    tests::{init_detailed, set_status_bar},
    usage_empty_state::SetupFiles,
    usage_store::AgentUsageStore,
};

fn indicator(cx: &mut TestAppContext) -> (Entity<AgentUsageIndicator>, &mut VisualTestContext) {
    init_detailed(cx);
    // So that nothing of this machine's is read by the store.
    set_status_bar(cx, |status_bar| {
        for item in TOGGLEABLE_ITEMS {
            (item.write)(status_bar, false);
        }
    });
    let store = cx.new(|_| AgentUsageStore::test_new());
    cx.add_window_view(move |window, cx| AgentUsageIndicator::with_store(store, window, cx))
}

/// The files of a machine with an account of `provider` saved.
fn with_account(directory: &std::path::Path, provider: Provider) -> SetupFiles {
    let accounts_file = directory.join(format!("{provider:?}.json"));
    let mut accounts = Accounts::default();
    accounts.add(provider, "work");
    agent_toolkit::store::save(&accounts_file, &accounts).expect("the file is written");
    SetupFiles {
        accounts: accounts_file,
        claude_home: directory.join("claude"),
        codex_home: directory.join("codex"),
    }
}

/// A read asked for later is the one kept, however the two come back.
#[gpui::test(iterations = 40)]
fn an_older_read_of_the_accounts_does_not_land_after_a_newer_one(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("a temp folder");
    let older = with_account(directory.path(), Provider::Codex);
    let newer = with_account(directory.path(), Provider::Claude);
    let (indicator, cx) = indicator(cx);
    indicator.update(cx, |indicator, cx| {
        indicator.setup_files = Some(older);
        indicator.load_saved_accounts(cx);
        indicator.setup_files = Some(newer);
        indicator.load_saved_accounts(cx);
    });
    cx.run_until_parked();
    indicator.read_with(cx, |indicator, _| {
        assert_eq!(
            indicator.saved_accounts,
            [AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string())]
        );
    });
}

#[gpui::test]
fn a_corrupt_accounts_file_is_reported_once(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("a temp folder");
    let files = with_account(directory.path(), Provider::Claude);
    std::fs::write(&files.accounts, "{ not json").expect("a file");
    let (indicator, cx) = indicator(cx);
    for _ in 0..3 {
        indicator.update(cx, |indicator, cx| {
            indicator.setup_files = Some(files.clone());
            indicator.load_saved_accounts(cx);
        });
        cx.run_until_parked();
    }
    indicator.read_with(cx, |indicator, _| {
        assert_eq!(indicator.saved_failures_logged, 1);
    });
}

/// A timer that slept through a suspend is past its instant by the wall clock.
#[test]
fn a_wake_whose_instant_has_passed_no_longer_serves() {
    let now = Utc::now();
    let at = now + TimeDelta::milliseconds(100);
    assert!(still_waits(at, at, now));
    assert!(!still_waits(now - TimeDelta::milliseconds(500), at, now));
}

/// The store speaks up many times a read, in every window.
#[gpui::test]
fn the_accounts_are_looked_at_after_a_read_and_not_at_every_word(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("a temp folder");
    let files = with_account(directory.path(), Provider::Claude);
    let (indicator, cx) = indicator(cx);
    indicator.update(cx, |indicator, _| {
        indicator.setup_files = Some(files);
        indicator.setup_read = None;
    });
    let store = indicator.read_with(cx, |indicator, _| indicator.store.clone());
    let looked = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        indicator.update(cx, |indicator, _| indicator.setup_read.take().is_some())
    };

    store.update(cx, |_, cx| cx.notify());
    assert!(!looked(cx), "nothing about an account has changed");

    store.update(cx, |store, cx| store.finish_read(cx));
    assert!(looked(cx), "a read has ended");
    store.update(cx, |_, cx| cx.notify());
    assert!(!looked(cx), "once a read");

    store.update(cx, |store, cx| {
        store.read_switched_account(Provider::Codex, cx)
    });
    assert!(looked(cx), "another account is in use");
}
