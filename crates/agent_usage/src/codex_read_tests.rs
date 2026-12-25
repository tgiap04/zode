//! The order of one Codex read: the app-server, then the usage endpoint.
//! The app-server's answer is handed in, so no `codex` is started here.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use chrono::Utc;
use futures::StreamExt as _;
use gpui::TestAppContext;

use super::*;
use crate::{
    Balance, Credits, FailureKind, Outcome, WindowKind,
    codex_auth::tests::{ACCOUNT, FileHost, home_with, signed_in, token},
    codex_backend::tests::{REPLY, Server},
    codex_guard::CodexGuard,
    usage_parts::{Ask, Part, Wanted, read_parts},
    usage_store::FetchTarget,
};

fn credit_count(balance: Option<Balance>) -> Option<gpui::SharedString> {
    match balance {
        Some(Balance::Credits(credits)) => credits.balance,
        _ => None,
    }
}

fn window(percent: u8, kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: None,
        label: None,
        kind,
        short_of_full: false,
    }
}

/// An app-server answer that lacks nothing.
fn complete() -> Answer {
    Answer {
        session: Some(window(50, WindowKind::Session)),
        weekly: None,
        monthly: None,
        plan: Some("plus".into()),
        credits: Some(None),
        resets: Some(crate::usage_resets::ResetCredits {
            count: 0,
            next_expires_at: None,
        }),
    }
}

fn refused(words: &str) -> Unavailable {
    Unavailable::Failed(format!("codex refused the request: {words}").into())
}

/// A Codex that is there and did not answer.
fn silent() -> Unavailable {
    Unavailable::Failed("codex app-server did not answer in time".into())
}

const SIGN_IN_AGAIN: &str = "Please log out and sign in again";
const API_KEY_WORDS: &str = "chatgpt authentication required to read rate limits";
const UPSTREAM_401: &str =
    "failed to fetch codex rate limits: GET https://x/backend-api/wham/usage failed: 401";

/// A home with a made-up sign-in, and the token in it.
fn home() -> (tempfile::TempDir, String) {
    let access = token("read", None);
    (home_with(&signed_in(&access)), access)
}

async fn ordered(
    home: &tempfile::TempDir,
    managed: bool,
    backend: &Backend,
    app_server: Result<Answer, Unavailable>,
) -> Result<Reading, Unavailable> {
    let at = Source::Local(home.path().to_path_buf());
    read(&at, managed, backend, async { app_server }).await
}

fn outcome(result: Result<Reading, Unavailable>) -> Outcome {
    Outcome::from_codex(result, None)
}

fn percents(result: &Result<Reading, Unavailable>) -> Vec<u8> {
    result
        .as_ref()
        .map(|reading| {
            reading
                .windows
                .iter()
                .map(|window| window.percent)
                .collect()
        })
        .unwrap_or_default()
}

#[gpui::test]
async fn a_home_with_no_sign_in_starts_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let empty = tempfile::tempdir().expect("a temp dir");
    let started = AtomicBool::new(false);
    let at = Source::Local(empty.path().to_path_buf());

    let result = read(&at, false, &server.backend(cx), async {
        started.store(true, Ordering::SeqCst);
        Ok(complete())
    })
    .await;

    let Outcome::Clear(failure) = outcome(result) else {
        panic!("nothing of an earlier sign-in stays");
    };
    assert_eq!(failure.kind, FailureKind::MissingCredentials);
    assert_eq!(failure.message.as_str(), "Codex not signed in");
    assert!(!started.load(Ordering::SeqCst));
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn a_sign_in_that_cannot_be_looked_at_keeps_the_numbers(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let at = Source::Local(PathBuf::from("made\0up"));
    let started = AtomicBool::new(false);

    let result = read(&at, false, &server.backend(cx), async {
        started.store(true, Ordering::SeqCst);
        Ok(complete())
    })
    .await;

    assert_eq!(outcome(result).kept(), Some(FailureKind::Unknown));
    assert!(!started.load(Ordering::SeqCst));
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn an_answer_that_lacks_nothing_sends_no_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let result = ordered(&home, false, &server.backend(cx), Ok(complete())).await;
    assert_eq!(percents(&result), [50]);
    assert_eq!(server.requests(), 0);
}

