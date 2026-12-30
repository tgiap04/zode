use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};
use settings::MiniMaxEndpoint;

use super::*;
use crate::minimax_cookie::Cookie;
use crate::{
    FailureKind, Reading, UsageWindow, WindowKind,
    usage_machine::{Machine, Saved},
    usage_test_server::{Answer, Sent, Server, answer, handed},
};

const KEY: &str = "made-up-minimax-key";
const TOKEN: &str = "made-up-session-token";
const COOKIE_HEADER: &str =
    "Cookie: _token=made-up-session-token; minimax_group_id_v2=group-7; broken; empty=";
const OVERSEAS: &str = "https://platform.minimax.io/v1/api/openplatform/coding_plan/remains";
const CN_PLAN: &str = "https://www.minimax.cn/backend/account/token_plan/remains_percent";
const CN_LEGACY: &str = "https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains";

fn machine() -> Machine {
    Machine::test("no-home-under-test", &[])
}

fn with_key() -> Handed {
    handed(machine(), &[(API_KEY, KEY), (COOKIE, COOKIE_HEADER)])
}

fn with_cookie(cookie: &str) -> Handed {
    handed(machine(), &[(COOKIE, cookie)])
}

fn in_china(mut given: Handed) -> Handed {
    given.options.minimax.endpoint = MiniMaxEndpoint::Cn;
    given
}

/// A moment `seconds` from now, to the millisecond the reply carries.
fn from_now(seconds: u64) -> DateTime<Utc> {
    let at = Utc::now() + Duration::from_secs(seconds);
    DateTime::from_timestamp_millis(at.timestamp_millis()).unwrap()
}

fn item(model: &str, remaining: Value) -> Value {
    json!({
        "model_name": model,
        "current_interval_remaining_percent": remaining,
        "start_time": 1,
        "end_time": from_now(3_600).timestamp_millis(),
    })
}

fn reply(items: &[Value]) -> Value {
    json!({"base_resp": {"status_code": 0}, "model_remains": items})
}

