//! How the accounts not in use are asked when the one in use runs out, over
//! temp homes with made-up tokens and a fake server.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use agent_toolkit::accounts::{Accounts, Provider, Quota};
use chrono::{DateTime, TimeDelta, Utc};
use gpui::TestAppContext;
use http_client::{FakeHttpClient, Response};

use super::*;
use crate::account_switch_seen::Seen;
use crate::codex_auth::tests::{signed_in, token};

fn now() -> DateTime<Utc> {
    Utc::now()
}

const SPENT: Quota = Quota {
    percent: 100,
    resets_at: None,
};

/// Accounts "a", in use, "b" and "c", and a server that answers by token.
struct Setup {
    directory: tempfile::TempDir,
    ids: [String; 3],
    /// The tokens sent, in order.
    asked: Arc<Mutex<Vec<String>>>,
}

impl Setup {
    fn new(provider: Provider) -> Self {
        let directory = tempfile::tempdir().expect("a temp dir");
        let mut known = Accounts {
            auto_switch: true,
            ..Accounts::default()
        };
        let ids = ["a", "b", "c"].map(|label| known.add(provider, label).id);
        known.select(provider, Some(&ids[0])).expect("selected");
        let file = directory.path().join("accounts.json");
        agent_toolkit::store::save(&file, &known).expect("the list is saved");
        Self {
            directory,
            ids,
            asked: Arc::default(),
        }
    }

    fn home(&self, index: usize) -> PathBuf {
        self.directory.path().join(&self.ids[index]).join("home")
    }

    fn write(&self, home: PathBuf, name: &str, contents: &str) {
        std::fs::create_dir_all(&home).expect("a temp dir");
        std::fs::write(home.join(name), contents).expect("a temp file");
    }

    fn claude_sign_in(&self, home: PathBuf, token: &str) {
        self.write(
            home,
            ".credentials.json",
            &format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","subscriptionType":"max"}}}}"#),
        );
    }

    fn selected(&self) -> Option<String> {
        let known: Accounts =
            agent_toolkit::store::load(&self.directory.path().join("accounts.json"))
                .expect("the list");
        known.selected.values().next().cloned()
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("not poisoned").clone()
    }

    /// Answers each request with what `answer` says of its token.
    fn sources(&self, answer: fn(&str) -> (u16, String), cx: &TestAppContext) -> Sources {
        let asked = self.asked.clone();
        let client = FakeHttpClient::create(move |request| {
            let token = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .trim_start_matches("Bearer ")
                .to_string();
            let (status, body) = answer(&token);
            asked.lock().expect("not poisoned").push(token);
            async move { Ok(Response::builder().status(status).body(body.into())?) }
        });
        let (prompts, _) = KeychainPrompts::stand_in(Some(128));
        let root = self.directory.path().to_path_buf();
        Sources::reading(
            &UsageCache {
                file: root.join("usage.json"),
                accounts_file: root.join("accounts.json"),
                accounts_root: root.clone(),
                claude_home: root.join("own-claude"),
                codex_home: root.join("own-codex"),
            },
            prompts,
            client,
            cx.executor(),
            ClaudeHolds::of_the_app(),
            CodexGuard::of_the_app(),
        )
    }
}

/// Runs what is ready, over and over, until `done`: the sign-ins are read on
/// real threads, which the test's clock does not move.
fn run_until(cx: &TestAppContext, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "it never came to that");
        cx.run_until_parked();
        std::thread::yield_now();
    }
    cx.run_until_parked();
}

fn claude_reply(token: &str) -> (u16, String) {
    let status = if token == "made-up-b" { 429 } else { 200 };
    let body = r#"{"limits":[{"kind":"session","percent":20,"resets_at":null}]}"#;
    (status, body.to_string())
}