/// The token goes out for windows alone, as Orca sends it.
#[gpui::test]
async fn a_missing_plan_or_credits_alone_sends_no_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let lacking = Answer {
        plan: None,
        credits: None,
        ..complete()
    };

    let result = ordered(&home, false, &server.backend(cx), Ok(lacking)).await;

    let reading = result.expect("a reading");
    assert_eq!(reading.windows, [window(50, WindowKind::Session)]);
    assert_eq!((reading.plan, reading.balance), (None, None));
    assert_eq!(server.requests(), 0);
}

/// A server whose reply about the reset credits is `resets`.
fn with_reset_credits(status: u16, resets: &'static str) -> crate::usage_test_server::Server {
    crate::usage_test_server::Server::new(move |sent| {
        if sent.url.ends_with("/wham/rate-limit-reset-credits") {
            crate::usage_test_server::answer(status, resets)
        } else {
            crate::usage_test_server::answer(200, r#"{"plan_type":"pro"}"#)
        }
    })
}

fn asking(server: &crate::usage_test_server::Server, cx: &TestAppContext) -> Backend {
    Backend {
        http_client: server.client.clone(),
        executor: cx.executor(),
        guard: CodexGuard::default(),
    }
}

fn resets_left(result: Result<Reading, Unavailable>) -> Option<(u32, bool)> {
    let left = result.expect("a reading").resets?.left()?;
    Some((left.count, left.next_expires_at.is_some()))
}

const TWO_RESETS: &str = r#"{"available_count":2,"credits":[{"status":"available","expires_at":"2099-01-01T00:00:00Z"}]}"#;

#[gpui::test]
async fn reset_credits_an_answer_leaves_out_are_asked_for(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let left_out = |resets| Answer {
        resets,
        ..complete()
    };
    let undated = Some(crate::usage_resets::ResetCredits {
        count: 1,
        next_expires_at: None,
    });
    for (stated, status, left) in [
        (None, 200, Some((2, true))),
        (undated, 200, Some((2, true))),
        // One that cannot be had takes nothing away.
        (None, 500, None),
        (undated, 403, Some((1, false))),
    ] {
        let server = with_reset_credits(status, TWO_RESETS);
        let answer = Ok(left_out(stated));
        let result = ordered(&home, false, &asking(&server, cx), answer).await;
        assert_eq!(percents(&result), [50]);
        assert_eq!(resets_left(result), left, "{stated:?} {status}");
        let sent = server.sent();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].is_marked_secret("authorization"));
    }
}

#[test]
fn the_app_server_s_reset_credits_are_in_its_answer() {
    let answer = parse_answer(
        r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":100}},
            "rateLimitResetCredits":{"availableCount":3,"nextExpiresAt":4102444800}}}"#,
    )
    .expect("an answer");
    assert_eq!(answer.resets.map(|resets| resets.count), Some(3));
    assert!(!answer.lacks_resets());
}

#[gpui::test]
async fn an_answer_with_no_session_takes_the_endpoint_s_windows_plan_and_credits(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let weekly_only = Answer {
        session: None,
        weekly: Some(window(20, WindowKind::Weekly)),
        plan: None,
        credits: None,
        ..complete()
    };

    let result = ordered(&home, false, &server.backend(cx), Ok(weekly_only)).await;

    assert_eq!(percents(&result), [12, 34]);
    let reading = result.expect("a reading");
    assert_eq!(reading.plan, Some("pro".into()));
    assert_eq!(
        reading.balance,
        Some(Balance::Credits(Credits {
            balance: Some("12.50".into()),
            unlimited: false
        }))
    );
    assert_eq!(server.requests(), 1);
}

#[gpui::test]
async fn a_supplement_that_fails_leaves_the_answer_as_it_was(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let lacking = || Answer {
        session: None,
        weekly: Some(window(20, WindowKind::Weekly)),
        ..complete()
    };
    for status in [401, 429, 500] {
        let server = Server::answering(status, "");
        let result = ordered(&home, false, &server.backend(cx), Ok(lacking())).await;
        assert_eq!(percents(&result), [20], "{status}");
        assert_eq!(server.requests(), 1);
    }
}

