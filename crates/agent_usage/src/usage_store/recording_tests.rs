//! What reaches the history of readings, over a temp user's made-up files.

use std::{path::Path, time::Duration};

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::{AppContext as _, Entity, TestAppContext};

use super::*;
use crate::{
    Failure, FailureKind, Outcome, UsageWindow, WindowKind,
    usage_cache::UsageCache,
    usage_cache_tests::Machine,
    usage_parts::Part,
    usage_readings::{ReadingPoint, Series},
    usage_readings_store::{ReadingLog, ReadingsFile, Unwritten},
    usage_store::{AgentUsageStore, GlobalAgentUsageStore, LocalAgent},
};

fn attach_history(store: &Entity<AgentUsageStore>, numbers: &Path, cx: &mut TestAppContext) {
    let file = ReadingsFile::beside(numbers);
    let log = cx.new(|cx| ReadingLog::new(file, cx));
    store.update(cx, |store, _| store.history = Some(log));
}

fn store(cache: &UsageCache, cx: &mut TestAppContext) -> Entity<AgentUsageStore> {
    // The key that hashes the names is made on a real file.
    cx.executor().allow_parking();
    crate::usage_store::tests::init_settings(cx);
    let store = cx.new(|cx| {
        let mut store = AgentUsageStore::test_with_cache(cache.clone());
        store.follow_test_clock(cx);
        store
    });
    attach_history(&store, &cache.file, cx);
    store
}

/// Lets the five minutes between writes pass.
fn written(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(300));
    cx.run_until_parked();
}

fn kept(numbers: &Path) -> Vec<(String, Series)> {
    ReadingsFile::beside(numbers)
        .read(&Unwritten::default(), Utc::now().timestamp())
        .into_iter()
        .collect()
}

fn contents(numbers: &Path) -> String {
    std::fs::read_to_string(ReadingsFile::beside(numbers).file).unwrap_or_default()
}

fn percents(series: &Series) -> Vec<u8> {
    series.points.iter().map(|point| point.1).collect()
}

fn soon() -> DateTime<Utc> {
    Utc::now() + TimeDelta::hours(3)
}

fn session(percent: u8, resets_at: DateTime<Utc>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: Some(resets_at),
        label: None,
        kind: WindowKind::Session,
        short_of_full: false,
    }
}

fn good(window: UsageWindow) -> Outcome {
    Outcome::Windows(vec![window].into())
}

fn claude(outcome: Outcome, home: Option<&Path>, cache: &UsageCache) -> Part {
    Part::Claude {
        outcome,
        answer: None,
        sign_in: Some(cache.sign_in(Provider::Claude, home)),
        home: Some(home.map(Path::to_path_buf)),
    }
}

