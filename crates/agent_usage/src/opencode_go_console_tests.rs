use std::sync::{Arc, Mutex};

use chrono::Utc;
use futures::FutureExt as _;
use gpui::{AppContext as _, TestAppContext};
use http_client::{AsyncBody, FakeHttpClient, RedirectPolicy, Request, Response};
use serde_json::json;

use super::*;
use crate::{
    Balance, FailureKind, Money, UsageWindow, WindowKind,
    opencode_go::fetch,
    usage_machine::{Handed, Machine},
    usage_secrets::{API_KEY, COOKIE},
    usage_test_server::{Answer, Server, answer, handed},
};

const PASTED: &str =
    "_ga=tracking; auth=made-up-auth; theme=dark; __Host-console_session=made-up-session";
const SENT_COOKIE: &str = "auth=made-up-auth; __Host-console_session=made-up-session";
const WORKSPACES: &str = r#";0x0001;((self.$R=self.$R||{})["server-fn:0"]=[],($R=>$R[0]=[$R[1]={id:"wrk_abc123",name:"Default"},$R[2]={id: 'org_Def456'},$R[3]={id:"wrk_abc123"},$R[4]={id:"usr_no"}])($R["server-fn:0"]))"#;
const BILLING: &str =
    r#"{"billingMode":"prepaid","mode":"pay-as-you-go","balanceMicroCents":"1250000000"}"#;
const NO_ACCESS: &str = r#"{"access":null}"#;

fn status() -> String {
    json!({"access": {"meters": {
        "fiveHour": {"usedMicroCents": 250, "limitMicroCents": "1000", "resetsAt": "2026-11-27T00:00:00Z"},
        "week": {"usedMicroCents": "1500", "limitMicroCents": 1000},
        "month": {"usedMicroCents": 1, "limitMicroCents": 8},
    }}})
    .to_string()
}

/// A console answering each of its three addresses as given.
fn console(status: (u16, String), billing: (u16, String)) -> Server {
    Server::new(move |sent| {
        if sent.url.starts_with("https://opencode.ai/_server?") {
            answer(200, WORKSPACES)
        } else if sent.url.ends_with("/go/status") {
            answer(status.0, &status.1)
        } else if sent.url.ends_with("/billing/status") {
            answer(billing.0, &billing.1)
        } else {
            answer(404, "")
        }
    })
}

fn working() -> Server {
    console((200, status()), (200, BILLING.to_string()))
}

async fn read(server: &Server, cookie: &str, workspace: &str, cx: &TestAppContext) -> Outcome {
    let reach = server.reach(cx);
    let cookie = cookie.to_string();
    let workspace = workspace.to_string();
    cx.background_spawn(async move { usage(&reach, &cookie, &workspace).await })
        .await
}

fn urls(server: &Server) -> Vec<String> {
    server.sent().into_iter().map(|sent| sent.url).collect()
}

fn balance_of(outcome: &Outcome) -> Option<Money> {
    match outcome {
        Outcome::Windows(reading) => match &reading.balance {
            Some(Balance::Money(money)) => Some(money.clone()),
            _ => None,
        },
        _ => panic!("no reading: {outcome:?}"),
    }
}

fn dollars(cents: i64) -> Money {
    Money {
        minor: cents,
        exponent: 2,
        currency: "USD".into(),
    }
}

fn message(outcome: &Outcome) -> (FailureKind, String) {
    let Outcome::Keep(failure) = outcome else {
        panic!("no failure: {outcome:?}");
    };
    (failure.kind, failure.message.to_string())
}