#[gpui::test]
async fn the_endpoint_answers_when_the_app_server_cannot(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    for failure in [silent(), Unavailable::Unreadable("codex answered".into())] {
        let server = Server::answering(200, REPLY);
        let result = ordered(&home, false, &server.backend(cx), Err(failure.clone())).await;
        assert_eq!(percents(&result), [12, 34], "{failure:?}");
    }
}

/// Orca asks the endpoint for a Codex that failed, never for one that is not
/// there (`codex-rpc-rate-limit-probe.ts`: a missing binary is "unavailable",
/// which `supplementCodexUsageWindows` hands back untouched).
#[gpui::test]
async fn a_codex_that_is_not_installed_never_sends_the_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    for managed in [false, true] {
        let server = Server::answering(200, REPLY);
        let mut backend = server.backend(cx);
        backend.guard = backend.guard.for_read(true);
        let result = ordered(&home, managed, &backend, Err(Unavailable::NotInstalled)).await;
        assert_eq!(result, Err(Unavailable::NotInstalled), "{managed}");
        assert_eq!(server.requests(), 0, "{managed}");
    }
}

#[gpui::test]
async fn when_both_fail_the_app_server_s_failure_is_kept(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let failure = Unavailable::Failed("codex app-server closed without answering".into());
    for (status, body) in [(500, ""), (403, ""), (200, "{}"), (302, "")] {
        let server = Server::answering(status, body);
        let result = ordered(&home, false, &server.backend(cx), Err(failure.clone())).await;
        assert_eq!(result, Err(failure.clone()), "{status}");
        assert_eq!(server.requests(), 1);
    }
}

