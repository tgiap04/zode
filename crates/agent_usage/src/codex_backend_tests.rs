use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use chrono::{TimeDelta, Utc};
use gpui::TestAppContext;
use http_client::{FakeHttpClient, RedirectPolicy, Response};

use super::*;
use crate::{
    WindowKind,
    codex_auth::{
        Login, parse_login,
        tests::{ACCOUNT, signed_in, token},
    },
};

pub(crate) const REPLY: &str = r#"{"plan_type":"pro",
    "rate_limit":{
        "primary_window":{"used_percent":12,"limit_window_seconds":18000,"reset_at":4102444800},
        "secondary_window":{"used_percent":34,"limit_window_seconds":604800,"reset_at":4102444800}},
    "credits":{"has_credits":true,"unlimited":false,"balance":"12.50"},
    "rate_limit_reset_credits":{"available_count":0}}"#;

/// What a request looked like to the server.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String, bool)>,
    pub(crate) redirects_followed: bool,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, ..)| header.eq_ignore_ascii_case(name))
            .map(|(_, value, _)| value.as_str())
    }
}

/// A server that answers every request with `status` and `body`.
pub(crate) struct Server {
    pub(crate) status: Arc<AtomicU16>,
    pub(crate) seen: Arc<Mutex<Vec<Seen>>>,
    pub(crate) client: Arc<dyn HttpClient>,
}

impl Server {
    pub(crate) fn answering(status: u16, body: &str) -> Self {
        Self::with_headers(status, body, Vec::new())
    }

    pub(crate) fn with_headers(
        status: u16,
        body: &str,
        headers: Vec<(&'static str, String)>,
    ) -> Self {
        let status = Arc::new(AtomicU16::new(status));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (answered, record, body) = (status.clone(), seen.clone(), body.to_string());
        let client = FakeHttpClient::create(move |request| {
            record.lock().expect("not poisoned").push(Seen {
                method: request.method().to_string(),
                url: request.uri().to_string(),
                headers: request
                    .headers()
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.to_string(),
                            value.to_str().unwrap_or_default().to_string(),
                            value.is_sensitive(),
                        )
                    })
                    .collect(),
                redirects_followed: !matches!(
                    request.extensions().get::<RedirectPolicy>(),
                    Some(RedirectPolicy::NoFollow)
                ),
            });
            let status = answered.load(Ordering::SeqCst);
            let mut response = Response::builder().status(status);
            for (name, value) in &headers {
                response = response.header(*name, value);
            }
            let response = response.body(body.clone().into());
            async move { Ok(response?) }
        });
        Self {
            status,
            seen,
            client,
        }
    }

    pub(crate) fn requests(&self) -> usize {
        self.seen.lock().expect("not poisoned").len()
    }

    pub(crate) fn backend(&self, cx: &TestAppContext) -> Backend {
        Backend {
            http_client: self.client.clone(),
            executor: cx.executor(),
            guard: CodexGuard::default(),
        }
    }
}

pub(crate) fn tokens(access: &str) -> Tokens {
    match parse_login(signed_in(access).as_bytes()) {
        Some(Login::ChatGpt(tokens)) => tokens,
        other => panic!("expected a ChatGPT sign-in, got {other:?}"),
    }
}

fn kind(answer: Result<Answer, Failure>) -> Option<FailureKind> {
    answer.err().map(|failure| failure.kind)
}

#[gpui::test]
async fn the_request_is_zode_s_own_and_carries_the_token_once(cx: &mut TestAppContext) {
    let server = Server::answering(200, REPLY);
    let access = token("headers", None);
    let answer = server.backend(cx).ask(&tokens(&access)).await;
    assert!(answer.is_ok(), "{answer:?}");

    let seen = server.seen.lock().expect("not poisoned").clone();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.url, "https://chatgpt.com/backend-api/wham/usage");
    assert!(!request.redirects_followed);
    let bearer = format!("Bearer {access}");
    for (name, value) in [
        ("Authorization", bearer.as_str()),
        ("ChatGPT-Account-Id", ACCOUNT),
        ("User-Agent", "Zode"),
        ("OpenAI-Beta", "codex-1"),
        ("originator", "zode"),
    ] {
        assert_eq!(request.header(name), Some(value), "{name}");
    }
    assert_eq!(request.headers.len(), 5, "nothing else: {request:?}");
    for (name, _, sensitive) in &request.headers {
        let secret = ["authorization", "chatgpt-account-id"].contains(&name.as_str());
        assert_eq!(*sensitive, secret, "{name}");
    }
}

