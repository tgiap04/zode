use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use gpui::{AppContext as _, TestAppContext};
use http_client::{FakeHttpClient, HttpClient, RedirectPolicy, Response};
use rusqlite::Connection;

use super::*;
use crate::{
    opencode_go_keys::{data_directory, key_from_auth_file, key_from_database},
    usage_machine::{Machine, Saved},
    usage_test_server::{Answer, Server, answer, handed},
};

const SAVED_KEY: &str = "sk-made-up-saved";

const REPLY: &str = r#"{"usage":{
    "rolling":{"percent":12.5,"resetsAt":"2026-11-27T00:00:00.000Z"},
    "weekly":{"percent":40,"resetsAt":"2026-12-01T00:00:00.000Z"},
    "monthly":{"percent":7,"resetsAt":"2026-12-26T00:00:00.000Z"}}}"#;

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&Utc))
        .unwrap()
}

#[test]
fn a_reply_maps_rolling_weekly_and_monthly_onto_windows() {
    let window = |percent, resets_at: &str, kind| UsageWindow {
        percent,
        resets_at: Some(at(resets_at)),
        label: None,
        kind,
        short_of_full: false,
    };
    assert_eq!(
        parse_usage(REPLY),
        Some(vec![
            window(13, "2026-11-27T00:00:00Z", WindowKind::Session),
            window(40, "2026-12-01T00:00:00Z", WindowKind::Weekly),
            window(7, "2026-12-26T00:00:00Z", WindowKind::Span(MONTH)),
        ])
    );
    assert_eq!(
        parse_usage(r#"{"usage":{"rolling":{"percent":150},"weekly":{"percent":-3}}}"#).map(
            |windows| windows
                .iter()
                .map(|window| window.percent)
                .collect::<Vec<_>>()
        ),
        Some(vec![100, 0]),
        "clamped, and the month is optional"
    );
    assert_eq!(
        parse_usage(r#"{"usage":{"weekly":{"percent":40}}}"#),
        None,
        "the rolling window is part of every Go reply"
    );
}

#[test]
fn replies_map_onto_outcomes_without_echoing_the_body() {
    assert!(matches!(
        outcome_for_reply(200, false, REPLY),
        Outcome::Windows(_)
    ));
    for (status, is_html, body, kind, message) in [
        (
            200,
            true,
            "<html>sign in</html>",
            FailureKind::StaleToken,
            "The OpenCode Go API key was rejected. Run /connect in OpenCode, or replace the key \
             in Settings.",
        ),
        (
            200,
            false,
            "not json",
            FailureKind::Parse,
            "Could not parse OpenCode Go usage response",
        ),
        (
            403,
            false,
            r#"{"error":{"type":"EntitlementError"}}"#,
            FailureKind::NoSubscription,
            "This OpenCode account has no OpenCode Go subscription. Subscribe at opencode.ai to \
             see Go usage.",
        ),
        (
            401,
            false,
            r#"{"error":{"type":"AuthError","message":"bad key sk-123"}}"#,
            FailureKind::StaleToken,
            "The OpenCode Go API key was rejected. Run /connect in OpenCode, or replace the key \
             in Settings.",
        ),
        (
            429,
            false,
            "",
            FailureKind::RateLimited,
            "OpenCode Go usage request failed (429)",
        ),
        (
            503,
            false,
            "upstream sk-123",
            FailureKind::Server,
            "OpenCode Go usage request failed (503)",
        ),
    ] {
        let Outcome::Keep(failure) = outcome_for_reply(status, is_html, body) else {
            panic!("{status} {body} keeps what is on screen");
        };
        assert_eq!(failure.kind, kind, "{status} {body}");
        assert_eq!(failure.message.as_str(), message, "{status} {body}");
    }
}

fn database(path: &Path) {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "create table credential (id text primary key, integration_id text, label text not null, \
             value text not null, active integer, time_created integer not null, time_updated integer not null);
             insert into credential values ('a', 'opencode', 'console', '{\"type\":\"oauth\",\"access\":\"console\"}', 1, 3, 3);
             insert into credential values ('b', 'opencode-go', 'old', '{\"type\":\"key\",\"key\":\"old-key\"}', 0, 1, 1);
             insert into credential values ('c', 'opencode-go', 'new', '{\"type\":\"key\",\"key\":\" database-key \"}', 1, 2, 2);",
        )
        .unwrap();
}