/// Orca hands these two on even though the app-server failed too: they say
/// how long to wait, or what would repair it.
#[gpui::test]
async fn a_rate_limit_or_a_refused_token_at_the_endpoint_is_said(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let server = Server::with_headers(429, "", vec![("retry-after", "600".to_string())]);
    let result = ordered(&home, false, &server.backend(cx), Err(silent())).await;
    let Outcome::Keep(failure) = outcome(result) else {
        panic!("a rate limit keeps the numbers");
    };
    assert_eq!(failure.kind, FailureKind::RateLimited);
    assert!(failure.retry_at.is_some_and(|at| at > Utc::now()));

    let server = Server::answering(401, "");
    let result = ordered(&home, false, &server.backend(cx), Err(silent())).await;
    assert_eq!(outcome(result).cleared(), Some(FailureKind::StaleToken));

    let server = Server::answering(200, REPLY);
    let expired = home_with(&signed_in(&token("old", Some(1_000))));
    let result = ordered(&expired, false, &server.backend(cx), Err(silent())).await;
    assert_eq!(result, Err(silent()), "an expired token is not sent");
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn a_host_that_could_not_be_asked_is_sent_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let result = ordered(
        &home,
        false,
        &server.backend(cx),
        Err(Unavailable::HostUnavailable),
    )
    .await;
    assert_eq!(result, Err(Unavailable::HostUnavailable));
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn a_refused_sign_in_of_codex_s_own_home_stays_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let result = ordered(
        &home,
        false,
        &server.backend(cx),
        Err(refused(SIGN_IN_AGAIN)),
    )
    .await;
    assert_eq!(outcome(result).cleared(), Some(FailureKind::StaleToken));
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn an_account_zode_keeps_may_still_answer_over_http(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let failure = || refused(SIGN_IN_AGAIN);

    let server = Server::answering(200, REPLY);
    let result = ordered(&home, true, &server.backend(cx), Err(failure())).await;
    assert_eq!(percents(&result), [12, 34]);

    let server = Server::answering(429, "");
    let result = ordered(&home, true, &server.backend(cx), Err(failure())).await;
    assert_eq!(outcome(result).kept(), Some(FailureKind::RateLimited));

    for status in [401, 500] {
        let server = Server::answering(status, "");
        let result = ordered(&home, true, &server.backend(cx), Err(failure())).await;
        assert_eq!(result, Err(failure()), "{status}");
    }
}

#[gpui::test]
async fn an_api_key_login_has_no_usage_to_ask_for(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let api_key = home_with(r#"{"OPENAI_API_KEY":"made-up-key"}"#);
    for managed in [false, true] {
        let result = ordered(
            &api_key,
            managed,
            &server.backend(cx),
            Err(refused(API_KEY_WORDS)),
        )
        .await;
        let Outcome::Clear(failure) = outcome(result) else {
            panic!("no numbers for an API key");
        };
        assert_eq!(failure.kind, FailureKind::UsageUnavailable);
        assert!(failure.api_key_billing);
    }
    assert_eq!(server.requests(), 0);
}

/// Codex saved some ChatGPT logins as key logins once; signing in again is
/// what repairs those.
#[gpui::test]
async fn a_chatgpt_sign_in_taken_for_a_key_is_signed_out(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(500, "");
    let (home, _) = home();
    let result = ordered(
        &home,
        false,
        &server.backend(cx),
        Err(refused(API_KEY_WORDS)),
    )
    .await;
    let Outcome::Clear(failure) = outcome(result) else {
        panic!("signed out");
    };
    assert_eq!(failure.kind, FailureKind::StaleToken);
    assert!(!failure.api_key_billing);
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn a_401_from_the_app_server_holds_the_token_at_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let mut backend = server.backend(cx);

    let result = ordered(&home, false, &backend, Err(refused(UPSTREAM_401))).await;
    assert_eq!(outcome(result).cleared(), Some(FailureKind::StaleToken));
    let result = ordered(&home, false, &backend, Err(silent())).await;
    assert_eq!(result, Err(silent()));
    assert_eq!(server.requests(), 0);

    backend.guard = backend.guard.for_read(true);
    let result = ordered(&home, false, &backend, Err(refused(UPSTREAM_401))).await;
    assert_eq!(percents(&result), [12, 34], "a person asked");
    assert_eq!(server.requests(), 1);
}

/// The app-server's answer with no session and no month, which has the
/// endpoint asked.
fn weekly_only() -> Answer {
    Answer {
        session: None,
        weekly: Some(window(20, WindowKind::Weekly)),
        ..complete()
    }
}

/// A backend whose token the endpoint has refused `times` times, through
/// reads whose app-server was fine.
async fn refused_at_the_endpoint(
    times: usize,
    home: &tempfile::TempDir,
    server: &Server,
    cx: &mut TestAppContext,
) -> Backend {
    let backend = server.backend(cx);
    for _ in 0..times {
        ordered(home, false, &backend, Ok(weekly_only()))
            .await
            .expect("a reading");
    }
    assert_eq!(server.requests(), times);
    backend
}

/// The same backend, for a read a person asked for.
fn pressed(backend: &Backend) -> Backend {
    Backend {
        http_client: backend.http_client.clone(),
        executor: backend.executor.clone(),
        guard: backend.guard.for_read(true),
    }
}

/// M1: a press has one try for both ways of asking, and an app-server that
/// reached the provider has had it.
#[gpui::test]
async fn a_press_sends_no_refused_token_after_the_app_server_reached_the_provider(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let status = |status: u16| {
        refused(&format!(
            "failed to fetch codex rate limits: GET https://x/usage failed: {status}"
        ))
    };
    for failure in [status(401), status(429), status(503), silent()] {
        let server = Server::answering(401, "");
        let backend = refused_at_the_endpoint(3, &home, &server, cx).await;

        let result = ordered(&home, false, &pressed(&backend), Err(failure.clone())).await;

        assert!(result.is_err(), "{failure:?}");
        assert_eq!(server.requests(), 3, "{failure:?}");
    }
}

/// M1: nothing reached the provider, so the press still has its try.
#[gpui::test]
async fn a_press_keeps_its_try_when_codex_reached_nobody(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    for failure in [
        Unavailable::Failed("codex app-server closed without answering".into()),
        refused("error sending request for url (https://x)"),
    ] {
        let server = Server::answering(401, "");
        let backend = refused_at_the_endpoint(3, &home, &server, cx).await;

        let result = ordered(&home, false, &pressed(&backend), Err(failure.clone())).await;

        assert!(result.is_err(), "{failure:?}");
        assert_eq!(server.requests(), 4, "{failure:?}");
    }
}

/// M1: under three refusals the token is not held, whatever the app-server met.
#[gpui::test]
async fn a_press_sends_a_token_refused_twice_whatever_the_app_server_met(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    let server = Server::answering(401, "");
    let backend = refused_at_the_endpoint(2, &home, &server, cx).await;

    ordered(&home, false, &pressed(&backend), Err(refused(UPSTREAM_401)))
        .await
        .expect_err("the endpoint refuses it again");

    assert_eq!(server.requests(), 3);
}

/// M1: an app-server that was being held spends the press's try to get as far
/// as an answer, so the endpoint is sent nothing on top.
#[gpui::test]
async fn a_held_app_server_that_answers_has_had_the_press_s_try(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();

    // Held by its own 401.
    let server = Server::answering(401, "");
    let backend = refused_at_the_endpoint(3, &home, &server, cx).await;
    ordered(&home, false, &backend, Err(refused(UPSTREAM_401)))
        .await
        .expect_err("held");
    ordered(&home, false, &pressed(&backend), Ok(weekly_only()))
        .await
        .expect("a reading");
    assert_eq!(server.requests(), 3, "a 401");

    // Held by three answers that never came, each with a refusal beside it.
    let server = Server::answering(401, "");
    let backend = server.backend(cx);
    for _ in 0..3 {
        ordered(&home, false, &backend, Err(silent()))
            .await
            .expect_err("both failed");
    }
    assert_eq!(server.requests(), 3);
    ordered(&home, false, &pressed(&backend), Ok(weekly_only()))
        .await
        .expect("a reading");
    assert_eq!(server.requests(), 3, "three silences");

    // Never held: the press's try is the endpoint's.
    let server = Server::answering(401, "");
    let backend = refused_at_the_endpoint(3, &home, &server, cx).await;
    ordered(&home, false, &pressed(&backend), Ok(weekly_only()))
        .await
        .expect("a reading");
    assert_eq!(server.requests(), 4, "never held");
}

/// L2: a hold on a token that has since been replaced is over with the first
/// good read of the new one, which is the last to open the sign-in for it.
#[gpui::test]
async fn a_hold_on_a_replaced_token_stops_the_sign_in_being_read(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let host = Arc::new(FileHost::new(home.path()));
    let at = Source::Host(crate::codex_host::HostHome::of(host.clone()));
    let backend = server.backend(cx);
    let scripts = || host.asked.lock().expect("not poisoned").len();
    read(&at, false, &backend, async { Err(refused(UPSTREAM_401)) })
        .await
        .expect_err("held");

    std::fs::write(
        home.path().join("auth.json"),
        signed_in(&token("signed in again", None)),
    )
    .expect("a temp file");
    for opened in [2, 1] {
        let before = scripts();
        read(&at, false, &backend, async { Ok(complete()) })
            .await
            .expect("a reading");
        assert_eq!(scripts() - before, opened);
    }
}

fn wanted(cache: Option<crate::usage_cache::UsageCache>) -> Wanted {
    Wanted {
        claude: Ask::Skip,
        codex: Ask::Read,
        local_shown: Vec::new(),
        local_due: Vec::new(),
        handed: Vec::new(),
        cursor_keychain: false,
        cache,
        prompts: Default::default(),
        holds: Default::default(),
        resets: Default::default(),
        watch: Default::default(),
        codex_guard: CodexGuard::default(),
    }
}

async fn codex_part(
    target: FetchTarget,
    wanted: Wanted,
    server: &Server,
    cx: &mut TestAppContext,
) -> Outcome {
    read_parts(target, wanted, server.client.clone(), cx.executor())
        .filter_map(|part| {
            futures::future::ready(match part {
                Part::Codex { outcome, .. } => Some(outcome),
                _ => None,
            })
        })
        .collect::<Vec<_>>()
        .await
        .pop()
        .expect("Codex answered")
}

/// A test has no business with the user's own sign-in, so without files of
/// its own it finds none.
#[gpui::test]
async fn a_test_without_files_of_its_own_reads_no_sign_in(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let outcome = codex_part(FetchTarget::ThisMachine, wanted(None), &server, cx).await;
    assert_eq!(outcome.cleared(), Some(FailureKind::MissingCredentials));
    assert_eq!(server.requests(), 0);
}

/// The host form of `a_codex_that_is_not_installed_never_sends_the_token`:
/// the sign-in file is not even read there.
#[gpui::test]
async fn a_host_with_no_codex_is_not_asked_for_its_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let host = Arc::new(FileHost::new(home.path()));
    let target = FetchTarget::Host {
        label: "Ubuntu-22.04".into(),
        connection: "Ubuntu-22.04".into(),
        host: gpui::Task::ready(Ok(host.clone())),
    };

    let outcome = codex_part(target, wanted(None), &server, cx).await;

    assert_eq!(outcome.cleared(), Some(FailureKind::CliUnavailable));
    assert_eq!(server.requests(), 0);
    let asked = host.asked.lock().expect("not poisoned").clone();
    let programs: Vec<&str> = asked.iter().map(|(program, _)| program.as_str()).collect();
    assert_eq!(
        programs,
        ["sh", "codex"],
        "presence, then codex, and no read of the file"
    );
}

#[gpui::test]
async fn a_host_whose_codex_fails_answers_with_its_own_sign_in(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, access) = home();
    let target = FetchTarget::Host {
        label: "Ubuntu-22.04".into(),
        connection: "Ubuntu-22.04".into(),
        host: gpui::Task::ready(Ok(Arc::new(
            FileHost::new(home.path()).with_a_codex_that_fails(),
        ))),
    };

    let outcome = codex_part(target, wanted(None), &server, cx).await;

    let Outcome::Windows(reading) = outcome else {
        panic!("the endpoint's numbers: {outcome:?}");
    };
    assert_eq!(reading.plan, Some("pro".into()));
    let seen = server.seen.lock().expect("not poisoned")[0].clone();
    assert_eq!(
        seen.header("Authorization"),
        Some(format!("Bearer {access}").as_str())
    );
}