#[gpui::test]
async fn claude_accounts_are_asked_two_seconds_apart_and_none_past_a_rate_limit(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let setup = Setup::new(Provider::Claude);
    setup.claude_sign_in(setup.directory.path().join("own-claude"), "made-up-own");
    setup.claude_sign_in(setup.home(1), "made-up-b");
    setup.claude_sign_in(setup.home(2), "made-up-c");
    let sources = setup.sources(claude_reply, cx);
    let read_from = Some(setup.home(0));

    let switching = cx.foreground_executor().spawn(async move {
        switch_from(
            &sources,
            Provider::Claude,
            read_from,
            SPENT,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
    });
    run_until(cx, || setup.asked().len() == 1);
    assert_eq!(setup.asked(), ["made-up-own"]);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(setup.asked().len(), 1, "a second apart is too soon");
    cx.executor().advance_clock(Duration::from_secs(1));
    run_until(cx, || setup.asked().len() == 2);
    cx.executor().advance_clock(Duration::from_secs(2));
    let switched = switching.await.expect("switched");

    assert_eq!(setup.asked(), ["made-up-own", "made-up-b"]);
    // The CLI's own answered with room, which beats "c", which nothing is
    // known of.
    assert_eq!(switched.map(|switched| switched.to), Some(None));
    assert_eq!(setup.selected(), None);
}

/// Numbers held of account `index` of `setup`, 0 for the CLI's own sign-in,
/// read `age` ago, whose window has its reset `ahead` of now.
fn seen(
    setup: &Setup,
    index: usize,
    percent: u8,
    age: TimeDelta,
    ahead: Option<TimeDelta>,
) -> ((Provider, Option<String>), Seen) {
    let account = (index > 0).then(|| setup.ids[index].clone());
    let quota = Quota {
        percent,
        resets_at: ahead.map(|ahead| now() + ahead),
    };
    (
        (Provider::Claude, account),
        Seen {
            quota,
            at: now() - age,
            failed: false,
        },
    )
}

const JUST: TimeDelta = TimeDelta::zero();

/// Claude limited, or its checks switched off: nothing is to be sent.
#[derive(Clone, Copy, Debug)]
enum Stopped {
    RateLimited,
    SwitchedOff,
}

/// Looks for an account to move to while nothing may be asked, with `signed_in`
/// of "own", "b" and "c" signed in and `held` known of them. Gives the account
/// moved to, `None` for staying, and checks that nothing was sent.
async fn moved_while_stopped(
    stopped: Stopped,
    signed_in: &[usize],
    held: impl FnOnce(&Setup) -> Vec<((Provider, Option<String>), Seen)>,
    cx: &TestAppContext,
) -> Option<&'static str> {
    let setup = Setup::new(Provider::Claude);
    for index in signed_in {
        let home = match index {
            0 => setup.directory.path().join("own-claude"),
            index => setup.home(*index),
        };
        setup.claude_sign_in(home, "made-up");
    }
    let sources = setup
        .sources(claude_reply, cx)
        .knowing(held(&setup).into_iter().collect());
    match stopped {
        Stopped::RateLimited => {
            sources.holds.rate_limited("a", None, 0.0, now());
        }
        Stopped::SwitchedOff => sources.holds.set_polling(false),
    }

    let switched = switch_from(
        &sources,
        Provider::Claude,
        Some(setup.home(0)),
        SPENT,
        Leaving::SpentFor(None),
        None,
        now(),
    )
    .await
    .expect("looked");

    assert_eq!(setup.asked(), Vec::<String>::new(), "{stopped:?}");
    let selected = setup.selected();
    switched.map(|_| match selected {
        None => "own",
        Some(id) if id == setup.ids[1] => "b",
        Some(id) if id == setup.ids[2] => "c",
        Some(_) => "a",
    })
}

#[gpui::test]
async fn while_claude_cannot_be_asked_the_numbers_held_choose(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    for stopped in [Stopped::RateLimited, Stopped::SwitchedOff] {
        let hour = Some(TimeDelta::hours(1));
        let by_room = moved_while_stopped(
            stopped,
            &[1, 2],
            |setup| {
                vec![
                    seen(setup, 1, 30, JUST, hour),
                    seen(setup, 2, 100, JUST, hour),
                ]
            },
            cx,
        )
        .await;
        assert_eq!(by_room, Some("b"), "{stopped:?}");

        // A spent window holds until its reset, however old the reading.
        let spent = moved_while_stopped(
            stopped,
            &[2],
            |setup| vec![seen(setup, 2, 100, TimeDelta::hours(3), hour)],
            cx,
        )
        .await;
        assert_eq!(spent, None, "{stopped:?}");

        // Room read long ago is no more than unknown: fresh room beats it.
        let stale = moved_while_stopped(
            stopped,
            &[0, 1],
            |setup| {
                vec![
                    seen(setup, 1, 10, TimeDelta::minutes(31), hour),
                    seen(setup, 0, 80, JUST, hour),
                ]
            },
            cx,
        )
        .await;
        assert_eq!(stale, Some("own"), "{stopped:?}");

        // An account nothing is held of comes last, and only if signed in.
        let known_first = moved_while_stopped(
            stopped,
            &[0, 1],
            |setup| vec![seen(setup, 0, 80, JUST, hour)],
            cx,
        )
        .await;
        assert_eq!(known_first, Some("own"), "{stopped:?}");
        let unknown = moved_while_stopped(stopped, &[1], |_| Vec::new(), cx).await;
        assert_eq!(unknown, Some("b"), "{stopped:?}");
        let signed_out = moved_while_stopped(
            stopped,
            &[],
            |setup| vec![seen(setup, 1, 30, JUST, hour)],
            cx,
        )
        .await;
        assert_eq!(signed_out, None, "{stopped:?}");
    }
}