#[gpui::test]
async fn the_console_is_asked_for_workspaces_then_usage_then_balance(cx: &mut TestAppContext) {
    let server = working();

    let outcome = read(&server, PASTED, "", cx).await;

    let Outcome::Windows(reading) = &outcome else {
        panic!("no reading: {outcome:?}");
    };
    assert_eq!(
        reading
            .windows
            .iter()
            .map(|window| (window.percent, window.kind))
            .collect::<Vec<_>>(),
        [
            (25, WindowKind::Session),
            (100, WindowKind::Weekly),
            (
                13,
                WindowKind::Span(std::time::Duration::from_secs(30 * 24 * 60 * 60))
            ),
        ]
    );
    assert!(reading.windows[0].resets_at.is_some());
    assert_eq!(balance_of(&outcome), Some(dollars(1250)));

    let sent = server.sent();
    assert_eq!(
        urls(&server),
        [
            "https://opencode.ai/_server?id=def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f",
            "https://opencode.ai/console/api/go/status",
            "https://opencode.ai/console/api/billing/status",
        ]
    );
    for request in &sent {
        assert_eq!(
            request.header("cookie"),
            Some(SENT_COOKIE),
            "{}",
            request.url
        );
        assert!(request.is_marked_secret("cookie"), "{}", request.url);
        assert_eq!(
            request.request.extensions().get::<RedirectPolicy>(),
            Some(&RedirectPolicy::NoFollow)
        );
        assert_eq!(request.header("origin"), Some("https://opencode.ai"));
    }
    assert_eq!(
        sent[0].header("x-server-id"),
        Some("def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f")
    );
    assert!(
        sent[0]
            .header("x-server-instance")
            .is_some_and(|instance| instance.starts_with("server-fn:"))
    );
    assert_eq!(sent[1].header("x-org-id"), Some("wrk_abc123"));
    assert_eq!(
        sent[1].header("referer"),
        Some("https://opencode.ai/console/wrk_abc123/go")
    );
    assert_eq!(sent[2].header("x-org-id"), Some("wrk_abc123"));
}

#[gpui::test]
async fn a_workspace_that_is_set_is_the_only_one_asked(cx: &mut TestAppContext) {
    let server = working();

    let outcome = read(&server, PASTED, " org_Mine1 ", cx).await;

    assert!(matches!(outcome, Outcome::Windows(_)), "{outcome:?}");
    let sent = server.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].header("x-org-id"), Some("org_Mine1"));
}

/// The workspace goes in a header only, and nothing typed can name a host.
#[gpui::test]
async fn a_workspace_that_is_no_identifier_is_refused_and_nothing_sent(cx: &mut TestAppContext) {
    for workspace in ["wrk_a/../b", "https://elsewhere.example", "wrk_", "usr_1"] {
        let server = working();

        let outcome = read(&server, PASTED, workspace, cx).await;

        assert_eq!(
            message(&outcome).1,
            "Invalid workspace ID format: must match ^(org|wrk|wk)_[A-Za-z0-9]+$"
        );
        assert!(server.sent().is_empty(), "{workspace}");
    }
}

#[gpui::test]
async fn only_the_sign_in_cookies_of_a_pasted_header_are_sent(cx: &mut TestAppContext) {
    for (pasted, sent_cookie) in [
        ("made-up-bare.token_1", Some("auth=made-up-bare.token_1")),
        ("Fe26.2**made/up+seal", Some("auth=Fe26.2**made/up+seal")),
        ("  __Host-auth=x  ", Some("__Host-auth=x")),
        (
            "auth=a;\n__Host-console_session=b;\nother=c",
            Some("auth=a; __Host-console_session=b"),
        ),
        ("_ga=1; auth=", None),
        ("session=somewhere-else", None),
    ] {
        let server = working();

        let outcome = read(&server, pasted, "wrk_1", cx).await;

        match sent_cookie {
            Some(cookie) => assert_eq!(server.sent()[0].header("cookie"), Some(cookie)),
            None => {
                assert_eq!(
                    message(&outcome),
                    (
                        FailureKind::MissingCredentials,
                        "No auth cookie found — paste the full Cookie header from opencode.ai \
                         DevTools"
                            .to_string()
                    )
                );
                assert!(server.sent().is_empty(), "{pasted}");
            }
        }
    }
}

/// Micro-cents, a hundred million to the dollar, to whole cents.
#[gpui::test]
async fn the_balance_is_counted_in_whole_cents(cx: &mut TestAppContext) {
    for (micro_cents, cents) in [
        ("0", 0),
        ("1", 0),
        ("99999999", 100),
        ("100000000", 100),
        ("12345678901", 12346),
        ("-250000000", -250),
    ] {
        let billing = json!({"billingMode": "prepaid", "mode": "pay-as-you-go",
            "balanceMicroCents": micro_cents});
        let server = console((200, status()), (200, billing.to_string()));

        let outcome = read(&server, PASTED, "wrk_1", cx).await;

        assert_eq!(balance_of(&outcome), Some(dollars(cents)), "{micro_cents}");
    }
}