#[gpui::test]
async fn neither_a_failure_nor_the_log_ever_holds_the_token(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    cx.executor().allow_parking();
    let (home, access) = home();
    let echo = format!(r#"{{"error":"Bearer {access} {ACCOUNT}"}}"#);
    let mut said = Vec::new();
    for status in [200, 302, 401, 403, 429, 500] {
        let server = Server::answering(status, &echo);
        let backend = server.backend(cx);
        for _ in 0..4 {
            let result = ordered(&home, true, &backend, Err(silent())).await;
            said.push(format!("{result:?} {:?}", outcome(result.clone())));
        }
    }
    let broken = home_with(&format!(r#"{{"tokens":{{"access_token":"{access}""#));
    let server = Server::answering(200, REPLY);
    let result = ordered(
        &broken,
        true,
        &server.backend(cx),
        Err(refused(SIGN_IN_AGAIN)),
    )
    .await;
    said.push(format!("{result:?}"));

    log::info!("codex secrecy test: the control line");
    let log = crate::test_support::captured_log();
    assert!(
        log.iter().any(|line| line.contains("the control line")),
        "the log was not captured"
    );
    let secrets = [access.as_str(), ACCOUNT, "made-up-refresh-token"];
    for line in said.iter().chain(&log) {
        for secret in secrets {
            assert!(!line.contains(secret), "{secret} is in {line}");
        }
    }
}

/// M2: an expired token says nothing of a Codex that was there and failed.
#[gpui::test]
async fn an_expired_token_does_not_hide_what_the_app_server_failed_at(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let expired = home_with(&signed_in(&token("old", Some(1_000))));
    for failure in [
        refused("error sending request for url (https://x)"),
        Unavailable::Failed("codex app-server did not answer in time".into()),
    ] {
        let result = ordered(&expired, false, &server.backend(cx), Err(failure.clone())).await;
        assert_eq!(result, Err(failure));
    }
    assert_eq!(server.requests(), 0);
}

/// An app-server reply with a plan and credits and no window.
const NO_WINDOWS: &str = r#"{"id":2,"result":{"rateLimits":{"primary":null,"secondary":null,
    "planType":"team","credits":{"hasCredits":true,"unlimited":false,"balance":"3"}}}}"#;

