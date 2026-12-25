//! What follows a read that is under way, and the store paths the pure
//! schedule does not reach.

use chrono::TimeDelta;
use futures::channel::mpsc;
use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _};

use super::tests::*;
use super::*;
use crate::{
    codex_auth::tests::{FileHost, home_with, signed_in, token},
    codex_backend::tests::Server,
    usage_schedule::{Plan, Trigger},
};

fn only(agent: Agent) -> Plan {
    Plan {
        agents: vec![agent],
        full: false,
    }
}

fn asked(store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) -> Vec<Vec<Agent>> {
    store.read_with(cx, |store, _| store.reads.clone())
}

fn settings(cx: &mut TestAppContext, change: impl FnOnce(&mut settings::StatusBarSettingsContent)) {
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                change(content.status_bar.get_or_insert_default());
            });
        });
    });
}

#[gpui::test]
fn a_read_asked_meanwhile_follows_as_what_was_asked(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    store.update(cx, |store, cx| {
        store.read(only(Agent::Codex), false, false, cx);
        store.read(only(Agent::Claude), false, true, cx);
    });
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Codex], vec![Agent::Claude]]);
}

#[gpui::test]
fn what_is_asked_meanwhile_adds_up(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    store.update(cx, |store, cx| {
        store.read(only(Agent::Codex), false, true, cx);
        store.read(only(Agent::Claude), true, false, cx);
        store.read(only(Agent::Codex), false, true, cx);
    });
    drop(parts);
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Codex, Agent::Claude]]);
}

#[gpui::test]
fn switching_codex_s_account_leaves_claude_s_request_alone(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    store.update(cx, |store, cx| {
        store.reading = vec![Agent::Claude, Agent::Codex];
        store.read_switched_account(Provider::Codex, cx);
    });
    cx.run_until_parked();
    assert!(!parts.is_closed(), "Claude's request is still out");

    answer(&parts, codex_part(windows(31), None), cx);
    store.read_with(cx, |store, _| {
        assert!(
            store.source_at(1).windows.is_empty(),
            "the answer is the account before's"
        );
    });
    answer(&parts, claude_part(windows(7), None), cx);
    drop(parts);
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Codex]]);
    store.read_with(cx, |store, _| {
        assert_eq!(store.source_at(0).windows.len(), 1);
    });
}

/// The first wake counts the regular poll from itself, so what it could not
/// read then would otherwise wait a quarter of an hour.
#[gpui::test]
fn a_first_read_held_back_by_another_still_reads_the_rest(cx: &mut TestAppContext) {
    let store = timed_store(cx);
    let cx = watched(cx);
    let (parts, answered) = mpsc::unbounded::<Part>();
    store.update(cx, |store, cx| {
        store.fetching = true;
        store.reading = vec![Agent::Codex];
        store.apply_parts(answered, cx);
        store.window_activated(cx);
    });
    wait(cx, 1);
    drop(parts);
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Claude, Agent::Codex]]);
}

#[gpui::test]
async fn a_host_let_go_during_a_read_is_not_timed_again(cx: &mut TestAppContext) {
    let project = local_project(cx).await;
    let (store, parts) = read_under_way(cx);
    store.update(cx, |store, cx| store.register(&project, cx));
    let cx = watched(cx);
    cx.update(|_, _| drop(project));
    cx.run_until_parked();

    drop(parts);
    cx.run_until_parked();

    store.read_with(cx, |store, _| {
        assert!(!store.is_fetching());
        assert!(!store.is_polling());
    });
}

