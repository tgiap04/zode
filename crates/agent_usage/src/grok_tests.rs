use std::{path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};

use super::*;
use crate::{
    FailureKind, Reading, UsageWindow, WindowKind,
    grok_auth::{self, Session},
    usage_cli::{Call, NotRun, Ran},
    usage_machine::{Machine, ReaderMemory},
    usage_test_cli::{FakePrograms, exited, printed},
    usage_test_server::{Answer, Server, answer, handed},
    zcode_credentials::tests::write,
};

const HELP: &str = "Usage: grok [options] [command]\n\nCommands:\n  usage     Show plan usage\n  sessions  Manage sessions\n";
const TOKEN: &str = "made-up-grok-token";
const CURSOR_TOKEN: &str = "made-up-cursor-token";
const CREDITS_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const DEFAULT_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing";
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

type Respond = dyn Fn(&Call) -> Result<Ran, NotRun> + Send + Sync;

fn at(offset: TimeDelta) -> String {
    (Utc::now() + offset).to_rfc3339()
}

fn entry(token: &str, lasts: TimeDelta) -> Value {
    json!({"key": token, "user_id": "made-up-user", "email": "sam@example.test", "expires_at": at(lasts)})
}

fn sign_in(home: &Path, entries: Value) {
    write(&home.join(".grok/auth.json"), entries.to_string());
}

fn signed_in(token: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    sign_in(
        home.path(),
        json!({"https://auth.x.ai::client": entry(token, TimeDelta::hours(1))}),
    );
    home
}

/// A `grok` that lists `usage` and `sessions` and answers the rest with `respond`.
fn cli(
    respond: impl Fn(&Call) -> Result<Ran, NotRun> + Send + Sync + 'static,
) -> Arc<FakePrograms> {
    with_help(HELP, Box::new(respond))
}

fn with_help(help: &'static str, respond: Box<Respond>) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(
        vec![("grok", "made-up/grok".into())],
        move |call| {
            if call.args == ["--help"] {
                printed(help)
            } else {
                respond(call)
            }
        },
    ))
}

fn idle_cli() -> Arc<FakePrograms> {
    cli(|_| printed(""))
}

fn given(home: &Path, programs: &Arc<FakePrograms>, variables: &[(&str, &str)]) -> Handed {
    handed(
        Machine::test(home, variables).with_programs(programs.programs()),
        &[],
    )
}

async fn read(server: &Server, handed: Handed, cx: &TestAppContext) -> Outcome {
    fetch(server.reach(cx), handed).await
}

fn reading(outcome: Outcome) -> Reading {
    match outcome {
        Outcome::Windows(reading) => reading,
        other => panic!("no reading: {other:?}"),
    }
}

fn kept(outcome: Outcome) -> (FailureKind, String) {
    match outcome {
        Outcome::Keep(failure) => (failure.kind, failure.message.to_string()),
        other => panic!("not kept: {other:?}"),
    }
}

fn weekly(percent: f64) -> Value {
    json!({"config": {"creditUsagePercent": percent, "billingPeriodEnd": "2099-01-08T00:00:00Z"}})
}

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

#[gpui::test]
async fn nothing_is_shown_without_the_cli_or_a_sign_in(cx: &mut TestAppContext) {
    let server = Server::always(200, weekly(1.0));

    // Signed in, but no `grok` to be found.
    let home = signed_in(TOKEN);
    let none = Arc::new(FakePrograms::default());
    let outcome = read(&server, given(home.path(), &none, &[]), cx).await;
    assert_eq!(outcome, Outcome::Absent);
    assert_eq!(none.looked_for(), ["grok"]);

    // `grok`, but never signed in.
    let empty = tempfile::tempdir().unwrap();
    let grok = idle_cli();
    let outcome = read(&server, given(empty.path(), &grok, &[]), cx).await;
    assert_eq!(outcome, Outcome::Absent);

    // Signed out, which leaves entries with no token.
    sign_in(
        empty.path(),
        json!({"https://auth.x.ai::client": {"key": ""}}),
    );
    let outcome = read(&server, given(empty.path(), &grok, &[]), cx).await;
    assert_eq!(outcome, Outcome::Absent);

    assert_eq!(server.sent().len(), 0);
    assert_eq!(grok.runs(), Vec::<String>::new());
}

#[gpui::test]
async fn a_missing_cli_is_looked_for_again_after_five_minutes(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let none = Arc::new(FakePrograms::default());
    let memory = ReaderMemory::default();
    let server = Server::always(200, weekly(1.0));
    let ask = async |cx: &mut TestAppContext| {
        let mut handed = given(home.path(), &none, &[]);
        handed.memory = memory.clone();
        read(&server, handed, cx).await;
        none.looked_for().len()
    };

    assert_eq!(ask(cx).await, 1);
    cx.executor().advance_clock(Duration::from_secs(5 * 60 - 1));
    assert_eq!(ask(cx).await, 1);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert_eq!(ask(cx).await, 2);
}