/// M4
#[gpui::test]
async fn a_reply_with_no_windows_is_a_good_one_the_endpoint_may_add_to(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (home, _) = home();
    for status in [401, 429, 500] {
        let server = Server::answering(status, "");
        let result = ordered(&home, false, &server.backend(cx), parse_answer(NO_WINDOWS)).await;
        let Outcome::Windows(reading) = outcome(result) else {
            panic!("{status} takes nothing from a good reply");
        };
        assert!(reading.windows.is_empty());
        assert_eq!(reading.plan, Some("team".into()), "{status}");
        assert_eq!(credit_count(reading.balance), Some("3".into()));
        assert_eq!(server.requests(), 1);
    }

    let server = Server::answering(200, REPLY);
    let result = ordered(&home, false, &server.backend(cx), parse_answer(NO_WINDOWS)).await;
    assert_eq!(percents(&result), [12, 34]);
    let reading = result.expect("a reading");
    assert_eq!(
        reading.plan,
        Some("pro".into()),
        "the endpoint's name for it"
    );
}

/// M4: nor does a reply in a shape this build does not know read as signed out.
#[gpui::test]
async fn a_reply_that_cannot_be_read_is_not_called_signed_out(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(401, "");
    let (home, _) = home();
    let unreadable = Unavailable::Unreadable("codex answered".into());
    let result = ordered(&home, false, &server.backend(cx), Err(unreadable.clone())).await;
    assert_eq!(result, Err(unreadable));
    assert_eq!(server.requests(), 1);
}

