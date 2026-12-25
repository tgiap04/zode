use std::{
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
};

use futures::AsyncReadExt as _;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response};

use super::*;
use crate::codex_backend::tests::tokens;

/// What was written to the app-server.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl futures::AsyncWrite for Written {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

const GREETED: &str = r#"{"id":1,"result":{}}"#;

/// Talks to an app-server that prints `replies` and closes, and gives what it
/// made of that with the methods it was asked for.
async fn talk(replies: &[&str], cx: &TestAppContext) -> (Consumed, Vec<Value>) {
    talk_while(replies, true, cx).await
}

/// [`talk`] where the account asked about is still the one in use, or not.
async fn talk_while(
    replies: &[&str],
    still_theirs: bool,
    cx: &TestAppContext,
) -> (Consumed, Vec<Value>) {
    let written = Written::default();
    let asked = AtomicBool::new(false);
    let replies = replies.join("\n").into_bytes();
    let answer = converse(
        written.clone(),
        replies.as_slice(),
        "key-1",
        &cx.executor(),
        &asked,
        async move { still_theirs },
    )
    .await
    .unwrap_or_else(|| never_answered(&asked));
    let written = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
    let messages = written
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (answer, messages)
}

#[gpui::test]
async fn the_app_server_is_greeted_before_it_is_asked_for_a_reset(cx: &mut TestAppContext) {
    let notice = r#"{"method":"remoteControl/status/changed"}"#;
    let its_own = r#"{"id":2,"method":"made/up"}"#;
    let (answer, messages) = talk(
        &[
            notice,
            GREETED,
            its_own,
            "",
            r#"{"id":2,"result":{"outcome":"reset"}}"#,
        ],
        cx,
    )
    .await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::Reset));
    let methods: Vec<_> = messages
        .iter()
        .map(|message| message["method"].as_str())
        .collect();
    assert_eq!(
        methods,
        [
            Some("initialize"),
            Some("initialized"),
            Some(CONSUME_METHOD)
        ]
    );
    assert_eq!(messages[2]["params"], json!({"idempotencyKey": "key-1"}));
}