#[gpui::test]
async fn a_balance_of_another_shape_is_not_shown_and_the_windows_are(cx: &mut TestAppContext) {
    for billing in [
        (
            200,
            r#"{"billingMode":"postpaid","mode":"pay-as-you-go","balanceMicroCents":"1"}"#,
        ),
        (
            200,
            r#"{"billingMode":"prepaid","mode":"subscription","balanceMicroCents":"1"}"#,
        ),
        (
            200,
            r#"{"billingMode":"prepaid","mode":"pay-as-you-go","balanceMicroCents":12}"#,
        ),
        (
            200,
            r#"{"billingMode":"prepaid","mode":"pay-as-you-go","balanceMicroCents":"1.5"}"#,
        ),
        (
            200,
            r#"{"billingMode":"prepaid","mode":"pay-as-you-go","balanceMicroCents":"9007199254740992"}"#,
        ),
        (500, "no"),
    ] {
        let server = console((200, status()), (billing.0, billing.1.to_string()));

        let outcome = read(&server, PASTED, "wrk_1", cx).await;

        assert_eq!(balance_of(&outcome), None, "{}", billing.1);
    }
}

/// An account that only pays as it goes has a balance and no windows.
#[gpui::test]
async fn no_plan_in_any_workspace_shows_the_balance_alone(cx: &mut TestAppContext) {
    let server = console((200, NO_ACCESS.to_string()), (200, BILLING.to_string()));

    let outcome = read(&server, PASTED, "", cx).await;

    let Outcome::Windows(reading) = &outcome else {
        panic!("no reading: {outcome:?}");
    };
    assert_eq!(reading.windows, Vec::<UsageWindow>::new());
    assert_eq!(balance_of(&outcome), Some(dollars(1250)));
    assert_eq!(server.sent().len(), 5, "both workspaces were looked at");
}

#[gpui::test]
async fn a_refusal_or_a_redirect_is_said_and_followed_nowhere(cx: &mut TestAppContext) {
    for (listing, kind, said, requests) in [
        (302, FailureKind::Server, "Workspaces fetch failed (302)", 1),
        (
            401,
            FailureKind::StaleToken,
            "Workspaces fetch failed (401)",
            1,
        ),
    ] {
        let server = Server::always(listing, "made-up-auth");

        let outcome = read(&server, PASTED, "", cx).await;

        assert_eq!(message(&outcome), (kind, said.to_string()));
        assert_eq!(server.sent().len(), requests);
    }
    for (refused, kind, said) in [
        (
            401,
            FailureKind::StaleToken,
            "Usage fetch failed (401) — paste the full Cookie header including \
             __Host-console_session (auth alone is not enough)",
        ),
        (503, FailureKind::Server, "Usage fetch failed (503)"),
        (200, FailureKind::Parse, "Could not parse usage data"),
    ] {
        let server = console(
            (refused, "made-up-auth".to_string()),
            (200, BILLING.to_string()),
        );

        let outcome = read(&server, PASTED, "wrk_1", cx).await;

        assert_eq!(message(&outcome), (kind, said.to_string()));
        assert_eq!(
            server.sent().len(),
            2,
            "the balance is asked beside the plan"
        );
    }
}

#[gpui::test]
async fn a_listing_without_workspaces_says_what_to_do(cx: &mut TestAppContext) {
    let server = Server::always(200, "nothing here");

    let outcome = read(&server, PASTED, "", cx).await;

    assert_eq!(
        message(&outcome).1,
        "No workspace found for this cookie — add an OpenCode Go API key (or run /connect in \
         OpenCode), or set a Workspace ID override"
    );
}