/// L1
#[test]
fn a_count_the_app_server_writes_with_a_decimal_point_is_read() {
    let windows = parse_windows(
        r#"{"id":2,"result":{"rateLimits":{
            "primary":{"usedPercent":5.0,"windowDurationMins":10080.0,"resetsAt":4102444800.0}}}}"#,
    )
    .expect("a reply");
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].kind, WindowKind::Weekly);
    assert_eq!(
        windows[0].resets_at.map(|at| at.timestamp()),
        Some(4_102_444_800)
    );

    let windows = parse_windows(
        r#"{"id":2,"result":{"rateLimits":{
            "individualLimit":{"remainingPercent":40,"resetsAt":4102444800.0}}}}"#,
    )
    .expect("a reply");
    assert_eq!(
        windows[0].resets_at.map(|at| at.timestamp()),
        Some(4_102_444_800)
    );
}

fn keyring_home(store: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("a temp dir");
    std::fs::write(
        home.path().join("config.toml"),
        format!("model = \"made-up\"\ncli_auth_credentials_store = \"{store}\"\n"),
    )
    .expect("a temp file");
    home
}

/// M3: the keyring is never opened, and the app-server, which can, still answers.
#[gpui::test]
async fn a_sign_in_kept_in_the_keyring_is_left_to_the_app_server(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    for store in ["keyring", "auto"] {
        let home = keyring_home(store);
        let result = ordered(&home, false, &server.backend(cx), Ok(complete())).await;
        assert_eq!(percents(&result), [50], "{store}");

        let weekly_only = Answer {
            session: None,
            weekly: Some(window(20, WindowKind::Weekly)),
            ..complete()
        };
        let result = ordered(&home, true, &server.backend(cx), Ok(weekly_only)).await;
        assert_eq!(percents(&result), [20], "{store}");

        for failure in [Unavailable::NotInstalled, silent(), refused(SIGN_IN_AGAIN)] {
            let result = ordered(&home, true, &server.backend(cx), Err(failure.clone())).await;
            assert_eq!(result, Err(failure), "{store}");
        }
    }
    assert_eq!(server.requests(), 0);
}