fn read(store: &Entity<AgentUsageStore>, part: Part, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| {
        store.apply_parts(futures::stream::iter([part]), cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
fn two_good_reads_an_hour_apart_are_two_points(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    // Started behind, so that the hour passed is not ahead of the real clock,
    // which the file is kept by.
    store.update(cx, |store, cx| {
        let started = Utc::now() - TimeDelta::hours(2);
        store.clock = Some((started, cx.background_executor().now()));
    });
    let resets = Utc::now() + TimeDelta::hours(5);
    read(
        &store,
        claude(good(session(40, resets)), None, &machine.cache),
        cx,
    );
    cx.executor().advance_clock(Duration::from_secs(3600));
    read(
        &store,
        claude(good(session(41, resets)), None, &machine.cache),
        cx,
    );
    written(cx);
    let kept = kept(&machine.cache.file);
    let [(name, series)] = kept.as_slice() else {
        panic!("one series, not {kept:?}");
    };
    assert!(name.starts_with("local|claude-acp|"), "{name}");
    assert!(name.ends_with("|session"), "{name}");
    assert_eq!(series.tag, "5h");
    assert_eq!(percents(series), [40, 41]);
    let [first, second] = series.points.as_slice() else {
        panic!("two points, not {series:?}");
    };
    assert_eq!(second.0 - first.0, 3600, "seconds, an hour apart");
    assert_eq!(first.2, Some(resets.timestamp()));
}

#[gpui::test]
fn a_read_that_failed_or_is_nobody_s_is_not_recorded(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    let good_read = claude(good(session(40, soon())), None, &machine.cache);
    read(&store, good_read, cx);
    written(cx);
    for outcome in [
        Outcome::Keep(Failure::new(FailureKind::Network, "no network")),
        Outcome::Clear(Failure::new(FailureKind::MissingCredentials, "signed out")),
        Outcome::Absent,
    ] {
        let part = claude(outcome, None, &machine.cache);
        read(&store, part, cx);
        written(cx);
    }
    // Someone else signed in while it was out, so it may be of either.
    let unnamed = Part::Claude {
        outcome: good(session(90, soon())),
        answer: None,
        sign_in: None,
        home: Some(None),
    };
    read(&store, unnamed, cx);
    written(cx);
    let kept = kept(&machine.cache.file);
    assert_eq!(kept.len(), 1);
    assert_eq!(percents(&kept[0].1), [40]);
}

#[gpui::test]
fn each_account_has_its_series_and_the_file_names_nobody(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    for part in [
        claude(good(session(1, soon())), None, &machine.cache),
        claude(
            good(session(2, soon())),
            Some(&machine.work_home),
            &machine.cache,
        ),
        Part::Codex {
            outcome: good(session(3, soon())),
            sign_in: Some(machine.cache.sign_in(Provider::Codex, None)),
            home: Some(None),
        },
    ] {
        read(&store, part, cx);
    }
    written(cx);
    assert_eq!(kept(&machine.cache.file).len(), 3);
    let contents = contents(&machine.cache.file);
    for private in [
        "alexandra",
        "example.com",
        "made-up-account-uuid",
        "made-up-access-token",
        "work",
        "home",
    ] {
        assert!(!contents.contains(private), "{private} in {contents}");
    }
}

#[gpui::test]
fn removing_an_account_removes_its_series(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(store.clone())));
    for (percent, home) in [(1, None), (2, Some(machine.work_home.as_path()))] {
        let part = claude(good(session(percent, soon())), home, &machine.cache);
        read(&store, part, cx);
    }
    written(cx);
    assert_eq!(kept(&machine.cache.file).len(), 2);
    cx.update(|cx| account_removed(Provider::Claude, machine.work_home.clone(), false, cx));
    cx.run_until_parked();
    let kept = kept(&machine.cache.file);
    assert_eq!(kept.len(), 1);
    assert_eq!(percents(&kept[0].1), [1]);
}

#[gpui::test]
fn only_removing_the_account_in_use_reads_again(cx: &mut TestAppContext) {
    for (was_in_use, reads) in [(false, 0), (true, 1)] {
        super::super::tests::init_settings(cx);
        let machine = Machine::new();
        let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
        cx.update(|cx| cx.set_global(GlobalAgentUsageStore(store.clone())));
        let home = machine.work_home.clone();
        cx.update(|cx| account_removed(Provider::Claude, home, was_in_use, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| assert_eq!(store.reads.len(), reads));
    }
}

#[gpui::test]
fn a_running_session_s_report_is_recorded(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    let resets = soon();
    read(
        &store,
        claude(good(session(40, resets)), None, &machine.cache),
        cx,
    );
    cx.executor().advance_clock(Duration::from_secs(60));
    let launched = machine.cache.sign_in(Provider::Claude, None);
    store.update(cx, |store, cx| {
        store.take_live_claude(
            std::path::Path::new("a-tab"),
            vec![session(55, resets)],
            None,
            Some(launched),
            cx,
        )
    });
    written(cx);
    let kept = kept(&machine.cache.file);
    assert_eq!(kept.len(), 1);
    assert_eq!(percents(&kept[0].1), [40, 55]);
}

#[gpui::test]
fn a_remote_host_s_numbers_are_recorded_under_the_host(cx: &mut TestAppContext) {
    let machine = Machine::new();
    cx.executor().allow_parking();
    crate::usage_store::tests::init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("box"));
    attach_history(&store, &machine.cache.file, cx);
    let part = Part::Claude {
        outcome: good(session(7, soon())),
        answer: None,
        sign_in: None,
        home: None,
    };
    read(&store, part, cx);
    written(cx);
    let kept = kept(&machine.cache.file);
    let [(name, series)] = kept.as_slice() else {
        panic!("one series, not {kept:?}");
    };
    assert!(!name.starts_with("local|"), "{name}");
    assert!(name.ends_with("|claude-acp|default|session"), "{name}");
    assert_eq!(series.host.as_deref(), Some("box"));
}

#[gpui::test]
fn an_agent_with_no_accounts_is_recorded_as_the_default_one(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    read(
        &store,
        Part::Local(LocalAgent::Cursor, good(session(12, soon()))),
        cx,
    );
    written(cx);
    let kept = kept(&machine.cache.file);
    let [(name, series)] = kept.as_slice() else {
        panic!("one series, not {kept:?}");
    };
    assert_eq!(
        name,
        &format!("local|{}|default|session", project::CURSOR_AGENT_ID)
    );
    assert_eq!(percents(series), [12]);
}

#[gpui::test]
fn the_history_is_given_with_what_each_account_is_called(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = store(&machine.cache, cx);
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(store.clone())));
    for (percent, home) in [(1, None), (2, Some(machine.work_home.as_path()))] {
        let part = claude(good(session(percent, soon())), home, &machine.cache);
        read(&store, part, cx);
    }
    read(
        &store,
        Part::Local(LocalAgent::Cursor, good(session(12, soon()))),
        cx,
    );
    // Nothing is written yet: what waits is part of the history.
    let series = cx.update(|cx| readings(cx));
    let series = cx.foreground_executor().block_test(series);
    let seen: Vec<_> = series
        .iter()
        .map(|series| {
            (
                series.agent.to_string(),
                series.account.as_ref().map(ToString::to_string),
                series.window.to_string(),
                series
                    .points
                    .iter()
                    .map(|point| point.1)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let row = |agent: &str, account: Option<&str>, percent: u8| {
        (
            agent.to_string(),
            account.map(str::to_string),
            "5h".to_string(),
            vec![percent],
        )
    };
    assert_eq!(
        seen,
        [
            row("Claude", Some("System default"), 1),
            row("Claude", Some("work"), 2),
            row("Cursor", None, 12),
        ]
    );
    assert!(matches!(series[0].points.as_slice(), [ReadingPoint(..)]));
}