/// Claude's answers name who they are of, and until the new account is read what
/// is held is still the one before's: an answer of that one matches it.
#[gpui::test]
fn an_answer_about_claude_s_account_before_is_not_the_new_one_s(cx: &mut TestAppContext) {
    let machine = crate::usage_cache_tests::Machine::new();
    let before = machine.cache.sign_in(Provider::Claude, None);
    let part = |outcome, home, sign_in| Part::Claude {
        outcome,
        answer: None,
        home,
        sign_in,
    };
    let failed = || Outcome::Keep(Failure::new(FailureKind::Network, "of the one before"));
    for (case, late) in [
        (
            "numbers",
            part(windows(100), Some(None), Some(before.clone())),
        ),
        (
            "a failure",
            part(failed(), Some(None), Some(before.clone())),
        ),
        ("no home", part(windows(100), None, None)),
        ("a failure with no home", part(failed(), None, None)),
    ] {
        let (store, parts) = read_under_way(cx);
        store.update(cx, |store, cx| {
            store.signed_in[0] = Some(before.clone());
            let now = store.now(cx);
            store.sources[0].apply(windows(100), now);
            store.reading = vec![Agent::Claude, Agent::Codex];
            store.read_switched_account(Provider::Claude, cx);
        });
        let shown = |cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                let source = store.source_at(0);
                (
                    source.windows.clone(),
                    source.failure.clone(),
                    store.pace(0),
                )
            })
        };
        let unread = shown(cx);
        answer(&parts, late, cx);
        assert!(!parts.is_closed(), "Codex is still to answer");
        assert_eq!(shown(cx), unread, "{case}");
        store.read_with(cx, |store, _| {
            assert_eq!(store.spent_accounts(chrono::Utc::now()).len(), 0, "{case}");
        });

        // Its own read follows, and is heard.
        answer(&parts, codex_part(windows(31), None), cx);
        drop(parts);
        cx.run_until_parked();
        assert_eq!(
            asked(&store, cx).last(),
            Some(&vec![Agent::Claude]),
            "{case}"
        );
    }
}

#[gpui::test]
fn showing_another_agent_reads_that_one_alone(cx: &mut TestAppContext) {
    let store = timed_store(cx);
    settings(cx, |status_bar| {
        status_bar.claude_usage_button = Some(true);
        status_bar.codex_usage_button = Some(false);
    });
    store.update(cx, |store, cx| store.follow_settings(cx));
    let cx = watched(cx);

    settings(cx, |status_bar| status_bar.codex_usage_button = Some(true));
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Codex]]);
}

#[gpui::test]
fn time_away_is_not_owed_to_the_regular_poll(cx: &mut TestAppContext) {
    let store = timed_store(cx);
    switch_every_usage_off(cx);
    let cx = watched(cx);
    store.update(cx, |store, cx| {
        let now = store.now(cx);
        store.set_last_polled_at(Some(now - TimeDelta::minutes(20)));
        store.window_activated(cx);
        assert_eq!(store.last_polled_at(), Some(now));
    });
}

#[gpui::test]
async fn looking_for_a_spare_account_takes_up_the_switch_first(cx: &mut TestAppContext) {
    init_settings(cx);
    settings(cx, |status_bar| {
        status_bar.claude_usage_polling = Some(false)
    });
    let holds = ClaudeHolds::default();
    let looked_under = holds.clone();

    let found = cx.update(|cx| {
        room_under_the_switch(holds, cx, move |_| {
            let off = looked_under.is_switched_off();
            async move {
                anyhow::ensure!(off, "looked with the requests still on");
                Ok((None, None))
            }
        })
    });

    assert!(matches!(found.await, Ok(None)));
}

/// L1: the store's look at a clock set back reaches Claude's holds too, or a
/// wait is counted once by the store and again by the next request.
#[gpui::test]
fn a_clock_set_back_is_taken_up_by_claude_s_holds_at_once(cx: &mut TestAppContext) {
    let store = timed_store(cx);
    let token = crate::claude::TokenFingerprint::of("made-up");
    store.update(cx, |store, cx| {
        let now = store.now(cx);
        store
            .holds
            .rate_limited("made-up", Some(Duration::from_secs(600)), 0.0, now);
        store.clock = store
            .clock
            .map(|(at, since)| (at - TimeDelta::days(1), since));
        store.run(Trigger::Activation, cx);
    });
    cx.run_until_parked();

    cx.executor().advance_clock(Duration::from_secs(601));

    store.update(cx, |store, cx| {
        let now = store.now(cx);
        assert!(store.holds.held("made-up", token, now).is_none());
    });
}