#[gpui::test]
async fn an_app_server_that_never_was_asked_used_nothing(cx: &mut TestAppContext) {
    for replies in [
        vec![],
        vec![r#"{"id":1,"error":{"code":1,"message":"no"}}"#],
    ] {
        let (answer, messages) = talk(&replies, cx).await;
        assert_eq!(answer, Consumed::Ended(ResetOutcome::Failed), "{replies:?}");
        assert_eq!(messages.len(), 1, "{replies:?}");
    }
}

#[gpui::test]
async fn an_app_server_that_was_asked_and_gives_no_clear_answer_leaves_it_open(
    cx: &mut TestAppContext,
) {
    for reply in [
        None,
        Some(r#"{"id":2,"error":{"code":-32603,"message":"upstream 500"}}"#),
        Some(r#"{"id":2,"error":{"code":-32600,"message":"something else"}}"#),
        Some(r#"{"id":2,"result":{"outcome":"made_up"}}"#),
        Some(r#"{"id":2,"result":null}"#),
    ] {
        let replies: Vec<_> = [GREETED].into_iter().chain(reply).collect();
        let (answer, _) = talk(&replies, cx).await;
        assert_eq!(
            answer,
            Consumed::Ended(ResetOutcome::Unconfirmed),
            "{reply:?}"
        );
    }
}

#[gpui::test]
async fn only_a_missing_method_sends_a_reset_to_the_endpoint(cx: &mut TestAppContext) {
    for error in [
        r#"{"id":2,"error":{"code":-32601,"message":"Method not found"}}"#,
        r#"{"id":2,"error":{"code":-32600,"message":"unknown variant `account/rateLimitResetCredit/consume`"}}"#,
    ] {
        let (answer, _) = talk(&[GREETED, error], cx).await;
        assert_eq!(answer, Consumed::NoSuchMethod, "{error}");
    }
}

#[gpui::test]
async fn no_app_server_is_started_in_a_test(cx: &mut TestAppContext) {
    let answer = CodexProgram::default()
        .consume(&cx.executor(), None, "key", async { true })
        .await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::Failed));
}

#[gpui::test]
async fn the_endpoint_is_asked_with_the_attempt_s_key(cx: &mut TestAppContext) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let kept = sent.clone();
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(move |mut request| {
        let kept = kept.clone();
        async move {
            let mut body = String::new();
            request.body_mut().read_to_string(&mut body).await?;
            kept.lock().unwrap().push((
                request.method().to_string(),
                request.uri().to_string(),
                request.headers()["authorization"].is_sensitive(),
                body,
            ));
            Ok(Response::new(AsyncBody::from(r#"{"code":"reset"}"#)))
        }
    });
    let executor = cx.executor();
    let outcome = consume_at_endpoint(&client, &executor, &tokens("made-up"), "key-1").await;
    assert_eq!(outcome, ResetOutcome::Reset);
    assert_eq!(
        *sent.lock().unwrap(),
        [(
            "POST".to_string(),
            CONSUME_URL.to_string(),
            true,
            r#"{"redeem_request_id":"key-1"}"#.to_string()
        )]
    );

    let expired = tokens(&crate::codex_auth::tests::token("old", Some(1)));
    let outcome = consume_at_endpoint(&client, &executor, &expired, "key-1").await;
    assert_eq!(outcome, ResetOutcome::SignInRefused);
    assert_eq!(sent.lock().unwrap().len(), 1, "a lapsed token is not sent");
}

/// The app-server takes a while to start, and reads the sign-in as it does.
#[gpui::test]
async fn another_account_by_the_time_it_has_greeted_is_not_asked(cx: &mut TestAppContext) {
    let answered = r#"{"id":2,"result":{"outcome":"reset"}}"#;
    let (answer, messages) = talk_while(&[GREETED, answered], false, cx).await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::AccountChanged));
    let methods: Vec<_> = messages
        .iter()
        .map(|message| message["method"].as_str())
        .collect();
    assert_eq!(methods, [Some("initialize"), Some("initialized")]);
}

/// The same words come from any reply that could not be decoded, one after the
/// credit was used among them.
#[gpui::test]
async fn another_unknown_variant_is_not_a_missing_method(cx: &mut TestAppContext) {
    let error = r#"{"id":2,"error":{"code":-32600,"message":"unknown variant `x`"}}"#;
    let (answer, _) = talk(&[GREETED, error], cx).await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::Unconfirmed));
}

/// An installed `codex` is a script that starts the real one.
#[cfg(windows)]
#[gpui::test]
async fn the_app_server_s_whole_tree_goes_with_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let script = |name: &str, line: &str| {
        let program = folder.path().join(name);
        std::fs::write(&program, format!("@echo off\r\n{line}\r\n")).unwrap();
        program
    };
    script(
        "real.cmd",
        "for /L %%i in (1,1,200000) do echo x>>\"%~dp0beat\"",
    );
    let shim = script("shim.cmd", "cmd /d /c \"%~dp0real.cmd\"");
    let beat = folder.path().join("beat");
    let size = || std::fs::metadata(&beat).map_or(0, |beat| beat.len());
    let executor = cx.executor();
    let asking = cx.executor().spawn(async move {
        let asked = AtomicBool::new(false);
        CodexProgram::default()
            .ask_program(&shim, &executor, None, "key", &asked, async { true })
            .await
    });
    cx.run_until_parked();
    let since = std::time::Instant::now();
    while size() == 0 && since.elapsed() < Duration::from_secs(30) {
        std::thread::yield_now();
    }
    assert!(size() > 0, "the script did not start");
    cx.executor()
        .advance_clock(START_TIMEOUT + Duration::from_secs(1));
    assert_eq!(asking.await, None);

    // The whole tree is told at once and goes in its own time.
    let since = std::time::Instant::now();
    let mut left = size();
    while since.elapsed() < Duration::from_millis(500) {
        std::thread::yield_now();
    }
    left = left.max(size());
    let since = std::time::Instant::now();
    while since.elapsed() < Duration::from_millis(500) {
        std::thread::yield_now();
    }
    assert_eq!(size(), left, "the real app-server is still running");
}

/// Asked, and then drowned out: whether the reset was used is not known.
#[gpui::test]
async fn a_line_without_end_from_the_app_server_leaves_the_reset_open(cx: &mut TestAppContext) {
    let flood = "x".repeat(2 * 1024 * 1024);
    let used = r#"{"id":2,"result":{"outcome":"reset"}}"#;

    let (answer, _) = talk(&[GREETED, &flood, used], cx).await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::Unconfirmed));

    let (answer, messages) = talk(&[&flood, GREETED, used], cx).await;
    assert_eq!(answer, Consumed::Ended(ResetOutcome::Failed));
    assert_eq!(messages.len(), 1, "it was not asked");
}