#[gpui::test]
async fn no_account_header_is_made_up(cx: &mut TestAppContext) {
    let server = Server::answering(200, REPLY);
    let Some(Login::ChatGpt(tokens)) = parse_login(br#"{"tokens":{"access_token":"made-up"}}"#)
    else {
        panic!("a ChatGPT sign-in");
    };
    assert!(server.backend(cx).ask(&tokens).await.is_ok());
    let seen = server.seen.lock().expect("not poisoned")[0].clone();
    assert_eq!(seen.header("ChatGPT-Account-Id"), None);
}

#[gpui::test]
async fn a_redirect_is_not_followed(cx: &mut TestAppContext) {
    let server = Server::with_headers(
        302,
        "",
        vec![("location", "https://elsewhere.example/usage".to_string())],
    );
    let answer = server.backend(cx).ask(&tokens("made-up")).await;
    assert_eq!(kind(answer), Some(FailureKind::Unknown));
    let seen = server.seen.lock().expect("not poisoned").clone();
    assert_eq!(seen.len(), 1, "one request, to chatgpt.com: {seen:?}");
    assert!(seen[0].url.starts_with("https://chatgpt.com/"));
    assert!(!seen[0].redirects_followed);
}

#[test]
fn the_reply_gives_the_plan_the_windows_and_the_credits() {
    let answer = parse(REPLY).expect("a reply");
    assert_eq!(answer.plan, Some("pro".into()));
    let summary = |window: &Option<crate::UsageWindow>| {
        window.as_ref().map(|window| (window.percent, window.kind))
    };
    assert_eq!(summary(&answer.session), Some((12, WindowKind::Session)));
    assert_eq!(summary(&answer.weekly), Some((34, WindowKind::Weekly)));
    assert_eq!(answer.monthly, None);
    assert_eq!(
        answer.credits.flatten().and_then(|credits| credits.balance),
        Some("12.50".into())
    );

    // A length is rounded up to whole minutes, so 17 941 s is still a session.
    let answer = parse(
        r#"{"plan_type":"team","rate_limit":{
            "primary_window":{"used_percent":1,"limit_window_seconds":17941}},
            "spend_control":{"individual_limit":{"remaining_percent":10}}}"#,
    )
    .expect("a reply");
    assert_eq!(summary(&answer.session), Some((1, WindowKind::Session)));
    assert_eq!(answer.monthly, None, "there is a session");

    let answer = parse(
        r#"{"plan_type":"unknown","rate_limit":null,
            "spend_control":{"individual_limit":{"remaining_percent":25,"reset_at":4102444800}}}"#,
    )
    .expect("a reply");
    assert_eq!(answer.plan, None);
    assert_eq!(answer.monthly.map(|window| window.percent), Some(75));
}

#[test]
fn a_reply_without_a_plan_type_is_not_a_usage_reply() {
    for body in [
        r#"{"rate_limit":{"primary_window":{"used_percent":1}}}"#,
        r#"{"plan_type":null}"#,
        r#"{"plan_type":5}"#,
        "<html>sign in</html>",
        "",
    ] {
        assert_eq!(kind(parse(body)), Some(FailureKind::Parse), "{body}");
    }
}