/// L3: what one agent was forced to do says nothing about the others queued
/// with it.
#[gpui::test]
fn a_forced_read_queued_for_one_agent_forces_no_other(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    store.update(cx, |store, cx| {
        let both = Plan {
            agents: vec![Agent::Claude, Agent::Codex],
            full: false,
        };
        store.read(both, false, true, cx);
        store.read(only(Agent::Claude), true, false, cx);
    });
    let limited = Outcome::Keep(
        Failure::new(FailureKind::RateLimited, "x")
            .retry_after(Some(Duration::from_secs(600)), chrono::Utc::now()),
    );
    answer(&parts, codex_part(limited, None), cx);
    drop(parts);
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Claude]]);
}

/// L4: after a switch during a read, the numbers still on screen are the old
/// account's, and must not be what the new one is judged by.
#[gpui::test]
fn an_account_switched_during_a_read_is_not_judged_by_the_one_before(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    answer(&parts, codex_part(windows(100), None), cx);
    let spent = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.spent_accounts(chrono::Utc::now()).len()
        })
    };
    assert_eq!(spent(cx), 1, "the control");

    store.update(cx, |store, cx| {
        store.read_switched_account(Provider::Codex, cx)
    });

    assert_eq!(spent(cx), 0);
    drop(parts);
}

/// M3: a home that never answers holds its own part of a read for no longer
/// than the look may take, and keeps the numbers.
#[gpui::test]
async fn a_home_that_never_answers_does_not_hold_the_store(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (store, parts) = read_under_way(cx);
    drop(parts);
    cx.run_until_parked();
    let machine = crate::usage_cache_tests::Machine::new();
    let mut cache = machine.cache.clone();
    // No sign-in there, so that no `codex` is started by a read that goes on.
    cache.codex_home = machine.directory.path().join("no-codex-home");
    let watch = crate::credential_fingerprint::CredentialWatch::default();
    let executor = cx.executor();
    for (provider, home) in [
        (Provider::Claude, &cache.claude_home),
        (Provider::Codex, &cache.codex_home),
    ] {
        drop(watch.join_look(provider, home, &executor, futures::future::pending));
    }
    let server = Server::answering(200, "{}");
    let (prompts, _) = crate::usage_keychain::KeychainPrompts::stand_in(Some(128));
    let wanted = crate::usage_parts::Wanted {
        claude: crate::usage_parts::Ask::Read,
        codex: crate::usage_parts::Ask::Read,
        local_shown: Vec::new(),
        local_due: Vec::new(),
        handed: Vec::new(),
        cursor_keychain: false,
        cache: Some(cache),
        prompts,
        holds: Default::default(),
        resets: Default::default(),
        watch,
        codex_guard: Default::default(),
    };
    store.update(cx, |store, cx| {
        store.sources[0].apply(windows(40), chrono::Utc::now());
        store.sources[1].apply(windows(50), chrono::Utc::now());
        store.fetching = true;
        let parts = crate::usage_parts::read_parts(
            FetchTarget::ThisMachine,
            wanted,
            server.client.clone(),
            cx.background_executor().clone(),
        );
        store.apply_parts(parts, cx);
    });
    cx.run_until_parked();

    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();

    store.read_with(cx, |store, _| {
        assert!(!store.is_fetching());
        for index in [0, 1] {
            let source = store.source_at(index);
            assert_eq!(source.windows.len(), 1, "{index}: the numbers stand");
            let failure = source.failure.as_ref().map(|failure| failure.kind);
            assert_eq!(failure, Some(FailureKind::Unknown), "{index}");
        }
    });
    assert_eq!(server.requests(), 0);
}

async fn settled(store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) {
    while store.read_with(cx, |store, _| store.is_fetching()) {
        store.next_notification(Duration::ZERO, cx).await;
    }
}