/// The accounts left after a refusal in the middle are ranked the same way.
#[gpui::test]
async fn a_rate_limit_part_way_leaves_the_rest_to_the_numbers_held(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let setup = Setup::new(Provider::Claude);
    // "own" has room, "b" answers 429, "c" is not to be asked.
    setup.claude_sign_in(setup.directory.path().join("own-claude"), "made-up-own");
    setup.claude_sign_in(setup.home(1), "made-up-b");
    setup.claude_sign_in(setup.home(2), "made-up-c");
    let sources = setup
        .sources(claude_reply, cx)
        .knowing([seen(&setup, 2, 5, JUST, None)].into_iter().collect());
    let read_from = Some(setup.home(0));

    let switching = cx.foreground_executor().spawn(async move {
        switch_from(
            &sources,
            Provider::Claude,
            read_from,
            SPENT,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
    });
    run_until(cx, || !setup.asked().is_empty());
    cx.executor().advance_clock(Duration::from_secs(2));
    let switched = switching.await.expect("switched");

    assert_eq!(setup.asked(), ["made-up-own", "made-up-b"]);
    assert_eq!(
        switched.and_then(|switched| switched.to).as_deref(),
        Some("c")
    );
}

#[gpui::test]
async fn a_codex_sign_in_long_dead_or_seen_spent_is_no_fallback(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let days_ago = |days: i64| Some((now() - TimeDelta::days(days)).timestamp());
    for (expires_at, spent_reset_ahead, expected) in [
        (days_ago(91), false, None),
        (days_ago(89), false, Some("b")),
        (days_ago(1), true, None),
    ] {
        let setup = Setup::new(Provider::Codex);
        setup.write(
            setup.home(1),
            "auth.json",
            &signed_in(&token("lapsed-b", expires_at)),
        );
        let held = spent_reset_ahead.then(|| {
            let ((_, account), seen) = seen(
                &setup,
                1,
                100,
                TimeDelta::hours(3),
                Some(TimeDelta::hours(1)),
            );
            ((Provider::Codex, account), seen)
        });
        let sources = setup
            .sources(refused_reply, cx)
            .knowing(held.into_iter().collect());

        let switched = switch_from(
            &sources,
            Provider::Codex,
            Some(setup.home(0)),
            SPENT,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
        .expect("looked");

        assert_eq!(
            switched.and_then(|switched| switched.to).as_deref(),
            expected,
            "{expires_at:?} {spent_reset_ahead}"
        );
    }
}

fn refused_reply(_: &str) -> (u16, String) {
    (401, String::new())
}

fn spent_codex_reply(_: &str) -> (u16, String) {
    let body = r#"{"plan_type":"pro","rate_limit":{"primary_window":
        {"used_percent":100,"limit_window_seconds":18000,"reset_at":4102444800}}}"#;
    (200, body.to_string())
}

#[gpui::test]
async fn an_automatic_switch_starts_no_app_server_for_the_other_accounts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let setup = Setup::new(Provider::Codex);
    // "b" lapsed while nobody used it; "c" has nothing left.
    setup.write(
        setup.home(1),
        "auth.json",
        &signed_in(&token(
            "lapsed-b",
            Some((now() - TimeDelta::hours(1)).timestamp()),
        )),
    );
    setup.write(
        setup.home(2),
        "auth.json",
        &signed_in(&token("spent-c", None)),
    );
    let sources = setup.sources(spent_codex_reply, cx);
    let started = crate::codex::app_servers_started();

    let switched = switch_from(
        &sources,
        Provider::Codex,
        Some(setup.home(0)),
        SPENT,
        Leaving::SpentFor(None),
        None,
        now(),
    )
    .await
    .expect("switched");

    assert_eq!(crate::codex::app_servers_started(), started);
    assert_eq!(setup.asked(), [token("spent-c", None)]);
    assert_eq!(
        switched.and_then(|switched| switched.to).as_deref(),
        Some("b"),
        "a lapsed sign-in stays a fallback"
    );
    assert_eq!(setup.selected().as_ref(), Some(&setup.ids[1]));
}