#[test]
fn the_go_key_comes_from_the_database_then_auth_json() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    database(&path);
    assert_eq!(
        key_from_database(&path).as_deref().map(String::as_str),
        Some("database-key"),
        "the active key, trimmed; never the console sign-in"
    );
    assert!(key_from_database(&directory.path().join("missing.db")).is_none());

    assert_eq!(
        key_from_auth_file(r#"{"opencode-go":{"type":"api","key":"file-key"}}"#)
            .as_deref()
            .map(String::as_str),
        Some("file-key")
    );
    assert!(key_from_auth_file(r#"{"anthropic":{"type":"api","key":"x"}}"#).is_none());

    assert_eq!(
        data_directory(Path::new("/home/someone"), |_| None),
        PathBuf::from("/home/someone/.local/share/opencode")
    );
}

/// Which key is sent with every place that can hold one filled, or not.
struct Sources {
    saved: bool,
    database: bool,
    inline: Option<&'static str>,
    file: bool,
    variable: bool,
}

const ALL_SOURCES: Sources = Sources {
    saved: true,
    database: true,
    inline: Some(r#"{"opencode-go":{"type":"api","key":"inline-key"}}"#),
    file: true,
    variable: true,
};

fn filled(home: &Path, sources: &Sources) -> Handed {
    let data = home.join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&data).unwrap();
    if sources.database {
        database(&data.join("opencode.db"));
    }
    if sources.file {
        std::fs::write(
            data.join("auth.json"),
            r#"{"opencode-go":{"type":"api","key":"file-key"}}"#,
        )
        .unwrap();
    }
    let mut variables = Vec::new();
    if let Some(inline) = sources.inline {
        variables.push(("OPENCODE_AUTH_CONTENT", inline));
    }
    if sources.variable {
        variables.push(("OPENCODE_API_KEY", " variable-key "));
    }
    let secrets: &[(&'static str, &str)] = if sources.saved {
        &[(API_KEY, SAVED_KEY)]
    } else {
        &[]
    };
    handed(Machine::test(home, &variables), secrets)
}

async fn read(server: &Server, handed: Handed, cx: &TestAppContext) -> Outcome {
    cx.background_spawn(fetch(server.reach(cx), handed)).await
}

#[gpui::test]
async fn the_key_is_the_first_of_saved_database_inline_file_and_variable(cx: &mut TestAppContext) {
    for (sources, key) in [
        (ALL_SOURCES, SAVED_KEY),
        (
            Sources {
                saved: false,
                ..ALL_SOURCES
            },
            "database-key",
        ),
        (
            Sources {
                saved: false,
                database: false,
                ..ALL_SOURCES
            },
            "inline-key",
        ),
        (
            Sources {
                saved: false,
                database: false,
                inline: None,
                ..ALL_SOURCES
            },
            "file-key",
        ),
        (
            Sources {
                saved: false,
                database: false,
                inline: Some(r#"{"anthropic":{"type":"api","key":"other"}}"#),
                ..ALL_SOURCES
            },
            "file-key",
        ),
        (
            Sources {
                saved: false,
                database: false,
                inline: None,
                file: false,
                variable: true,
            },
            "variable-key",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let server = Server::always(200, REPLY);

        let outcome = read(&server, filled(home.path(), &sources), cx).await;

        assert!(
            matches!(&outcome, Outcome::Windows(reading) if reading.windows.len() == 3),
            "{key}: {outcome:?}"
        );
        let sent = server.sent();
        assert_eq!(sent.len(), 1, "{key}");
        assert_eq!(sent[0].url, "https://opencode.ai/zen/go/v1/usage");
        assert_eq!(
            sent[0].header("authorization"),
            Some(&*format!("Bearer {key}"))
        );
        assert!(sent[0].is_marked_secret("authorization"));
        assert_eq!(
            sent[0].request.extensions().get::<RedirectPolicy>(),
            Some(&RedirectPolicy::NoFollow)
        );
    }
}

#[gpui::test]
async fn with_no_key_and_no_cookie_there_is_no_item_and_nothing_is_sent(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let server = Server::always(200, REPLY);
    let nothing = handed(Machine::test(home.path(), &[]), &[]);

    assert_eq!(read(&server, nothing, cx).await, Outcome::Absent);
    assert!(server.sent().is_empty());
}

#[gpui::test]
async fn a_saved_key_that_cannot_be_read_is_told_and_no_other_stands_in(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let server = Server::always(200, REPLY);
    let mut locked = filled(
        home.path(),
        &Sources {
            saved: false,
            ..ALL_SOURCES
        },
    );
    locked.saved = Saved(vec![(API_KEY, Err(()))]);

    let outcome = read(&server, locked, cx).await;

    assert_eq!(outcome.cleared(), Some(FailureKind::KeychainUnavailable));
    assert!(server.sent().is_empty());
}

/// A server that cannot be reached, and how often it was tried.
fn unreachable() -> (Arc<dyn HttpClient>, Arc<Mutex<usize>>) {
    let tries = Arc::new(Mutex::new(0));
    let counted = tries.clone();
    let client = FakeHttpClient::create(move |_| {
        *counted.lock().unwrap() += 1;
        async { Err::<Response<_>, _>(anyhow::anyhow!("reset while sending sk-made-up-saved")) }
    });
    (client, tries)
}

#[gpui::test]
async fn a_transport_error_is_tried_three_times_400ms_apart(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (client, tries) = unreachable();
    let reach = Reach {
        http_client: client,
        executor: cx.executor(),
        cursor_keychain: false,
    };
    let task = cx.background_spawn(fetch(
        reach,
        handed(Machine::test(home.path(), &[]), &[(API_KEY, SAVED_KEY)]),
    ));
    let pass = |milliseconds: u64| {
        cx.executor()
            .advance_clock(Duration::from_millis(milliseconds));
        cx.run_until_parked();
    };

    cx.run_until_parked();
    assert_eq!(*tries.lock().unwrap(), 1);
    pass(399);
    assert_eq!(*tries.lock().unwrap(), 1);
    pass(1);
    assert_eq!(*tries.lock().unwrap(), 2);
    pass(400);
    assert_eq!(*tries.lock().unwrap(), 3);
    pass(2000);
    assert_eq!(*tries.lock().unwrap(), 3);

    let Outcome::Keep(failure) = task.await else {
        panic!("the numbers stay");
    };
    assert_eq!(failure.kind, FailureKind::Network);
    assert_eq!(
        failure.message.as_str(),
        "OpenCode Go usage request failed (network error)"
    );
}

#[gpui::test]
async fn a_wait_asked_of_the_key_or_the_console_outlasts_the_other_s_failure(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    for (key_status, console_status, waits) in [
        (500, 429, true),
        (401, 429, true),
        (429, 500, true),
        (429, 401, true),
        (500, 503, false),
    ] {
        let server = Server::new(move |sent| {
            let status = if sent.url.ends_with("/zen/go/v1/usage") {
                key_status
            } else {
                console_status
            };
            Answer {
                retry_after: (status == 429).then_some("90"),
                ..answer(status, "")
            }
        });
        let handed = handed(
            Machine::test(home.path(), &[]),
            &[(API_KEY, SAVED_KEY), (COOKIE, "auth=made-up-auth")],
        );
        let before = Utc::now();

        let outcome = read(&server, handed, cx).await;

        let Outcome::Keep(failure) = outcome else {
            panic!("{key_status}/{console_status}: {outcome:?}");
        };
        assert_eq!(server.sent().len(), 2, "both are asked");
        let waited = failure.retry_at.map(|at| (at - before).num_seconds());
        if waits {
            assert_eq!(
                failure.kind,
                FailureKind::RateLimited,
                "{key_status}/{console_status}"
            );
            assert!(
                waited.is_some_and(|waited| (90..=91).contains(&waited)),
                "{key_status}/{console_status}: {waited:?}"
            );
        } else {
            assert_eq!(
                failure.message.as_str(),
                "OpenCode Go usage request failed (500)",
                "the key's failure is the one told"
            );
        }
    }
}

#[gpui::test]
async fn a_refusal_is_asked_once(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let server = Server::always(500, "internal");

    let outcome = read(
        &server,
        handed(Machine::test(home.path(), &[]), &[(API_KEY, SAVED_KEY)]),
        cx,
    )
    .await;

    assert_eq!(outcome.kept(), Some(FailureKind::Server));
    assert_eq!(server.sent().len(), 1);
}