/// A store whose Codex token the usage endpoint has refused until it is held:
/// three requests in, with its host's sign-in in a temp dir and a `codex`
/// there that fails, so each read falls back to the endpoint.
async fn held_codex(
    cx: &mut TestAppContext,
) -> (Entity<AgentUsageStore>, Server, tempfile::TempDir) {
    cx.executor().allow_parking();
    init_settings(cx);
    settings(cx, |status_bar| {
        status_bar.claude_usage_button = Some(false)
    });
    let server = Server::answering(401, "");
    cx.update(|cx| cx.set_http_client(server.client.clone()));
    let home = home_with(&signed_in(&token("store", None)));
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    store.update(cx, |store, _| {
        store.stand_in_host = Some(Arc::new(
            FileHost::new(home.path()).with_a_codex_that_fails(),
        ));
    });
    for sent in [1, 2, 3, 3] {
        store.update(cx, |store, cx| store.run(Trigger::Scheduled, cx));
        settled(&store, cx).await;
        assert_eq!(server.requests(), sent);
    }
    (store, server, home)
}

/// M1
#[gpui::test]
async fn only_a_person_s_refresh_sends_a_held_codex_token(cx: &mut TestAppContext) {
    let (store, server, _home) = held_codex(cx).await;

    // Zode moving Claude to another account by itself, then Codex.
    store.update(cx, |store, cx| {
        store.read_switched_account(Provider::Claude, cx)
    });
    settled(&store, cx).await;
    store.update(cx, |store, cx| {
        store.read_switched_account(Provider::Codex, cx)
    });
    settled(&store, cx).await;
    assert_eq!(server.requests(), 3, "nobody asked");

    store.update(cx, |store, cx| store.refresh_now(cx));
    settled(&store, cx).await;
    assert_eq!(server.requests(), 4, "a person did");

    store.update(cx, |store, cx| store.run(Trigger::Scheduled, cx));
    settled(&store, cx).await;
    assert_eq!(server.requests(), 4, "one try");
}

/// M1: a press while a read is under way keeps its try until it is its turn,
/// an account switch in between included.
#[gpui::test]
async fn a_queued_refresh_keeps_its_try(cx: &mut TestAppContext) {
    let (store, server, _home) = held_codex(cx).await;

    for switched in [false, true] {
        let (parts, answered) = mpsc::unbounded::<Part>();
        store.update(cx, |store, cx| {
            store.fetching = true;
            store.reading = Vec::new();
            store.apply_parts(answered, cx);
            store.refresh_now(cx);
        });
        let before = server.requests();
        if switched {
            store.update(cx, |store, cx| store.read_new_account(Provider::Claude, cx));
        }
        drop(parts);
        cx.run_until_parked();
        settled(&store, cx).await;
        assert_eq!(server.requests(), before + 1, "switched: {switched}");
    }
}

/// A 429's wait is not dropped for a clock stepped back, and is not stretched
/// by as long as the clock was wrong.
#[gpui::test]
fn a_server_s_wait_is_counted_again_from_a_clock_set_back(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|cx| {
        let mut store = AgentUsageStore::test_for_host("Ubuntu-22.04");
        store.follow_test_clock(cx);
        store
    });
    store.update(cx, |store, cx| {
        let now = store.now(cx);
        let limited = Outcome::Keep(
            Failure::new(FailureKind::RateLimited, "x")
                .retry_after(Some(Duration::from_secs(600)), now),
        );
        store.paces[0].note(Agent::Claude, &limited, now);
        store.clock = store
            .clock
            .map(|(at, since)| (at - TimeDelta::days(1), since));
        store.run(Trigger::Activation, cx);
    });
    cx.run_until_parked();
    assert_eq!(asked(&store, cx), [vec![Agent::Codex]], "still held");

    cx.executor().advance_clock(Duration::from_secs(601));
    store.update(cx, |store, cx| store.run(Trigger::Activation, cx));
    cx.run_until_parked();
    assert_eq!(
        asked(&store, cx).last(),
        Some(&vec![Agent::Claude, Agent::Codex])
    );
}