#[gpui::test]
async fn a_fresh_sign_in_asks_billing_as_the_cli_does(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(200, weekly(43.0));
    let grok = idle_cli();

    let reading = reading(read(&server, given(home.path(), &grok, &[]), cx).await);

    assert_eq!(
        reading.windows,
        [UsageWindow {
            percent: 43,
            resets_at: Some(instant("2099-01-08T00:00:00Z")),
            label: None,
            kind: WindowKind::Weekly,
            short_of_full: false,
        }]
    );
    assert_eq!(reading.plan, None);
    let sent = server.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, CREDITS_URL);
    assert_eq!(
        sent[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert!(sent[0].is_marked_secret("authorization"));
    assert_eq!(sent[0].header("x-xai-token-auth"), Some("xai-grok-cli"));
    assert_eq!(sent[0].header("x-userid"), Some("made-up-user"));
    assert_eq!(
        grok.runs(),
        Vec::<String>::new(),
        "a fresh token runs nothing"
    );
}

#[gpui::test]
async fn the_grok_home_variable_moves_the_sign_in(cx: &mut TestAppContext) {
    let home = signed_in("made-up-token-of-the-default-home");
    let other = tempfile::tempdir().unwrap();
    write(
        &other.path().join("auth.json"),
        json!({"https://auth.x.ai": entry("made-up-moved-token", TimeDelta::hours(1))}).to_string(),
    );
    let server = Server::always(200, weekly(1.0));
    let moved = other.path().to_str().unwrap();

    read(
        &server,
        given(home.path(), &idle_cli(), &[("GROK_HOME", moved)]),
        cx,
    )
    .await;

    assert_eq!(
        server.sent()[0].header("authorization"),
        Some("Bearer made-up-moved-token")
    );
}

#[gpui::test]
async fn the_xai_sign_in_wins_over_another_issuer_listed_first(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    sign_in(
        home.path(),
        json!({
            "https://sso.example.test::client": entry("made-up-other", TimeDelta::hours(1)),
            "https://auth.x.ai::old": entry("made-up-lapsed", TimeDelta::hours(-1)),
            "https://auth.x.ai::client": entry(TOKEN, TimeDelta::hours(1)),
        }),
    );
    let server = Server::always(200, weekly(1.0));
    read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
    assert_eq!(
        server.sent()[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    // With no xAI entry at all, the first other one is used.
    sign_in(
        home.path(),
        json!({
            "https://sso.example.test::client": entry("made-up-first", TimeDelta::hours(1)),
            "https://two.example.test::client": entry("made-up-second", TimeDelta::hours(1)),
        }),
    );
    let server = Server::always(200, weekly(1.0));
    read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
    assert_eq!(
        server.sent()[0].header("authorization"),
        Some("Bearer made-up-first")
    );
}

#[test]
fn a_token_is_fresh_while_more_than_five_minutes_are_left() {
    let now = instant("2026-12-01T12:00:00Z");
    let lasting = |seconds: Option<i64>| Session {
        token: Default::default(),
        user_id: None,
        renewed_with: None,
        expires_at: seconds.map(|seconds| now + TimeDelta::seconds(seconds)),
    };
    assert!(lasting(Some(301)).is_fresh(now));
    assert!(!lasting(Some(300)).is_fresh(now));
    assert!(!lasting(Some(-1)).is_fresh(now));
    assert!(lasting(None).is_fresh(now), "no expiry is inconclusive");

    let parsed = grok_auth::parse(
        br#"{"https://auth.x.ai": {"key": "k", "expires_at": "not a date"}}"#,
        now,
    )
    .ok()
    .flatten()
    .expect("a sign-in");
    assert_eq!(parsed.session.expires_at, None);
}

#[gpui::test]
async fn a_lapsed_token_is_renewed_by_grok_at_most_once_in_five_minutes(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    sign_in(
        home.path(),
        json!({"https://auth.x.ai::client": entry(TOKEN, TimeDelta::minutes(4))}),
    );
    let grok = idle_cli();
    let server = Server::always(200, weekly(1.0));
    let memory = ReaderMemory::default();
    let ask = async |cx: &mut TestAppContext| {
        let mut handed = given(home.path(), &grok, &[]);
        handed.memory = memory.clone();
        kept(read(&server, handed, cx).await)
    };

    let (kind, message) = ask(cx).await;
    assert_eq!(kind, FailureKind::DelegatedRefresh);
    assert_eq!(
        message,
        "Grok sign-in expired — run grok on the computer running Zode; sign in if prompted. \
         No chat message is needed."
    );
    assert_eq!(grok.runs(), ["--help", "sessions list"]);

    cx.executor().advance_clock(Duration::from_secs(5 * 60 - 1));
    ask(cx).await;
    let renewals = || {
        grok.runs()
            .iter()
            .filter(|run| *run == "sessions list")
            .count()
    };
    assert_eq!(renewals(), 1);

    cx.executor().advance_clock(Duration::from_secs(1));
    ask(cx).await;
    assert_eq!(renewals(), 2);
    assert_eq!(server.sent().len(), 0, "a lapsed token is not sent");
}

#[gpui::test]
async fn what_grok_renewed_is_read_again_and_used(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    sign_in(
        home.path(),
        json!({"https://auth.x.ai::client": entry("made-up-lapsed", TimeDelta::hours(-1))}),
    );
    let path = home.path().to_path_buf();
    let grok = cli(move |call| {
        if call.args == ["sessions", "list"] {
            sign_in(
                &path,
                json!({"https://auth.x.ai::client": entry("made-up-renewed", TimeDelta::hours(1))}),
            );
        }
        printed("")
    });
    let server = Server::always(200, weekly(48.0));

    let reading = reading(read(&server, given(home.path(), &grok, &[]), cx).await);

    assert_eq!(reading.windows[0].percent, 48);
    assert_eq!(
        server.sent()[0].header("authorization"),
        Some("Bearer made-up-renewed")
    );
    assert_eq!(
        grok.calls()[1].env,
        [("GROK_HOME", home.path().join(".grok").into_os_string())]
    );
    assert_eq!(grok.calls()[1].deadline, Duration::from_secs(8));
    assert_eq!(grok.calls()[0].deadline, Duration::from_secs(2));
}

fn cursor_sign_in() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    sign_in(
        home.path(),
        json!({"cursor::session": entry(CURSOR_TOKEN, TimeDelta::days(1))}),
    );
    home
}

#[gpui::test]
async fn a_session_sign_in_is_read_through_grok_usage(cx: &mut TestAppContext) {
    let home = cursor_sign_in();
    let grok = cli(|_| {
        printed(
            "note\n{\"status\":\"ok\",\"plan\":\"Premium\",\"period\":\"Monthly\",\
             \"usedPercent\":26.6,\"resetsAt\":\"2099-12-06T14:10:02Z\"}\n",
        )
    });
    let server = Server::always(200, weekly(1.0));

    let reading = reading(read(&server, given(home.path(), &grok, &[]), cx).await);

    assert_eq!(grok.runs(), ["--help", "usage --json"]);
    assert_eq!(reading.plan, Some("Premium".into()));
    assert_eq!(
        reading.windows,
        [UsageWindow {
            percent: 27,
            resets_at: Some(instant("2099-12-06T14:10:02Z")),
            label: None,
            kind: WindowKind::Span(MONTH),
            short_of_full: false,
        }]
    );
    assert_eq!(server.sent().len(), 0, "a Cursor token never goes to xAI");
}

#[gpui::test]
async fn a_session_sign_in_without_a_usage_command_shows_nothing(cx: &mut TestAppContext) {
    let home = cursor_sign_in();
    let server = Server::always(200, weekly(1.0));

    let without = with_help(
        "Commands:\n  sessions  Manage sessions\n",
        Box::new(|_| printed("")),
    );
    let outcome = read(&server, given(home.path(), &without, &[]), cx).await;
    assert_eq!(outcome, Outcome::Absent);
    assert_eq!(without.runs(), ["--help"]);

    let refused = cli(|_| exited(2, "", "error: unrecognized subcommand 'usage'"));
    let outcome = read(&server, given(home.path(), &refused, &[]), cx).await;
    assert_eq!(outcome, Outcome::Absent);
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn each_way_grok_usage_fails_is_told(cx: &mut TestAppContext) {
    let home = cursor_sign_in();
    let server = Server::always(200, weekly(1.0));
    let rows: [(fn(&Call) -> Result<Ran, NotRun>, &str); 4] = [
        (|_| Err(NotRun::TimedOut), "Grok usage request timed out"),
        (|_| Err(NotRun::TooLarge), "Grok usage request failed"),
        (|_| exited(1, "", "boom"), "Grok usage request failed"),
        (
            |_| printed("{\"status\":\"ok\"}"),
            "Grok usage response could not be parsed",
        ),
    ];
    for (respond, message) in rows {
        let grok = cli(respond);
        let outcome = read(&server, given(home.path(), &grok, &[]), cx).await;
        assert_eq!(kept(outcome), (FailureKind::Unknown, message.to_string()));
    }

    let broken = Arc::new(FakePrograms::new(
        vec![("grok", "made-up/grok".into())],
        |_| exited(1, "", ""),
    ));
    let outcome = read(&server, given(home.path(), &broken, &[]), cx).await;
    assert_eq!(
        kept(outcome),
        (
            FailureKind::Unknown,
            "Grok CLI capability check failed".to_string()
        )
    );
}

#[gpui::test]
async fn help_is_read_once_while_the_binary_is_unchanged(cx: &mut TestAppContext) {
    let home = cursor_sign_in();
    let binary = home.path().join("grok-binary");
    write(&binary, "one");
    let grok = Arc::new(FakePrograms::new(vec![("grok", binary.clone())], |call| {
        printed(if call.args == ["--help"] {
            HELP
        } else {
            "{\"status\":\"ok\",\"usedPercent\":1}"
        })
    }));
    let server = Server::always(200, weekly(1.0));
    let memory = ReaderMemory::default();
    let ask = async |cx: &mut TestAppContext| {
        let mut handed = given(home.path(), &grok, &[]);
        handed.memory = memory.clone();
        reading(read(&server, handed, cx).await);
        grok.runs().iter().filter(|run| *run == "--help").count()
    };

    assert_eq!(ask(cx).await, 1);
    assert_eq!(ask(cx).await, 1);
    write(&binary, "another one");
    assert_eq!(ask(cx).await, 2);
}

/// A server with one answer for the credits view and one for the default view.
fn views(credits: Value, default: Value) -> Server {
    Server::new(move |sent| {
        if sent.url == CREDITS_URL {
            answer(200, &credits)
        } else {
            assert_eq!(sent.url, DEFAULT_URL);
            answer(200, &default)
        }
    })
}

/// The windows read from these two views, as kind and percent.
async fn billed(credits: Value, default: Value, cx: &TestAppContext) -> Vec<(WindowKind, u8)> {
    let home = signed_in(TOKEN);
    let server = views(credits, default);
    match read(&server, given(home.path(), &idle_cli(), &[]), cx).await {
        Outcome::Windows(reading) => reading
            .windows
            .iter()
            .map(|window| (window.kind, window.percent))
            .collect(),
        Outcome::Absent => Vec::new(),
        other => panic!("{other:?}"),
    }
}

/// A weekly period which both views bound alike, with no percentage.
fn silent_week(tier: Option<&str>) -> Value {
    let mut config = json!({
        "currentPeriod": {
            "type": "USAGE_PERIOD_TYPE_WEEKLY",
            "start": "2099-01-01T00:00:00Z",
            "end": "2099-01-08T00:00:00Z"
        },
        "billingPeriodStart": "2099-01-01T00:00:00Z",
        "billingPeriodEnd": "2099-01-08T00:00:00Z",
        "onDemandCap": {"val": "0"},
        "used": {"val": "0"}
    });
    if let Some(tier) = tier {
        config["subscriptionTier"] = json!(tier);
    }
    config
}

#[gpui::test]
async fn an_omitted_percentage_is_nought_only_for_a_confirmed_paid_week(cx: &mut TestAppContext) {
    let free = silent_week(Some("SUBSCRIPTION_TIER_FREE"));
    let paid = silent_week(Some("SUBSCRIPTION_TIER_SUPERGROK"));
    let untiered = silent_week(None);

    assert_eq!(billed(free.clone(), free.clone(), cx).await, []);
    // The credits view naming no tier, the default view is asked first.
    assert_eq!(billed(untiered.clone(), free, cx).await, []);
    assert_eq!(
        billed(untiered, paid.clone(), cx).await,
        [(WindowKind::Weekly, 0)]
    );

    // Spend with no cap to measure it against is unknown, not nothing.
    let mut spent = paid;
    spent["used"] = json!({"val": "3"});
    assert_eq!(billed(spent.clone(), spent, cx).await, []);
}

#[gpui::test]
async fn a_monthly_budget_is_read_from_either_view(cx: &mut TestAppContext) {
    let month = WindowKind::Span(MONTH);
    let budget = json!({"monthlyLimit": {"val": 200}, "used": {"val": "50"}});
    assert_eq!(
        billed(json!({"config": budget.clone()}), json!({}), cx).await,
        [(month, 25)]
    );
    assert_eq!(
        billed(
            json!({"config": {"subscriptionTier": "SUPERGROK"}}),
            budget,
            cx
        )
        .await,
        [(month, 25)]
    );
    // An answer with nothing about billing hides the row.
    assert_eq!(billed(json!({}), json!({}), cx).await, []);
    assert_eq!(billed(json!([1]), json!({}), cx).await, []);
    let zero_limit = json!({"monthlyLimit": {"val": 0}, "used": {"val": 1}});
    assert_eq!(billed(zero_limit.clone(), zero_limit, cx).await, []);
}

#[gpui::test]
async fn a_refused_or_broken_answer_keeps_the_numbers_and_says_why(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    for (status, body, kind, message) in [
        (
            401,
            "{}",
            FailureKind::Unknown,
            "Grok usage request unauthorized (HTTP 401)",
        ),
        (
            403,
            "{}",
            FailureKind::Unknown,
            "Grok usage request unauthorized (HTTP 403)",
        ),
        (
            429,
            "{}",
            FailureKind::RateLimited,
            "Grok usage request failed (HTTP 429)",
        ),
        (
            500,
            "{}",
            FailureKind::Unknown,
            "Grok usage request failed (HTTP 500)",
        ),
        (
            302,
            "",
            FailureKind::Unknown,
            "Grok usage request failed (HTTP 302)",
        ),
        (
            200,
            "<html>",
            FailureKind::Parse,
            "Grok usage response could not be parsed",
        ),
    ] {
        let server = Server::always(status, body);
        let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
        assert_eq!(kept(outcome), (kind, message.to_string()), "{status}");
        assert_eq!(server.sent().len(), 1);
    }
}

#[gpui::test]
async fn a_rate_limit_waits_as_long_as_xai_says(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    for (status, retry_after, wait) in [
        (429, Some("90"), Some(90)),
        (429, None, None),
        (429, Some("soon"), None),
        (503, Some("90"), None),
    ] {
        let server = Server::new(move |_| Answer {
            retry_after,
            ..answer(status, "{}")
        });
        let before = Utc::now();
        let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
        let Outcome::Keep(failure) = outcome else {
            panic!("{status}: {outcome:?}");
        };
        let waited = failure.retry_at.map(|at| (at - before).num_seconds());
        match wait {
            Some(wait) => assert!(
                waited.is_some_and(|waited| (wait..=wait + 1).contains(&waited)),
                "{status} {retry_after:?}: {waited:?}"
            ),
            None => assert_eq!(waited, None, "{status} {retry_after:?}"),
        }
    }
}

#[gpui::test]
async fn a_sign_in_file_that_is_not_one_is_said(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let server = Server::always(200, weekly(1.0));
    for content in ["{", "7"] {
        write(&home.path().join(".grok/auth.json"), content);
        let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
        assert_eq!(
            kept(outcome),
            (FailureKind::Parse, "Grok auth file is invalid".to_string())
        );
    }
    std::fs::remove_file(home.path().join(".grok/auth.json")).unwrap();
    std::fs::create_dir(home.path().join(".grok/auth.json")).unwrap();
    let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
    assert_eq!(
        kept(outcome),
        (
            FailureKind::Unknown,
            "Unable to read Grok auth file".to_string()
        )
    );
}

#[gpui::test]
async fn the_billing_address_may_be_moved_over_https_alone(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(200, weekly(1.0));
    let moved = [(
        "GROK_CLI_CHAT_PROXY_BASE_URL",
        " https://proxy.example.test/v2/ ",
    )];
    read(&server, given(home.path(), &idle_cli(), &moved), cx).await;
    assert_eq!(
        server.sent()[0].url,
        "https://proxy.example.test/v2/billing?format=credits"
    );

    let server = Server::always(200, weekly(1.0));
    let clear = [(
        "GROK_CLI_CHAT_PROXY_BASE_URL",
        "http://proxy.example.test/v1",
    )];
    let outcome = read(&server, given(home.path(), &idle_cli(), &clear), cx).await;
    assert_eq!(kept(outcome).0, FailureKind::Network);
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn the_token_is_in_no_message_and_no_log(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    let home = signed_in(TOKEN);
    let server = Server::always(500, TOKEN);
    let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
    assert!(!format!("{outcome:?}").contains(TOKEN));
    assert!(matches!(outcome, Outcome::Keep(_)));

    write(
        &home.path().join(".grok/auth.json"),
        format!("{{\"a\": \"{TOKEN}\""),
    );
    let outcome = read(&server, given(home.path(), &idle_cli(), &[]), cx).await;
    assert!(!format!("{outcome:?}").contains(TOKEN));
    assert!(
        !crate::test_support::captured_log()
            .iter()
            .any(|line| line.contains(TOKEN))
    );
}
