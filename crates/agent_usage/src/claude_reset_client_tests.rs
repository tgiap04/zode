use std::sync::Mutex;

use futures::AsyncReadExt as _;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response};

use super::*;

const USER_AGENT: &str = "claude-cli/2.1.300 (external, cli)";

struct Sent {
    method: String,
    url: String,
    headers: http_client::http::HeaderMap,
    body: String,
}

fn server(status: u16, body: &'static str) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<Sent>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let kept = sent.clone();
    let client = FakeHttpClient::create(move |mut request| {
        let kept = kept.clone();
        async move {
            let mut text = String::new();
            request.body_mut().read_to_string(&mut text).await?;
            kept.lock().unwrap().push(Sent {
                method: request.method().to_string(),
                url: request.uri().to_string(),
                headers: request.headers().clone(),
                body: text,
            });
            Ok(Response::builder()
                .status(status)
                .header("retry-after", "30")
                .body(AsyncBody::from(body))?)
        }
    });
    (client, sent)
}

async fn redeemed(
    status: u16,
    body: &'static str,
    cx: &TestAppContext,
) -> (ResetOutcome, Vec<Sent>) {
    let (client, sent) = server(status, body);
    let executor = cx.executor();
    let caller = Caller {
        http_client: &client,
        executor: &executor,
        token: "made-up-token",
        user_agent: USER_AGENT,
    };
    let redeem = redeem(&caller, "made-up-org").expect("it can be sent");
    let answer = redeem
        .send(&client, &executor, "grant_1", "request-1")
        .await
        .0;
    let sent = std::mem::take(&mut *sent.lock().unwrap());
    (answer, sent)
}

#[gpui::test]
async fn using_a_claude_reset_is_one_post_for_the_organization(cx: &mut TestAppContext) {
    let (answer, sent) = redeemed(200, r#"{"result":"reset"}"#, cx).await;
    assert_eq!(answer, ResetOutcome::Reset);
    let [sent] = sent.as_slice() else {
        panic!("{} requests", sent.len());
    };
    assert_eq!(sent.method, "POST");
    assert_eq!(
        sent.url,
        "https://api.anthropic.com/api/organizations/made-up-org/reset_rate_limits"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&sent.body).unwrap(),
        json!({"program": "cedar_ember", "grant_id": "grant_1", "request_id": "request-1"})
    );
    for (name, value) in [
        ("authorization", "Bearer made-up-token"),
        ("anthropic-beta", "oauth-2025-04-20"),
        ("user-agent", USER_AGENT),
        ("content-type", "application/json"),
    ] {
        assert_eq!(sent.headers[name], value);
    }
    assert!(sent.headers["authorization"].is_sensitive());
}