fn claude_source() -> crate::SourceState {
    crate::SourceState::new(project::AgentId::new(
        project::CLAUDE_CODE_AGENT_ID.to_string(),
    ))
}

fn five_dollars() -> crate::Balance {
    crate::Balance::Money(crate::Money {
        minor: 500,
        exponent: 2,
        currency: "USD".into(),
    })
}

fn with_plan_and_money(windows: Vec<crate::UsageWindow>) -> Outcome {
    Outcome::Windows(crate::Reading {
        windows,
        plan: Some("max_5x".into()),
        balance: Some(five_dollars()),
        ..Default::default()
    })
}

fn one_window() -> Vec<crate::UsageWindow> {
    match windows(40) {
        Outcome::Windows(reading) => reading.windows,
        other => panic!("{other:?}"),
    }
}

/// M3: a plan and money are kept only beside a window that is.
#[test]
fn a_plan_and_money_go_with_the_last_window() {
    let now = chrono::Utc::now();
    let network = || Outcome::Keep(Failure::new(FailureKind::Network, "x"));

    let mut source = claude_source();
    source.apply(with_plan_and_money(one_window()), now);
    source.apply(network(), now + TimeDelta::minutes(30));
    assert!(
        source.plan.is_some() && source.balance.is_some(),
        "the control"
    );
    source.apply(network(), now + TimeDelta::minutes(31));
    assert!(source.windows.is_empty());
    assert_eq!((source.plan.clone(), source.balance.clone()), (None, None));

    // An account with money and no window keeps neither past a failure.
    for balance in [five_dollars(), crate::Balance::Unlimited] {
        let mut source = claude_source();
        source.apply(
            Outcome::Windows(crate::Reading {
                windows: Vec::new(),
                plan: Some("max_5x".into()),
                balance: Some(balance),
                ..Default::default()
            }),
            now,
        );
        source.apply(network(), now);
        assert_eq!((source.plan.clone(), source.balance.clone()), (None, None));
    }
}

/// M2: a running session's reports carry the money read before them, as Orca's
/// do.
#[test]
fn money_is_carried_through_a_running_session_s_reports() {
    let now = chrono::Utc::now();
    let mut source = claude_source();
    source.apply(with_plan_and_money(one_window()), now - TimeDelta::hours(3));
    source.reported_at = Some(now);

    source.apply(Outcome::Keep(Failure::new(FailureKind::Network, "x")), now);

    assert_eq!(source.balance, Some(five_dollars()));
    assert_eq!(source.plan, Some("max_5x".into()));
}

/// L4: a report that ends the failure ends what was shown for it.
#[gpui::test]
fn a_running_session_s_report_ends_the_spend_figure(cx: &mut TestAppContext) {
    init_settings(cx);
    let machine = crate::usage_cache_tests::Machine::new();
    let signed_in = machine.cache.sign_in(Provider::Claude, None);
    let store = cx.new(|_| AgentUsageStore::test_new());

    store.update(cx, |store, cx| {
        let now = store.now(cx);
        let billed = Failure::new(FailureKind::UsageUnavailable, "x").billed_by_api_key();
        store.sources[0].apply(Outcome::Clear(billed), now);
        store.sources[0].api_spend = Some(crate::api_spend::ApiSpend::of(
            &Default::default(),
            crate::api_spend::day_of(now, &chrono::Local),
        ));
        let lookup = LiveLookup {
            generation: store.claude_generation,
            found: Ok((None, Some(signed_in.clone()))),
        };
        store.apply_live_claude(
            std::path::Path::new("a-tab"),
            one_window(),
            Some(signed_in.clone()),
            lookup,
            cx,
        );

        assert_eq!(store.sources[0].failure, None, "the report was taken");
        assert_eq!(store.sources[0].api_spend, None);
    });
}