/// The keyring is Codex's alone to open, so nothing says that sign-in is good.
#[gpui::test]
async fn a_codex_sign_in_kept_in_the_keyring_is_passed_over(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let setup = Setup::new(Provider::Codex);
    setup.write(
        setup.home(1),
        "config.toml",
        "cli_auth_credentials_store = \"keyring\"",
    );
    setup.write(
        setup.home(2),
        "auth.json",
        &signed_in(&token("good-c", None)),
    );
    let sources = setup.sources(spare_codex_reply, cx);
    let started = crate::codex::app_servers_started();

    let switched = switch_from(
        &sources,
        Provider::Codex,
        Some(setup.home(0)),
        SPENT,
        Leaving::SpentFor(None),
        None,
        now(),
    )
    .await
    .expect("switched");

    assert_eq!(crate::codex::app_servers_started(), started);
    assert_eq!(setup.asked(), [token("good-c", None)]);
    assert_eq!(
        switched.and_then(|switched| switched.to).as_deref(),
        Some("c")
    );
}

fn spare_codex_reply(_: &str) -> (u16, String) {
    let body = r#"{"plan_type":"pro","rate_limit":{"primary_window":
        {"used_percent":10,"limit_window_seconds":18000,"reset_at":4102444800}}}"#;
    (200, body.to_string())
}

#[test]
fn a_spent_window_vetoes_until_its_reset_and_room_only_while_fresh() {
    let now = now();
    let seen = |percent, age, ahead: Option<TimeDelta>| Seen {
        quota: Quota {
            percent,
            resets_at: ahead.map(|ahead| now + ahead),
        },
        at: now - age,
        failed: false,
    };
    let hour = TimeDelta::hours(1);

    for (numbers, says) in [
        (seen(30, JUST, None), true),
        (seen(30, TimeDelta::minutes(30), None), true),
        (seen(30, TimeDelta::minutes(31), Some(hour)), false),
        (seen(100, TimeDelta::days(2), Some(hour)), true),
        (seen(100, JUST, None), true),
        (seen(100, hour, None), false),
    ] {
        assert_eq!(numbers.quota_at(now).is_some(), says, "{numbers:?}");
    }
}

/// Looks for an account to move to from "a", spent, where the CLI's own sign-in
/// is asked first, then lets the clock pass the space before the next request.
async fn moved_from_a(
    setup: &Setup,
    sources: Sources,
    cx: &TestAppContext,
) -> Option<Option<String>> {
    let read_from = Some(setup.home(0));
    let switching = cx.foreground_executor().spawn(async move {
        switch_from(
            &sources,
            Provider::Claude,
            read_from,
            SPENT,
            Leaving::SpentFor(None),
            None,
            now(),
        )
        .await
    });
    run_until(cx, || !setup.asked().is_empty());
    cx.executor().advance_clock(Duration::from_secs(2));
    switching.await.expect("looked").map(|switched| switched.to)
}

fn own_refused_reply(token: &str) -> (u16, String) {
    let status = if token == "made-up-own" { 401 } else { 200 };
    let body = r#"{"limits":[{"kind":"session","percent":20,"resets_at":null}]}"#;
    (status, body.to_string())
}

/// Room held of an account that has just refused its token is not room.
#[gpui::test]
async fn an_account_that_refuses_its_token_ranks_last(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let setup = Setup::new(Provider::Claude);
    // With a refresh token, a refusal means lapsed and not signed out.
    setup.write(
        setup.directory.path().join("own-claude"),
        ".credentials.json",
        r#"{"claudeAiOauth":{"accessToken":"made-up-own","refreshToken":"made-up-refresh",
            "subscriptionType":"max"}}"#,
    );
    setup.claude_sign_in(setup.home(1), "made-up-b");
    let sources = setup
        .sources(own_refused_reply, cx)
        .knowing([seen(&setup, 0, 1, JUST, None)].into_iter().collect());

    let to = moved_from_a(&setup, sources, cx).await;

    assert_eq!(to, Some(Some("b".to_string())));
}

