use chrono::Utc;
use gpui::TestAppContext;
use serde_json::json;

use super::*;
use crate::{
    Balance, FailureKind, Money, PrepaidEntry,
    usage_machine::{Machine, Saved},
    usage_test_server::{Answer, Server, answer, handed},
};

const KEY: &str = "sk-made-up-deepseek";

fn machine(variables: &[(&str, &str)]) -> Machine {
    Machine::test("no-home-under-test", variables)
}

fn saved() -> Handed {
    handed(machine(&[]), &[(API_KEY, KEY)])
}

fn row(currency: &str, total: &str) -> serde_json::Value {
    json!({
        "currency": currency,
        "total_balance": total,
        "granted_balance": "1.00",
        "topped_up_balance": "2.50",
    })
}

fn balances(rows: &[serde_json::Value]) -> String {
    json!({"is_available": true, "balance_infos": rows}).to_string()
}

fn money(minor: i64, currency: &str) -> Money {
    Money {
        minor,
        exponent: 2,
        currency: currency.to_string().into(),
    }
}

fn entry(total: i64, currency: &str) -> PrepaidEntry {
    PrepaidEntry {
        total: money(total, currency),
        granted: money(100, currency),
        topped_up: money(250, currency),
    }
}

async fn read(server: &Server, handed: Handed, cx: &TestAppContext) -> Outcome {
    fetch(server.reach(cx), handed).await
}

#[gpui::test]
async fn the_balance_lists_dollars_before_yuan_whatever_the_reply_s_order(cx: &mut TestAppContext) {
    let server = Server::always(
        200,
        balances(&[row("EUR", "3"), row("CNY", "88.80"), row("usd", "14.5")]),
    );

    let outcome = read(&server, saved(), cx).await;

    let Outcome::Windows(reading) = outcome else {
        panic!("no reading: {outcome:?}");
    };
    assert_eq!(reading.windows, Vec::new());
    let Some(Balance::Prepaid(prepaid)) = reading.balance else {
        panic!("no prepaid balance");
    };
    assert!(prepaid.available);
    assert_eq!(
        prepaid.entries,
        [entry(1450, "USD"), entry(8880, "CNY"), entry(300, "EUR")]
    );
}

#[gpui::test]
async fn the_key_goes_only_to_the_balance_address(cx: &mut TestAppContext) {
    let server = Server::always(200, balances(&[row("USD", "1")]));

    read(&server, saved(), cx).await;

    let sent = server.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.deepseek.com/user/balance");
    assert_eq!(
        sent[0].header("authorization"),
        Some(&*format!("Bearer {KEY}"))
    );
    assert!(sent[0].is_marked_secret("authorization"));
    assert_eq!(sent[0].header("accept"), Some("application/json"));
}

#[gpui::test]
async fn a_saved_key_comes_before_the_variable_and_the_variable_before_nothing(
    cx: &mut TestAppContext,
) {
    let server = Server::always(200, balances(&[row("USD", "1")]));
    let variables: &[(&str, &str)] = &[("DEEPSEEK_API_KEY", " sk-from-the-environment ")];

    read(&server, handed(machine(variables), &[(API_KEY, KEY)]), cx).await;
    read(&server, handed(machine(variables), &[]), cx).await;

    let sent = server.sent();
    assert_eq!(
        sent[0].header("authorization"),
        Some(&*format!("Bearer {KEY}"))
    );
    assert_eq!(
        sent[1].header("authorization"),
        Some("Bearer sk-from-the-environment")
    );
}

#[gpui::test]
async fn with_no_key_nothing_is_asked_and_the_agent_stays_away(cx: &mut TestAppContext) {
    let server = Server::always(200, balances(&[row("USD", "1")]));
    let two_lines: &[(&str, &str)] = &[("DEEPSEEK_API_KEY", "sk-one\nsk-two")];

    assert_eq!(
        read(&server, handed(machine(&[]), &[]), cx).await,
        Outcome::Absent
    );
    assert_eq!(
        read(&server, handed(machine(two_lines), &[]), cx).await,
        Outcome::Absent
    );
    assert_eq!(server.sent().len(), 0);
}