fn good() -> Value {
    reply(&[item("general", 75.into())])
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

fn percents(reading: &Reading) -> Vec<(WindowKind, u8)> {
    reading
        .windows
        .iter()
        .map(|window| (window.kind, window.percent))
        .collect()
}

fn urls(server: &Server) -> Vec<String> {
    server.sent().iter().map(|sent| sent.url.clone()).collect()
}

#[gpui::test]
async fn an_api_key_is_sent_to_the_endpoint_chosen_and_wins_over_the_cookie(
    cx: &mut TestAppContext,
) {
    for (given, url) in [(with_key(), OVERSEAS), (in_china(with_key()), CN_LEGACY)] {
        let server = Server::always(200, good());

        let outcome = read(&server, given, cx).await;

        let sent = server.sent();
        assert_eq!(urls(&server), [url]);
        assert_eq!(
            sent[0].header("authorization"),
            Some(&*format!("Bearer {KEY}"))
        );
        assert!(sent[0].is_marked_secret("authorization"));
        assert_eq!(sent[0].header("accept"), Some("application/json"));
        assert_eq!(sent[0].header("cookie"), None);
        assert_eq!(percents(&reading(outcome)), [(WindowKind::Session, 25)]);
    }
}

#[gpui::test]
async fn a_cookie_is_sent_as_the_console_would_send_it(cx: &mut TestAppContext) {
    let server = Server::always(200, good());

    read(&server, with_cookie(COOKIE_HEADER), cx).await;

    let sent = server.sent();
    assert_eq!(urls(&server), [OVERSEAS]);
    assert_eq!(
        sent[0].header("cookie"),
        Some("_token=made-up-session-token; minimax_group_id_v2=group-7")
    );
    assert!(sent[0].is_marked_secret("cookie"));
    assert_eq!(sent[0].header("authorization"), None);
    assert_eq!(sent[0].header("x-group-id"), Some("group-7"));
    assert_eq!(
        sent[0].header("referer"),
        Some("https://platform.minimax.io/console/usage")
    );
    assert_eq!(
        sent[0].header("accept"),
        Some("application/json, text/plain, */*")
    );
    assert_eq!(sent[0].header("accept-language"), Some("en-US,en;q=0.9"));
    assert!(sent[0].header("user-agent").unwrap().contains("Firefox"));
}

/// Cookies as a browser's storage view copies them, and a group set by hand.
#[gpui::test]
async fn an_exported_cookie_is_read_and_the_group_set_by_hand_wins(cx: &mut TestAppContext) {
    let exported = "_token: \"made-up-session-token\"\nminimax_group_id_v2: 'group-7'";
    let server = Server::always(200, good());
    let mut given = with_cookie(exported);
    given.options.minimax.group_id = " group-9 ".into();

    read(&server, given, cx).await;

    assert_eq!(
        server.sent()[0].header("cookie"),
        Some("_token=made-up-session-token; minimax_group_id_v2=group-7")
    );
    assert_eq!(server.sent()[0].header("x-group-id"), Some("group-9"));
}

#[gpui::test]
async fn a_cookie_without_a_token_is_not_sent(cx: &mut TestAppContext) {
    let server = Server::always(200, good());

    let outcome = read(&server, with_cookie("session=abc"), cx).await;

    assert_eq!(
        kept(outcome),
        (
            FailureKind::MissingCredentials,
            "MiniMax auth cookie not found — paste a Cookie header with _token".to_string()
        )
    );
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn with_nothing_saved_nothing_is_asked_and_the_agent_stays_away(cx: &mut TestAppContext) {
    let server = Server::always(200, good());

    let outcome = read(&server, handed(machine(), &[]), cx).await;

    assert_eq!(outcome, Outcome::Absent);
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn a_saved_secret_that_cannot_be_read_is_a_failure_and_nothing_is_sent(
    cx: &mut TestAppContext,
) {
    for locked in [API_KEY, COOKIE] {
        let server = Server::always(200, good());
        let mut given = handed(machine(), &[]);
        given.saved = Saved(vec![(locked, Err(()))]);

        let outcome = read(&server, given, cx).await;

        // What was read before may be of another secret, so none of it stays.
        let Outcome::Clear(failure) = outcome else {
            panic!("{locked}: {outcome:?}");
        };
        assert_eq!(failure.kind, FailureKind::KeychainUnavailable);
        assert_eq!(server.sent().len(), 0);
    }
}

fn cn_server(plan: (u16, Value), legacy: (u16, Value)) -> Server {
    Server::new(move |sent: &Sent| {
        let (status, body) = if sent.url == CN_PLAN { &plan } else { &legacy };
        answer(*status, body)
    })
}

#[gpui::test]
async fn in_china_a_cookie_tries_the_token_plan_and_then_the_older_address(
    cx: &mut TestAppContext,
) {
    let server = cn_server((500, json!({})), (200, good()));

    let outcome = read(&server, in_china(with_cookie(COOKIE_HEADER)), cx).await;

    assert_eq!(percents(&reading(outcome)), [(WindowKind::Session, 25)]);
    assert_eq!(urls(&server), [CN_PLAN, CN_LEGACY]);
    let referers: Vec<_> = server
        .sent()
        .iter()
        .map(|sent| sent.header("referer").unwrap().to_string())
        .collect();
    assert_eq!(
        referers,
        [
            "https://platform.minimax.cn/console/usage",
            "https://platform.minimaxi.com/console/usage"
        ]
    );
}

/// The cookie is blamed only when every host turned it away.
#[gpui::test]
async fn one_host_turning_the_cookie_away_does_not_call_it_expired(cx: &mut TestAppContext) {
    let expired = json!({"base_resp": {"status_code": 1004}});
    let server = cn_server((200, expired.clone()), (503, json!({})));
    let both = cn_server((401, json!({})), (200, expired));

    let first = read(&server, in_china(with_cookie(COOKIE_HEADER)), cx).await;
    let second = read(&both, in_china(with_cookie(COOKIE_HEADER)), cx).await;

    assert_eq!(
        kept(first),
        (
            FailureKind::Server,
            "MiniMax usage fetch failed (503)".to_string()
        )
    );
    assert_eq!(
        kept(second),
        (
            FailureKind::StaleToken,
            "MiniMax session cookie expired. Replace it in Settings.".to_string()
        )
    );
}

fn seconds_waited(outcome: Outcome, since: DateTime<Utc>) -> (FailureKind, Option<i64>) {
    match outcome {
        Outcome::Keep(failure) => (
            failure.kind,
            failure.retry_at.map(|at| (at - since).num_seconds()),
        ),
        other => panic!("not kept: {other:?}"),
    }
}

#[gpui::test]
async fn a_rate_limit_waits_as_long_as_minimax_says(cx: &mut TestAppContext) {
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
        let outcome = read(&server, with_key(), cx).await;
        let (kind, waited) = seconds_waited(outcome, before);
        assert_eq!(
            kind == FailureKind::RateLimited,
            status == 429,
            "{status}: {kind:?}"
        );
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
async fn a_wait_asked_for_at_one_address_outlasts_another_s_failure(cx: &mut TestAppContext) {
    for limited in [CN_PLAN, CN_LEGACY] {
        let server = Server::new(move |sent| {
            if sent.url == limited {
                Answer {
                    retry_after: Some("90"),
                    ..answer(429, "{}")
                }
            } else {
                answer(503, "{}")
            }
        });

        let before = Utc::now();
        let outcome = read(&server, in_china(with_cookie(COOKIE_HEADER)), cx).await;

        let (kind, waited) = seconds_waited(outcome, before);
        assert_eq!(kind, FailureKind::RateLimited, "{limited}");
        assert!(waited.is_some(), "{limited}");
    }
}

#[gpui::test]
async fn each_refusal_says_what_it_is(cx: &mut TestAppContext) {
    use FailureKind::*;
    let code = |code: Value, message: Value| {
        json!({"base_resp": {"status_code": code, "status_msg": message}}).to_string()
    };
    let expired = "MiniMax API key expired. Replace it in Settings.";
    let unfound = "MiniMax usage data for the configured model was not found";
    let cases = [
        (401, String::new(), StaleToken, expired),
        (403, String::new(), StaleToken, expired),
        (
            200,
            code(1016.into(), "invalid api key".into()),
            StaleToken,
            expired,
        ),
        (
            429,
            String::new(),
            RateLimited,
            "MiniMax usage fetch failed (429)",
        ),
        (
            302,
            String::new(),
            Server,
            "MiniMax usage fetch failed (302)",
        ),
        (
            200,
            "[]".to_string(),
            Parse,
            "Invalid MiniMax usage response",
        ),
        (
            200,
            "<html>".to_string(),
            Parse,
            "Invalid MiniMax usage response",
        ),
        (
            200,
            " ".repeat(300_000),
            Parse,
            "Invalid MiniMax usage response",
        ),
        (
            200,
            code(2000.into(), format!("no {KEY}").into()),
            UsageUnavailable,
            "no [redacted]",
        ),
        (
            200,
            code("0".into(), Value::Null),
            UsageUnavailable,
            "MiniMax returned an error",
        ),
        (
            200,
            json!({"model_remains": "none"}).to_string(),
            UsageUnavailable,
            unfound,
        ),
        (
            200,
            reply(&[item("a", 1.into()), item("b", 1.into())]).to_string(),
            UsageUnavailable,
            unfound,
        ),
    ];
    for (status, body, kind, message) in cases {
        let server = self::Server::always(status, body);

        let outcome = read(&server, with_key(), cx).await;

        assert_eq!(kept(outcome), (kind, message.to_string()), "{status}");
    }
}

#[gpui::test]
async fn the_configured_model_is_read_or_the_only_one_there_is(cx: &mut TestAppContext) {
    let two = reply(&[item("video", 10.into()), item("general", 90.into())]);
    let only = reply(&[item("something-else", "40%".into())]);
    for (models, body, percent) in [
        ("", &two, 10),
        (" video , general", &two, 90),
        ("general", &only, 60),
    ] {
        let server = Server::always(200, body);
        let mut given = with_key();
        given.options.minimax.models = models.into();

        let outcome = read(&server, given, cx).await;

        assert_eq!(
            percents(&reading(outcome)),
            [(WindowKind::Session, percent)],
            "{models}"
        );
    }
}

#[gpui::test]
async fn percentages_and_resets_are_taken_as_minimax_writes_them(cx: &mut TestAppContext) {
    let session = from_now(3_600);
    let week = from_now(86_400);
    let server = Server::always(
        200,
        reply(&[json!({
            "model_name": "general",
            // The sentinel for "not told", so the used share is taken instead.
            "current_interval_remaining_percent": -1,
            "current_interval_used_percent": "30",
            "current_interval_total_percent": "0%",
            "start_time": "1",
            "end_time": session.timestamp_millis().to_string(),
            "current_weekly_used_percent": 50,
            "current_weekly_total_percent": 200,
            "weekly_end_time": week.timestamp_millis(),
        })]),
    );

    let read_now = reading(read(&server, with_key(), cx).await);

    let window = |kind, percent, resets_at| UsageWindow {
        percent,
        resets_at: Some(resets_at),
        label: None,
        kind,
        short_of_full: false,
    };
    assert_eq!(
        read_now.windows,
        [
            window(WindowKind::Session, 30, session),
            window(WindowKind::Weekly, 25, week),
        ]
    );
}

#[gpui::test]
async fn a_week_told_by_what_is_left_of_it_ends_then(cx: &mut TestAppContext) {
    let mut general = item("general", 100.into());
    general["current_weekly_remaining_percent"] = 80.into();
    general["weekly_end_time"] = 0.into();
    general["weekly_remains_time"] = 3_600_000.into();
    let server = Server::always(200, reply(&[general]));

    let read_now = reading(read(&server, with_key(), cx).await);

    assert_eq!(read_now.windows[1].percent, 20);
    let left = (read_now.windows[1].resets_at.unwrap() - Utc::now()).num_seconds();
    assert!((3_500..=3_600).contains(&left), "{left}");
}

#[gpui::test]
async fn the_key_and_cookie_are_in_no_failure_and_no_log_line(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    let echo = json!({"base_resp": {"status_code": 7, "status_msg": format!("{KEY} {TOKEN}")}});
    for (status, body) in [(500, format!("{KEY} {TOKEN}")), (200, echo.to_string())] {
        for given in [with_key(), with_cookie(COOKIE_HEADER)] {
            let is_key = given.saved.get(API_KEY).is_ok_and(|key| key.is_some());
            let server = Server::always(status, &body);

            let said = format!("{:?}", read(&server, given, cx).await);

            // Only what was sent is taken out of the server's words.
            let sent = if is_key { KEY } else { TOKEN };
            assert!(!said.contains(sent), "{status}: {said}");
        }
    }
    let log = crate::test_support::captured_log();
    assert!(
        !log.iter()
            .any(|line| line.contains(KEY) || line.contains(TOKEN))
    );
}

/// A server's words may echo the cookie, and no part of a value may stay.
#[test]
fn a_cookie_is_taken_out_of_a_message_whole() {
    let cookie = Cookie::parse("a=1; _token=made-up1-session-token; b=e");

    assert_eq!(
        cookie.redact("token made-up1-session-token is 1 of the e many"),
        "token [redacted] is 1 of the e many"
    );
    // Two values that overlap in the message go as one stretch.
    let overlapping = Cookie::parse("first=abcdefgh123; second=efgh1234567");
    assert_eq!(overlapping.redact("x abcdefgh1234567 y"), "x [redacted] y");
    // Eight characters are taken for a secret, seven are not.
    let lengths = Cookie::parse("long=abcdefgh; short=abcdefg");
    assert_eq!(lengths.redact("abcdefg abcdefgh"), "abcdefg [redacted]");
    // The sign-in itself goes however short it is.
    let short_token = Cookie::parse("_token=tok; a=r; b=d");
    assert_eq!(
        short_token.redact("rejected tok tok"),
        "rejected [redacted] [redacted]"
    );
}

/// A browser's jar holds one value to a name, the last set.
#[test]
fn a_name_given_twice_keeps_its_last_value() {
    let cookie = Cookie::parse("_token=old; a=1; _token=new");

    assert_eq!(cookie.value("_token"), Some("new"));
    assert_eq!(cookie.header().as_str(), "_token=new; a=1");
}

#[gpui::test]
async fn a_model_with_no_name_is_passed_over(cx: &mut TestAppContext) {
    let server = Server::always(
        200,
        reply(&[item("", 10.into()), item("something-else", 40.into())]),
    );

    let outcome = read(&server, with_key(), cx).await;

    assert_eq!(percents(&reading(outcome)), [(WindowKind::Session, 60)]);
}