#[test]
fn numbers_kept_past_a_failed_read_only_say_what_is_spent() {
    let now = now();
    let failed = |percent| Seen {
        quota: Quota {
            percent,
            resets_at: Some(now + TimeDelta::hours(1)),
        },
        at: now,
        failed: true,
    };

    assert_eq!(failed(30).quota_at(now), None);
    assert!(failed(100).quota_at(now).is_some());
}

fn own_spent_reply(token: &str) -> (u16, String) {
    let status = if token == "made-up-b" { 429 } else { 200 };
    let body = r#"{"limits":[{"kind":"session","percent":100,"resets_at":null}]}"#;
    (status, body.to_string())
}

/// The one account with anything left answers 429: it is still a candidate, and
/// no more than an unknown one.
#[gpui::test]
async fn an_account_answering_a_rate_limit_stays_a_candidate(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    for (held_percent, expected) in [(None, true), (Some(100), false)] {
        let setup = Setup::new(Provider::Claude);
        setup.claude_sign_in(setup.directory.path().join("own-claude"), "made-up-own");
        setup.claude_sign_in(setup.home(1), "made-up-b");
        let held =
            held_percent.map(|percent| seen(&setup, 1, percent, JUST, Some(TimeDelta::hours(1))));
        let sources = setup
            .sources(own_spent_reply, cx)
            .knowing(held.into_iter().collect());

        let to = moved_from_a(&setup, sources, cx).await;

        assert_eq!(
            to == Some(Some("b".to_string())),
            expected,
            "{held_percent:?} {to:?}"
        );
    }
}

/// Two accounts that ran out in turn are not gone back and forth between.
#[gpui::test]
async fn an_account_left_as_spent_is_not_gone_back_to_until_its_reset(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    for reset in [Some(TimeDelta::hours(1)), None] {
        let setup = Setup::new(Provider::Codex);
        for index in [0, 1] {
            setup.write(
                setup.home(index),
                "auth.json",
                &signed_in(&token("made-up", None)),
            );
        }
        let sources = setup.sources(spare_codex_reply, cx);
        let start = now();
        let spent = Quota {
            percent: 100,
            resets_at: reset.map(|reset| start + reset),
        };
        let a = switch_from(
            &sources,
            Provider::Codex,
            Some(setup.home(0)),
            spent,
            Leaving::SpentFor(None),
            None,
            start,
        )
        .await
        .expect("looked");
        assert_eq!(a.and_then(|switched| switched.to).as_deref(), Some("b"));

        // With no reset named, Orca's five hours.
        let held_for = reset.unwrap_or_else(|| TimeDelta::hours(5));
        let minute = TimeDelta::minutes(1);
        for (at, goes_back) in [
            (start + held_for - minute, false),
            (start + held_for + minute, true),
        ] {
            let back = switch_from(
                &sources,
                Provider::Codex,
                Some(setup.home(1)),
                SPENT,
                Leaving::SpentFor(None),
                None,
                at,
            )
            .await
            .expect("looked");
            assert_eq!(
                back.and_then(|switched| switched.to).as_deref() == Some("a"),
                goes_back,
                "{reset:?} {at}"
            );
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn only_a_credentials_file_holding_a_token_is_a_claude_sign_in() {
    let home = tempfile::tempdir().expect("a temp dir");
    let write = |name: &str, contents: &str| {
        std::fs::write(home.path().join(name), contents).expect("a temp file");
    };
    write(
        ".claude.json",
        r#"{"oauthAccount":{"emailAddress":"someone@made-up.example"}}"#,
    );
    assert!(!crate::account_switch_seen::claude_is_signed_in(
        home.path()
    ));
    write(".credentials.json", "{}");
    assert!(!crate::account_switch_seen::claude_is_signed_in(
        home.path()
    ));
    write(
        ".credentials.json",
        r#"{"claudeAiOauth":{"accessToken":"made-up"}}"#,
    );
    assert!(crate::account_switch_seen::claude_is_signed_in(home.path()));
}

#[test]
fn numbers_from_ahead_of_the_clock_say_nothing_of_room() {
    let now = now();
    let seen = |percent| Seen {
        quota: Quota {
            percent,
            resets_at: Some(now + TimeDelta::hours(1)),
        },
        at: now + TimeDelta::days(1),
        failed: false,
    };

    assert_eq!(seen(30).quota_at(now), None);
    assert!(seen(100).quota_at(now).is_some(), "spent until its reset");
}