#[gpui::test]
fn a_row_s_refresh_asks_its_agent_alone(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    let claude = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
    let codex = AgentId::new(project::CODEX_AGENT_ID.to_string());
    store.update(cx, |store, cx| {
        store.refresh_agent(&claude, true, cx);
        assert!(store.is_reading_agent(&claude) && store.is_refreshing_agent(&claude));
        assert!(!store.is_reading_agent(&codex) && !store.is_refreshing_agent(&codex));
        assert!(!store.is_refreshing_by_hand(), "the bar's button stays");
        // A second press while it is read does nothing.
        store.refresh_agent(&claude, true, cx);
    });
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Claude]]);
    store.read_with(cx, |store, _| assert!(!store.is_reading_agent(&claude)));
}

/// An agent the read under way has answered for is read again after it.
#[gpui::test]
fn a_press_during_a_read_follows_it_unless_its_answer_is_awaited(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    let claude = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
    store.update(cx, |store, cx| {
        store.reading = vec![Agent::Claude, Agent::Codex];
        store.refresh_agent(&claude, true, cx);
    });
    store.read_with(cx, |store, _| {
        assert!(store.queued.is_none(), "its answer is on the way");
    });

    answer(&parts, claude_part(windows(7), None), cx);
    store.update(cx, |store, cx| {
        assert!(!store.is_reading_agent(&claude));
        store.refresh_agent(&claude, true, cx);
        assert!(store.is_reading_agent(&claude), "it waits its turn");
    });
    drop(parts);
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Claude]]);
}

#[gpui::test]
fn a_press_on_an_agent_that_is_not_read_does_nothing(cx: &mut TestAppContext) {
    init_settings(cx);
    settings(cx, |status_bar| status_bar.codex_usage_button = Some(false));
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    store.update(cx, |store, cx| {
        for agent in [project::CODEX_AGENT_ID, project::CURSOR_AGENT_ID, "made-up"] {
            store.refresh_agent(&AgentId::new(agent.to_string()), true, cx);
        }
    });
    cx.run_until_parked();

    assert!(asked(&store, cx).is_empty());
}

/// A row's button is a person's press: a held Codex token gets its one try,
/// in one request.
#[gpui::test]
async fn a_row_s_refresh_sends_a_held_codex_token_once(cx: &mut TestAppContext) {
    let (store, server, _home) = held_codex(cx).await;
    let codex = AgentId::new(project::CODEX_AGENT_ID.to_string());

    store.update(cx, |store, cx| store.refresh_agent(&codex, true, cx));
    settled(&store, cx).await;
    assert_eq!(server.requests(), 4);
    assert_eq!(asked(&store, cx).last(), Some(&vec![Agent::Codex]));

    store.update(cx, |store, cx| store.run(Trigger::Scheduled, cx));
    settled(&store, cx).await;
    assert_eq!(server.requests(), 4, "one try");
}

/// The bar's button is another button than the row's.
#[gpui::test]
fn a_queued_row_press_does_not_spin_the_bar_s_button(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    let codex = AgentId::new(project::CODEX_AGENT_ID.to_string());
    store.update(cx, |store, cx| {
        store.reading = vec![Agent::Claude];
        store.refresh_agent(&codex, true, cx);
        assert!(store.queued.is_some(), "it waits its turn");

        store.finish_read(cx);

        assert!(store.is_reading_agent(&codex), "the queued read went out");
        assert!(!store.is_refreshing_by_hand(), "the bar's button stays");
    });
    drop(parts);
}

#[gpui::test]
fn a_host_nobody_is_left_on_reads_no_agent(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    let claude = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
    store.update(cx, |store, cx| {
        assert!(store.reads_agent(&claude, StatusBarSettings::get_global(cx)));
        if let UsageHost::Remote { released, .. } = &mut store.host {
            *released = true;
        }
        assert!(!store.reads_agent(&claude, StatusBarSettings::get_global(cx)));
    });
}

fn set_the_clock_back(
    store: &Entity<AgentUsageStore>,
    by: TimeDelta,
    cx: &mut gpui::VisualTestContext,
) {
    store.update(cx, |store, _| {
        store.clock = store.clock.map(|(at, since)| (at - by, since));
    });
}