fn with(server_home: &std::path::Path, secrets: &[(&'static str, &str)]) -> Handed {
    handed(Machine::test(server_home, &[]), secrets)
}

#[gpui::test]
async fn the_cookie_stands_in_only_where_no_key_answers(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let go = r#"{"usage":{"rolling":{"percent":5},"weekly":{"percent":6}}}"#;
    for (key_status, cookie_answers, balance, hosts) in [
        (200, true, None, 1),
        (401, true, Some(dollars(1250)), 4),
        (401, false, None, 2),
    ] {
        let server = Server::new(move |sent| {
            if sent.url.ends_with("/zen/go/v1/usage") {
                answer(key_status, go)
            } else if !cookie_answers {
                answer(500, "")
            } else if sent.url.starts_with("https://opencode.ai/_server?") {
                answer(200, WORKSPACES)
            } else if sent.url.ends_with("/go/status") {
                answer(200, status())
            } else {
                answer(200, BILLING)
            }
        });
        let handed = with(home.path(), &[(API_KEY, "sk-made-up"), (COOKIE, PASTED)]);
        let reach = server.reach(cx);

        let outcome = cx.background_spawn(fetch(reach, handed)).await;

        assert_eq!(server.sent().len(), hosts, "{key_status} {cookie_answers}");
        if key_status == 401 && !cookie_answers {
            assert!(
                message(&outcome)
                    .1
                    .starts_with("The OpenCode Go API key was rejected"),
                "the key's failure is the one told: {outcome:?}"
            );
        } else {
            assert_eq!(balance_of(&outcome), balance, "{key_status}");
        }
    }
}

#[gpui::test]
async fn a_cookie_alone_is_enough(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let server = working();

    let outcome = cx
        .background_spawn(fetch(
            server.reach(cx),
            with(home.path(), &[(COOKIE, PASTED)]),
        ))
        .await;

    assert_eq!(balance_of(&outcome), Some(dollars(1250)));
}

/// Orca keeps the first one it finds.
#[gpui::test]
async fn the_first_balance_is_kept_where_no_workspace_has_a_plan(cx: &mut TestAppContext) {
    let server = Server::new(|sent| {
        if sent.url.starts_with("https://opencode.ai/_server?") {
            answer(200, WORKSPACES)
        } else if sent.url.ends_with("/go/status") {
            answer(200, NO_ACCESS)
        } else if sent.header("x-org-id") == Some("wrk_abc123") {
            answer(200, BILLING)
        } else {
            answer(
                200,
                r#"{"billingMode":"prepaid","mode":"pay-as-you-go","balanceMicroCents":"100000000"}"#,
            )
        }
    });

    let outcome = read(&server, PASTED, "", cx).await;

    assert_eq!(balance_of(&outcome), Some(dollars(1250)));
}

/// A console whose answers take `wait`, and the addresses it was asked.
fn slow_console(
    cx: &TestAppContext,
    wait: impl Fn(&str) -> Duration + Send + Sync + 'static,
) -> (Reach, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (heard, executor) = (asked.clone(), cx.executor());
    let http_client = FakeHttpClient::create(move |request: Request<AsyncBody>| {
        let url = request.uri().to_string();
        heard.lock().unwrap().push(url.clone());
        let waited = executor.timer(wait(&url));
        async move {
            waited.await;
            let body = if url.contains("/_server?") {
                r#"id:"wrk_1",id:"wrk_2",id:"wrk_3",id:"wrk_4",id:"wrk_5""#
            } else if url.ends_with("/go/status") {
                NO_ACCESS
            } else {
                "{}"
            };
            Ok(Response::builder().body(AsyncBody::from(body))?)
        }
    });
    let reach = Reach {
        http_client,
        executor: cx.executor(),
        cursor_keychain: false,
    };
    (reach, asked)
}

#[gpui::test]
async fn the_balance_is_asked_beside_the_plan(cx: &mut TestAppContext) {
    let (reach, asked) = slow_console(cx, |url| {
        Duration::from_secs(if url.ends_with("/go/status") { 10 } else { 0 })
    });

    let _read = cx.background_spawn(async move { usage(&reach, PASTED, "wrk_1").await });
    cx.run_until_parked();

    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .any(|url| url.ends_with("/billing/status")),
        "the plan has not answered yet"
    );
}

/// Other reads wait for this one, so it is bounded as a whole.
#[gpui::test]
async fn a_slow_console_is_given_up_on_as_a_whole(cx: &mut TestAppContext) {
    let (reach, _) = slow_console(cx, |_| Duration::from_secs(4));
    let read = cx.background_spawn(async move { usage(&reach, PASTED, "").await });

    // The listing and five workspaces would take 24 s at the very least.
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();

    let outcome = read.now_or_never().expect("given up within 20 s");
    assert_eq!(message(&outcome).0, FailureKind::Network);
}

/// What the card says of the money, in Orca's words.
fn zen_section(outcome: Outcome) -> String {
    let agent = project::AgentId::new(project::OPENCODE_AGENT_ID.to_string());
    let mut source = crate::SourceState::new_absent(agent);
    let now = chrono::Utc::now();
    source.apply(outcome, now);
    assert_eq!(
        source.windows.len(),
        source.windows.len().max(2),
        "the plan stands"
    );
    let card = crate::usage_detail::card(&source, false, settings::AgentUsagePercent::Used, now);
    format!("{:?}", card.body)
}

#[gpui::test]
async fn a_balance_that_cannot_be_read_says_why(cx: &mut TestAppContext) {
    for (billing, words) in [
        ((500, String::new()), "Refresh failed"),
        ((200, "{}".to_string()), "Unavailable"),
    ] {
        let server = console((200, status()), billing);
        let section = zen_section(read(&server, PASTED, "wrk_1", cx).await);
        assert!(section.contains("Zen balance"), "{words}: {section}");
        assert!(section.contains(words), "{words}: {section}");
        assert!(!section.contains("not included"), "{section}");
    }

    // A key's reply has no balance in it at all.
    let home = tempfile::tempdir().unwrap();
    let server = Server::always(
        200,
        json!({"usage": {"rolling": {"percent": 13}, "weekly": {"percent": 40}}}),
    );
    let outcome = cx
        .background_spawn(fetch(
            server.reach(cx),
            with(home.path(), &[(API_KEY, "made-up-key")]),
        ))
        .await;
    let section = zen_section(outcome);
    assert!(section.contains("Unavailable"), "{section}");
    assert!(
        section.contains("Balance is not included in this usage response."),
        "{section}"
    );
}

/// A console that answers `limited` with a 429 and each other address as given.
fn rate_limiting(limited: &'static str, retry_after: Option<&'static str>) -> Server {
    Server::new(move |sent| {
        if sent.url.contains(limited) {
            Answer {
                retry_after,
                ..answer(429, "")
            }
        } else if sent.url.starts_with("https://opencode.ai/_server?") {
            answer(200, WORKSPACES)
        } else {
            answer(503, "")
        }
    })
}

#[gpui::test]
async fn a_rate_limit_waits_as_long_as_the_console_says(cx: &mut TestAppContext) {
    for limited in ["/_server?", "/go/status"] {
        for (retry_after, wait) in [(Some("90"), Some(90)), (None, None), (Some("soon"), None)] {
            let server = rate_limiting(limited, retry_after);
            let before = Utc::now();
            let outcome = read(&server, PASTED, "", cx).await;
            let Outcome::Keep(failure) = outcome else {
                panic!("{limited}: {outcome:?}");
            };
            assert_eq!(failure.kind, FailureKind::RateLimited, "{limited}");
            let waited = failure.retry_at.map(|at| (at - before).num_seconds());
            match wait {
                Some(wait) => assert!(
                    waited.is_some_and(|waited| (wait..=wait + 1).contains(&waited)),
                    "{limited} {retry_after:?}: {waited:?}"
                ),
                None => assert_eq!(waited, None, "{limited} {retry_after:?}"),
            }
        }
    }
}

#[gpui::test]
async fn a_wait_asked_for_one_workspace_outlasts_another_s_failure(cx: &mut TestAppContext) {
    let server = Server::new(|sent| {
        if sent.url.starts_with("https://opencode.ai/_server?") {
            answer(200, WORKSPACES)
        } else if sent.header("x-org-id") == Some("wrk_abc123") {
            Answer {
                retry_after: Some("90"),
                ..answer(429, "")
            }
        } else {
            answer(503, "")
        }
    });

    let outcome = read(&server, PASTED, "", cx).await;

    let Outcome::Keep(failure) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(failure.kind, FailureKind::RateLimited);
    assert!(failure.retry_at.is_some());
}
