use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use http_client::{FakeHttpClient, Response};

use super::*;

const URL: &str = "https://usage.example/quota";

/// A server that answers `status` with `length` bytes, and what it was sent.
fn server(
    status: u16,
    length: usize,
) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<Request<AsyncBody>>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let kept = sent.clone();
    let client = FakeHttpClient::create(move |request| {
        kept.lock().unwrap().push(request);
        async move {
            Ok(Response::builder()
                .status(status)
                .header("retry-after", "7")
                .header("location", "https://elsewhere.example/")
                .body(AsyncBody::from("x".repeat(length)))?)
        }
    });
    (client, sent)
}

async fn ask(
    client: &Arc<dyn HttpClient>,
    url: &str,
    cx: &mut TestAppContext,
) -> Result<Reply, NoReply> {
    let key = secret_header("Bearer sk-made-up").expect("a header");
    let headers = vec![(HeaderName::from_static("authorization"), key)];
    get(
        client,
        &cx.executor(),
        url,
        headers,
        32,
        Duration::from_secs(15),
    )
    .await
}

#[gpui::test]
async fn the_key_goes_once_marked_sensitive_and_follows_no_redirect(cx: &mut TestAppContext) {
    let (client, sent) = server(302, 0);

    let reply = ask(&client, URL, cx).await.expect("a reply");

    assert_eq!(reply.status.as_u16(), 302);
    assert_eq!(reply.retry_after.as_deref(), Some("7"));
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].extensions().get::<RedirectPolicy>(),
        Some(&RedirectPolicy::NoFollow)
    );
    assert!(sent[0].headers()["authorization"].is_sensitive());
    assert_eq!(sent[0].headers()["user-agent"], "Zode");
    assert!(!format!("{:?}", sent[0].headers()).contains("sk-made-up"));
}

#[gpui::test]
async fn a_body_over_the_cap_is_refused_and_one_that_fills_it_is_read(cx: &mut TestAppContext) {
    let (full, _) = server(200, 32);
    assert_eq!(ask(&full, URL, cx).await.expect("a reply").body.len(), 32);

    let (over, _) = server(200, 33);
    assert_eq!(ask(&over, URL, cx).await.err(), Some(NoReply::TooLarge));
}

#[gpui::test]
async fn nothing_is_sent_in_the_clear(cx: &mut TestAppContext) {
    let (client, sent) = server(200, 0);

    let reply = ask(&client, "http://usage.example/quota", cx).await;

    assert_eq!(reply.err(), Some(NoReply::Unreachable));
    assert_eq!(sent.lock().unwrap().len(), 0);
}

#[gpui::test]
async fn a_server_that_never_answers_is_given_up_on(cx: &mut TestAppContext) {
    let client: Arc<dyn HttpClient> =
        FakeHttpClient::create(|_| async { std::future::pending().await });
    let executor = cx.executor();
    let waiting = cx.executor().spawn(async move {
        get(
            &client,
            &executor,
            URL,
            Vec::new(),
            32,
            Duration::from_secs(15),
        )
        .await
        .map(|_| ())
    });
    cx.executor().advance_clock(Duration::from_secs(16));

    assert_eq!(waiting.await, Err(NoReply::TimedOut));
}