#[gpui::test]
async fn each_answer_to_a_claude_reset_has_its_outcome(cx: &mut TestAppContext) {
    for (status, body, outcome) in [
        (
            200,
            r#"{"result":"already_used"}"#,
            ResetOutcome::AlreadyUsed,
        ),
        (200, r#"{"result":"not_limited"}"#, ResetOutcome::NotLimited),
        (200, r#"{"result":"cooldown"}"#, ResetOutcome::Cooldown),
        (200, r#"{"result":"ineligible"}"#, ResetOutcome::Ineligible),
        (
            200,
            r#"{"result":"unavailable","reason":"not_next_grant"}"#,
            ResetOutcome::NotNext,
        ),
        (
            200,
            r#"{"result":"unavailable","reason":"expired"}"#,
            ResetOutcome::Expired,
        ),
        (
            200,
            r#"{"result":"unavailable","reason":"paused"}"#,
            ResetOutcome::Unavailable,
        ),
        (
            200,
            r#"{"result":"unavailable","reason":"unknown_grant"}"#,
            ResetOutcome::Unavailable,
        ),
        (
            200,
            r#"{"result":"unavailable","reason":"made_up"}"#,
            ResetOutcome::Unconfirmed,
        ),
        (200, r#"{"result":"made_up"}"#, ResetOutcome::Unconfirmed),
        (200, "<html>", ResetOutcome::Unconfirmed),
        (200, "", ResetOutcome::Unconfirmed),
        (302, "", ResetOutcome::Unconfirmed),
        (400, "", ResetOutcome::Failed),
        (401, "", ResetOutcome::SignInRefused),
        (403, "", ResetOutcome::SignInRefused),
        (404, "", ResetOutcome::Failed),
        (408, "", ResetOutcome::Unconfirmed),
        (409, "", ResetOutcome::Unconfirmed),
        (425, "", ResetOutcome::Unconfirmed),
        (429, "", ResetOutcome::RateLimited),
        (500, "", ResetOutcome::Unconfirmed),
        (502, "", ResetOutcome::Unconfirmed),
        (504, "", ResetOutcome::Unconfirmed),
    ] {
        let (answer, sent) = redeemed(status, body, cx).await;
        assert_eq!(answer, outcome, "{status} {body}");
        assert_eq!(
            sent.len(),
            1,
            "{status} {body}: asked once, whatever comes back"
        );
    }
}

#[gpui::test]
async fn a_claude_reset_with_no_reply_is_not_confirmed(cx: &mut TestAppContext) {
    let client: Arc<dyn HttpClient> =
        FakeHttpClient::create(|_| async { anyhow::bail!("made-up: connection lost") });
    let executor = cx.executor();
    let caller = Caller {
        http_client: &client,
        executor: &executor,
        token: "t",
        user_agent: USER_AGENT,
    };
    let redeem = redeem(&caller, "org").expect("it can be sent");
    let (answer, _) = redeem.send(&client, &executor, "grant", "request").await;
    assert_eq!(answer, ResetOutcome::Unconfirmed);
}

#[gpui::test]
fn an_organization_that_would_change_the_address_is_refused(cx: &mut TestAppContext) {
    let (client, _) = server(200, "");
    let executor = cx.executor();
    let caller = Caller {
        http_client: &client,
        executor: &executor,
        token: "t",
        user_agent: USER_AGENT,
    };
    assert!(redeem(&caller, "0f-A_9").is_some());
    for organization in ["", "a/b", "..", "a?b", "a b", "a%2f"] {
        assert!(redeem(&caller, organization).is_none(), "{organization}");
    }
}

#[gpui::test]
async fn the_grants_are_read_with_a_get_as_the_cli(cx: &mut TestAppContext) {
    let (client, sent) = server(
        200,
        r#"{"cedar_ember":{"eligible":true,"grants":[
            {"id":"g","resets_left":1,"usable_now":true,"clears":["five_hour"]}]}}"#,
    );
    let executor = cx.executor();
    let ask = async |client: Arc<dyn HttpClient>| {
        grants(Caller {
            http_client: &client,
            executor: &executor,
            token: "t",
            user_agent: USER_AGENT,
        })
        .await
    };
    assert!(matches!(ask(client).await, Grants::Read(_)));
    {
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].method.as_str(), sent[0].url.as_str()),
            ("GET", GRANTS_URL)
        );
        assert_eq!(sent[0].headers["user-agent"], USER_AGENT);
    }
    assert!(
        matches!(ask(server(429, "").0).await, Grants::RateLimited(Some(wait)) if wait.as_secs() == 30)
    );
    assert!(matches!(ask(server(403, "").0).await, Grants::Refused));
    assert!(matches!(ask(server(500, "").0).await, Grants::Unknown));
    assert!(matches!(
        ask(server(200, "<html>").0).await,
        Grants::Unknown
    ));
    // Only an answer about the grants says that there are none.
    for (body, says_so) in [
        ("{}", false),
        (r#"{"cedar_ember":null}"#, false),
        (r#"{"cedar_ember":{"eligible":true}}"#, false),
        (
            r#"{"cedar_ember":{"eligible":true,"grants":[{"id":7}]}}"#,
            false,
        ),
        (r#"{"cedar_ember":{"eligible":true,"grants":[]}}"#, true),
        (
            r#"{"cedar_ember":{"eligible":false,"ineligible_reason":"surface","grants":[]}}"#,
            false,
        ),
        (r#"{"cedar_ember":{"grants":[]}}"#, false),
        (
            r#"{"cedar_ember":{"eligible":true,"grants":[{"id":"spent","resets_left":0}]}}"#,
            true,
        ),
    ] {
        let read = ask(server(200, body).0).await;
        let none = matches!(&read, Grants::Read(resets) if resets.left().count == 0);
        assert_eq!(none, says_so, "{body}");
        assert_eq!(matches!(read, Grants::Unknown), !says_so, "{body}");
    }
}