/// The time of the last poll must not stay ahead of the clock, or the next one
/// waits until the clock has caught up with it.
#[gpui::test]
fn the_regular_poll_goes_on_after_the_clock_is_set_back(cx: &mut TestAppContext) {
    let store = timed_store(cx);
    switch_every_usage_off(cx);
    let cx = watched(cx);
    store.update(cx, |store, cx| store.window_activated(cx));
    wait(cx, 60);
    set_the_clock_back(&store, TimeDelta::hours(2), cx);
    for _ in 0..17 {
        wait(cx, 60);
    }

    store.read_with(cx, |store, cx| {
        let polled = store.last_polled_at().expect("a poll");
        let age = store.now(cx) - polled;
        assert!(
            age >= TimeDelta::zero() && age < TimeDelta::minutes(5),
            "the last poll was {age} ago"
        );
    });
}

/// A part that never ends, and a host that is never reached, end the read all
/// the same: else that store reads nothing again.
#[gpui::test]
fn a_host_that_is_never_reached_does_not_hold_the_store(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    drop(parts);
    cx.run_until_parked();
    store.update(cx, |store, cx| {
        store.sources[1].apply(windows(50), chrono::Utc::now());
        let wanted = crate::usage_parts::Wanted {
            claude: crate::usage_parts::Ask::Read,
            codex: crate::usage_parts::Ask::Read,
            local_shown: Vec::new(),
            local_due: Vec::new(),
            handed: Vec::new(),
            cursor_keychain: false,
            cache: None,
            prompts: Default::default(),
            holds: Default::default(),
            resets: Default::default(),
            watch: Default::default(),
            codex_guard: Default::default(),
        };
        store.fetching = true;
        let parts = crate::usage_parts::read_parts(
            FetchTarget::Host {
                label: "box".into(),
                connection: "box".into(),
                host: cx.background_spawn(futures::future::pending()),
            },
            wanted,
            http_client::FakeHttpClient::with_404_response(),
            cx.background_executor().clone(),
        );
        store.apply_parts(parts, cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(5 * 60));
    cx.run_until_parked();

    store.read_with(cx, |store, _| {
        assert!(!store.is_fetching(), "the read ends");
        let codex = store.source_at(1);
        assert_eq!(codex.windows, vec![a_window(50)], "the numbers stand");
        assert_eq!(
            codex.failure.as_ref().map(|failure| failure.kind),
            Some(FailureKind::Network)
        );
    });
}

/// The wait a server named is about the account it was named to: another
/// account of Claude's says nothing of Codex.
#[gpui::test]
fn another_account_of_one_provider_leaves_the_others_waits(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    let now = chrono::Utc::now();
    let limited = Outcome::Keep(
        Failure::new(FailureKind::RateLimited, "x")
            .retry_after(Some(Duration::from_secs(600)), now),
    );
    let waiting = store.update(cx, |store, cx| {
        for (index, agent) in [Agent::Claude, Agent::Codex].into_iter().enumerate() {
            store.paces[index].note(agent, &limited, now);
        }
        let waiting = store.pace(1);
        store.read_switched_account(Provider::Claude, cx);
        waiting
    });
    cx.run_until_parked();

    assert_eq!(asked(&store, cx), [vec![Agent::Claude]]);
    store.read_with(cx, |store, _| assert_eq!(store.pace(1), waiting));
}

/// What was asked of the other provider is still about its account.
#[gpui::test]
fn another_account_of_one_provider_leaves_the_others_read_under_way(cx: &mut TestAppContext) {
    let (store, parts) = read_under_way(cx);
    store.update(cx, |store, cx| {
        store.reading = vec![Agent::Claude, Agent::Codex];
        store.read_switched_account(Provider::Claude, cx);
    });
    assert!(!parts.is_closed(), "Codex is still to answer");
    answer(&parts, codex_part(windows(31), None), cx);
    drop(parts);
    cx.run_until_parked();

    store.read_with(cx, |store, _| {
        assert_eq!(store.source_at(1).windows, vec![a_window(31)]);
    });
    assert_eq!(asked(&store, cx).last(), Some(&vec![Agent::Claude]));
}