#[gpui::test]
async fn an_endless_reply_is_not_read(cx: &mut TestAppContext) {
    let padding = " ".repeat(MAX_REPLY_BYTES as usize);
    let server = Server::answering(200, &format!(r#"{{"plan_type":"pro"}}{padding}"#));
    let answer = server.backend(cx).ask(&tokens("made-up")).await;
    assert_eq!(kind(answer), Some(FailureKind::Parse));
}

#[gpui::test]
async fn each_refusal_names_its_kind_without_the_body(cx: &mut TestAppContext) {
    for (status, expected) in [
        (401, FailureKind::StaleToken),
        (403, FailureKind::Unknown),
        (404, FailureKind::Unknown),
        (429, FailureKind::RateLimited),
        (500, FailureKind::Server),
        (503, FailureKind::Server),
    ] {
        let server = Server::answering(status, "made-up body that echoes a secret");
        let failure = server
            .backend(cx)
            .ask(&tokens("made-up"))
            .await
            .expect_err("refused");
        assert_eq!(failure.kind, expected, "{status}");
        assert!(!failure.message.contains("secret"), "{failure:?}");
    }
    let client = FakeHttpClient::create(|_| async { Err(anyhow::anyhow!("offline")) });
    let backend = Backend {
        http_client: client,
        executor: cx.executor(),
        guard: CodexGuard::default(),
    };
    assert_eq!(
        kind(backend.ask(&tokens("made-up")).await),
        Some(FailureKind::Network)
    );
}

#[gpui::test]
async fn a_server_that_never_answers_is_given_up_on(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|_| futures::future::pending());
    let backend = Backend {
        http_client: client,
        executor: cx.executor(),
        guard: CodexGuard::default(),
    };
    let started = cx.executor().now();
    assert_eq!(
        kind(backend.ask(&tokens("made-up")).await),
        Some(FailureKind::Network)
    );
    assert_eq!(
        cx.executor().now() - started,
        Duration::from_secs(10),
        "ten seconds"
    );
}

#[gpui::test]
async fn a_rate_limit_carries_the_wait_the_server_named(cx: &mut TestAppContext) {
    let server = Server::with_headers(429, "", vec![("retry-after", "600".to_string())]);
    let before = Utc::now();
    let failure = server
        .backend(cx)
        .ask(&tokens("made-up"))
        .await
        .expect_err("refused");
    let retry_at = failure.retry_at.expect("a time to ask again");
    assert!(retry_at >= before + TimeDelta::seconds(600));
    assert!(retry_at <= Utc::now() + TimeDelta::seconds(600));
}

#[gpui::test]
async fn an_expired_token_is_not_sent(cx: &mut TestAppContext) {
    let server = Server::answering(200, REPLY);
    let expired = token("expired", Some(Utc::now().timestamp() - 1));
    let answer = server.backend(cx).ask(&tokens(&expired)).await;
    assert_eq!(kind(answer), Some(FailureKind::DelegatedRefresh));
    assert_eq!(server.requests(), 0);

    let fresh = token("fresh", Some(Utc::now().timestamp() + 3_600));
    assert!(server.backend(cx).ask(&tokens(&fresh)).await.is_ok());
    assert_eq!(server.requests(), 1);
}

#[gpui::test]
async fn a_token_refused_three_times_is_sent_again_only_when_asked(cx: &mut TestAppContext) {
    let server = Server::answering(401, REPLY);
    let mut backend = server.backend(cx);
    let access = tokens("made-up");
    for _ in 0..6 {
        assert_eq!(
            kind(backend.ask(&access).await),
            Some(FailureKind::StaleToken),
            "a held read says what the refusal said"
        );
    }
    assert_eq!(server.requests(), 3);

    backend.guard = backend.guard.for_read(true);
    assert_eq!(
        kind(backend.ask(&access).await),
        Some(FailureKind::StaleToken)
    );
    assert_eq!(
        kind(backend.ask(&access).await),
        Some(FailureKind::StaleToken)
    );
    assert_eq!(server.requests(), 4, "one try");

    // Another token is another sign-in.
    server.status.store(200, Ordering::SeqCst);
    assert!(backend.ask(&tokens("another")).await.is_ok());
    assert_eq!(server.requests(), 5);
}

#[gpui::test]
async fn a_held_token_refused_with_403_is_no_answer(cx: &mut TestAppContext) {
    let server = Server::answering(403, "");
    let backend = server.backend(cx);
    for _ in 0..4 {
        assert_eq!(
            kind(backend.ask(&tokens("made-up")).await),
            Some(FailureKind::Unknown)
        );
    }
    assert_eq!(server.requests(), 3);
}

#[gpui::test]
async fn only_refusals_are_strikes(cx: &mut TestAppContext) {
    let server = Server::answering(429, "");
    let backend = server.backend(cx);
    let access = tokens("made-up");
    let mut sent = 0;
    let mut ask = async |status: u16| {
        server.status.store(status, Ordering::SeqCst);
        backend.ask(&access).await.ok();
        sent += 1;
        sent
    };
    for status in [401, 429, 500, 302, 401, 429, 503] {
        let sent = ask(status).await;
        assert_eq!(server.requests(), sent, "{status} is no third strike");
    }
    // An answer starts the count again.
    for status in [200, 401, 401, 429] {
        let sent = ask(status).await;
        assert_eq!(server.requests(), sent, "{status}");
    }
    let sent = ask(401).await;
    assert_eq!(server.requests(), sent);
    ask(200).await;
    assert_eq!(server.requests(), sent, "held");
}

/// L1
#[test]
fn a_count_the_server_writes_with_a_decimal_point_is_read() {
    let answer = parse(
        r#"{"plan_type":"pro","rate_limit":{
            "primary_window":{"used_percent":1,"limit_window_seconds":604800.0,"reset_at":4102444800.0}}}"#,
    )
    .expect("a reply");
    assert_eq!(answer.session, None, "a week by its length");
    let weekly = answer.weekly.expect("the week");
    assert_eq!(weekly.kind, WindowKind::Weekly);
    assert_eq!(
        weekly.resets_at.map(|at| at.timestamp()),
        Some(4_102_444_800)
    );

    let answer = parse(
        r#"{"plan_type":"pro",
            "spend_control":{"individual_limit":{"remaining_percent":25,"reset_at":4102444800.0}}}"#,
    )
    .expect("a reply");
    assert_eq!(
        answer
            .monthly
            .and_then(|window| window.resets_at)
            .map(|at| at.timestamp()),
        Some(4_102_444_800)
    );
}

/// L3: held across the wait for the answer.
#[gpui::test]
async fn a_fourth_request_does_not_join_three_still_out(cx: &mut TestAppContext) {
    let sent = Arc::new(AtomicU16::new(0));
    let client = FakeHttpClient::create({
        let sent = sent.clone();
        move |_| {
            sent.fetch_add(1, Ordering::SeqCst);
            futures::future::pending()
        }
    });
    let backend = Arc::new(Backend {
        http_client: client,
        executor: cx.executor(),
        guard: CodexGuard::default(),
    });
    let ask = || {
        cx.background_executor.spawn({
            let backend = backend.clone();
            async move { backend.ask(&tokens("made-up")).await.map(drop) }
        })
    };
    let out: Vec<_> = (0..4).map(|_| ask()).collect();
    cx.run_until_parked();
    assert_eq!(sent.load(Ordering::SeqCst), 3);

    // Dropped reads are over, and no refusal was heard from them.
    drop(out);
    cx.run_until_parked();
    let _again = ask();
    cx.run_until_parked();
    assert_eq!(sent.load(Ordering::SeqCst), 4);
}