#[gpui::test]
async fn a_home_that_keeps_its_sign_in_in_a_file_and_has_none_is_signed_out(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let broken = tempfile::tempdir().expect("a temp dir");
    std::fs::write(broken.path().join("config.toml"), "not = = toml").expect("a temp file");
    for home in [keyring_home("file"), keyring_home("ephemeral"), broken] {
        let result = ordered(&home, false, &server.backend(cx), Ok(complete())).await;
        assert_eq!(result, Err(Unavailable::NotSignedIn));
    }
    assert_eq!(server.requests(), 0);
}

/// M3 on a host, and H2: all that runs there is of one Codex home.
#[gpui::test]
async fn a_host_is_asked_about_one_codex_home_throughout(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let host = Arc::new(FileHost::new(home.path()).with_a_codex_that_fails());
    let target = FetchTarget::Host {
        label: "Ubuntu-22.04".into(),
        connection: "Ubuntu-22.04".into(),
        host: gpui::Task::ready(Ok(host.clone())),
    };

    codex_part(target, wanted(None), &server, cx).await;

    let asked = host.asked.lock().expect("not poisoned").clone();
    let programs: Vec<&str> = asked.iter().map(|(program, _)| program.as_str()).collect();
    assert_eq!(programs, ["sh", "codex", "sh"]);
    for (program, env) in &asked {
        assert_eq!(
            env,
            &[(
                "CODEX_HOME".to_string(),
                "/home/made-up/.codex-work".to_string()
            )],
            "{program}"
        );
    }
}

#[gpui::test]
async fn a_host_that_keeps_the_sign_in_in_its_keyring_asks_its_app_server(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let home = keyring_home("keyring");
    let host = Arc::new(FileHost::new(home.path()));
    let target = FetchTarget::Host {
        label: "Ubuntu-22.04".into(),
        connection: "Ubuntu-22.04".into(),
        host: gpui::Task::ready(Ok(host.clone())),
    };

    let outcome = codex_part(target, wanted(None), &server, cx).await;

    assert_eq!(outcome.cleared(), Some(FailureKind::CliUnavailable));
    assert_eq!(server.requests(), 0);
    let asked = host.asked.lock().expect("not poisoned").clone();
    let programs: Vec<&str> = asked.iter().map(|(program, _)| program.as_str()).collect();
    assert_eq!(programs, ["sh", "codex"]);
}

/// L2
#[gpui::test]
async fn a_good_app_server_read_lifts_the_hold_its_401_put(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(200, REPLY);
    let (home, _) = home();
    let backend = server.backend(cx);
    ordered(&home, false, &backend, Err(refused(UPSTREAM_401)))
        .await
        .expect_err("held");
    assert_eq!(server.requests(), 0);

    ordered(&home, false, &backend, Ok(complete()))
        .await
        .expect("a reading");
    let result = ordered(&home, false, &backend, Err(silent())).await;

    assert_eq!(percents(&result), [12, 34]);
    assert_eq!(server.requests(), 1);
}

/// L2: what the endpoint refused, the app-server's good read says nothing of,
/// or a token it refuses would be sent with every read.
#[gpui::test]
async fn a_good_app_server_read_does_not_lift_the_endpoint_s_refusals(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = Server::answering(401, "");
    let (home, _) = home();
    let backend = server.backend(cx);
    let weekly_only = || Answer {
        session: None,
        weekly: Some(window(20, WindowKind::Weekly)),
        ..complete()
    };
    for _ in 0..6 {
        let result = ordered(&home, false, &backend, Ok(weekly_only())).await;
        assert_eq!(percents(&result), [20]);
    }
    assert_eq!(server.requests(), 3);

    // Nor when the app-server's own hold comes and goes on the same token.
    ordered(&home, false, &backend, Err(refused(UPSTREAM_401)))
        .await
        .expect_err("held");
    ordered(&home, false, &backend, Ok(weekly_only()))
        .await
        .expect("a reading");
    assert_eq!(server.requests(), 3);
}