/// An unreadable saved key is not replaced by the one in the environment.
#[gpui::test]
async fn a_saved_key_that_cannot_be_read_is_a_failure_and_nothing_is_sent(cx: &mut TestAppContext) {
    let server = Server::always(200, balances(&[row("USD", "1")]));
    let mut locked = handed(machine(&[("DEEPSEEK_API_KEY", "sk-other")]), &[]);
    locked.saved = Saved(vec![(API_KEY, Err(()))]);

    let outcome = read(&server, locked, cx).await;

    // What was read before may be of another key, so none of it stays.
    let Outcome::Clear(failure) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(failure.kind, FailureKind::KeychainUnavailable);
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn each_refusal_says_what_it_is(cx: &mut TestAppContext) {
    use FailureKind::*;
    let limited = Answer {
        retry_after: Some("120"),
        ..answer(429, "")
    };
    let cases = [
        (answer(401, ""), StaleToken, "DeepSeek rejected the API key"),
        (answer(403, ""), StaleToken, "DeepSeek rejected the API key"),
        (
            limited,
            RateLimited,
            "DeepSeek balance request was rate-limited",
        ),
        (
            answer(500, ""),
            Server,
            "DeepSeek balance service returned HTTP 500",
        ),
        (answer(302, ""), Network, "DeepSeek balance request failed"),
    ];
    for (reply, kind, message) in cases {
        let status = reply.status;
        let server = self::Server::new(move |_| reply.clone());

        let outcome = read(&server, saved(), cx).await;

        let Outcome::Keep(failure) = outcome else {
            panic!("{status}: {outcome:?}");
        };
        assert_eq!(
            (failure.kind, failure.message.as_str()),
            (kind, message),
            "{status}"
        );
        assert_eq!(failure.retry_at.is_some(), status == 429, "{status}");
        if let Some(retry_at) = failure.retry_at {
            let wait = (retry_at - Utc::now()).num_seconds();
            assert!((100..=120).contains(&wait), "{wait}");
        }
        assert_eq!(server.sent().len(), 1, "{status}");
    }
}

#[gpui::test]
async fn a_reply_that_is_no_balance_is_refused(cx: &mut TestAppContext) {
    let nine: Vec<_> = [
        "AAA", "BBB", "CCC", "DDD", "EEE", "FFF", "GGG", "HHH", "III",
    ]
    .iter()
    .map(|code| row(code, "1"))
    .collect();
    let long = "1".repeat(65);
    let bodies = [
        "<html>".to_string(),
        json!({"balance_infos": []}).to_string(),
        balances(&[]),
        balances(&[row("USD", "1"), row("usd", "2")]),
        balances(&[row("DOLLAR", "1")]),
        balances(&[row("USD", "1.")]),
        balances(&[row("USD", "1e3")]),
        balances(&[row("USD", &long)]),
        balances(&[json!({"currency": "USD", "total_balance": 1})]),
        balances(&nine),
        format!("{}{}", balances(&[row("USD", "1")]), " ".repeat(33_000)),
    ];
    for body in bodies {
        let server = Server::always(200, &body);

        let outcome = read(&server, saved(), cx).await;

        assert_eq!(outcome.kept(), Some(FailureKind::Parse), "{body:.80}");
    }
}

/// An account that cannot pay for calls still has its figures.
#[gpui::test]
async fn an_account_that_cannot_pay_is_read_with_or_without_entries(cx: &mut TestAppContext) {
    for rows in [Vec::new(), vec![row("USD", "-0.50")]] {
        let body = json!({"is_available": false, "balance_infos": rows}).to_string();
        let server = Server::always(200, body);

        let outcome = read(&server, saved(), cx).await;

        let Outcome::Windows(reading) = outcome else {
            panic!("no reading: {outcome:?}");
        };
        let Some(Balance::Prepaid(prepaid)) = reading.balance else {
            panic!("no prepaid balance");
        };
        assert!(!prepaid.available);
        assert_eq!(prepaid.entries.len(), rows.len());
    }
}

/// Neither what is said of a failure, nor the log, may quote the key.
#[gpui::test]
async fn the_key_is_in_no_failure_and_no_log_line(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    for (status, body) in [(401, KEY), (500, KEY), (200, KEY)] {
        let server = Server::always(status, body);

        let outcome = read(&server, saved(), cx).await;

        assert!(!format!("{outcome:?}").contains(KEY), "{status}");
    }
    assert!(
        !crate::test_support::captured_log()
            .iter()
            .any(|line| line.contains(KEY))
    );
}
