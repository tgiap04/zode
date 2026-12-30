//! The forwarder from an agent's lines to a made-up server and back, with the
//! sign-in in a credential store in memory.

use std::rc::Rc;

use futures::TryStreamExt as _;
use gpui::TestAppContext;
use http_client::FakeHttpClient;
use parking_lot::Mutex as SyncMutex;

use super::*;
use crate::shared_sign_in::tests::{ADDRESS, Fixture, answer};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    uri: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

type Answer = Arc<dyn Fn(&Seen) -> Response<AsyncBody> + Send + Sync>;

/// An MCP server that notes what it is asked.
struct FakeMcp {
    seen: Arc<SyncMutex<Vec<Seen>>>,
    http_client: Arc<dyn HttpClient>,
}

impl FakeMcp {
    fn new(
        cx: &TestAppContext,
        respond: impl Fn(&Seen) -> Response<AsyncBody> + Send + Sync + 'static,
    ) -> Self {
        let respond: Answer = Arc::new(respond);
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let executor = cx.background_executor.clone();
        let http_client = FakeHttpClient::create({
            let seen = seen.clone();
            move |mut request| {
                let (respond, seen, executor) = (respond.clone(), seen.clone(), executor.clone());
                async move {
                    assert_eq!(
                        request.extensions().get::<RedirectPolicy>(),
                        Some(&RedirectPolicy::NoFollow)
                    );
                    let mut body = String::new();
                    request.body_mut().read_to_string(&mut body).await?;
                    let entry = Seen {
                        method: request.method().to_string(),
                        uri: request.uri().to_string(),
                        headers: request
                            .headers()
                            .iter()
                            .map(|(name, value)| {
                                (name.to_string(), value.to_str().unwrap().to_string())
                            })
                            .collect(),
                        body: serde_json::from_str(&body).unwrap_or_default(),
                    };
                    seen.lock().push(entry.clone());
                    if entry.body["params"]["name"] == "slow" {
                        executor.timer(Duration::from_secs(60)).await;
                    }
                    Ok(respond(&entry))
                }
            }
        });
        Self { seen, http_client }
    }

    fn server(&self, access: Option<SharedAccess>) -> RemoteServer {
        RemoteServer::new(
            self.http_client.clone(),
            Url::parse(ADDRESS).unwrap(),
            &BTreeMap::from([
                (
                    "Authorization".to_string(),
                    "Bearer typed-secret".to_string(),
                ),
                ("X-Team".to_string(), "blue".to_string()),
            ]),
            access,
        )
        .unwrap()
    }

    fn tokens_seen(&self) -> Vec<String> {
        self.seen
            .lock()
            .iter()
            .filter_map(|seen| seen.headers.get("authorization").cloned())
            .collect()
    }
}

fn ok(seen: &Seen, result: Value) -> Response<AsyncBody> {
    let body = json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": result });
    answer(200, &serde_json::to_string_pretty(&body).unwrap()).unwrap()
}

fn status(status: u16) -> Response<AsyncBody> {
    answer(status, "access-secret-0 is not known here").unwrap()
}

fn moved(to: &str) -> Response<AsyncBody> {
    Response::builder()
        .status(307)
        .header("Location", to)
        .body(AsyncBody::empty())
        .unwrap()
}

fn request(id: u32, method: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method }).to_string()
}

/// What an agent that says `lines` and then leaves is told.
async fn talk(server: &RemoteServer, lines: &[String]) -> Vec<Value> {
    let heard = Rc::new(RefCell::new(Vec::new()));
    let (agent, input) = mpsc::unbounded();
    let answers = lines.iter().filter(|line| line.contains("\"id\"")).count();
    for line in lines {
        agent.unbounded_send(line.clone()).unwrap();
    }
    let agent = RefCell::new(Some(agent));
    forward(server, input, |line| {
        assert!(!line.contains('\n'));
        let mut heard = heard.borrow_mut();
        heard.push(serde_json::from_str::<Value>(line).unwrap());
        let answered = heard.iter().filter(|message| message["id"].is_u64());
        if answered.count() >= answers {
            agent.borrow_mut().take();
        }
        Ok(())
    })
    .await
    .unwrap();
    heard.take()
}

#[gpui::test]
async fn an_agent_uses_a_signed_in_server_without_seeing_a_token(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    let mcp = FakeMcp::new(cx, |seen| match seen.body["method"].as_str() {
        Some("initialize") => {
            let mut response = ok(seen, json!({ "protocolVersion": "2025-06-18" }));
            response
                .headers_mut()
                .insert(SESSION_ID, HeaderValue::from_static("the-session"));
            response
        }
        Some("tools/list") => {
            let id = &seen.body["id"];
            let stream = format!(
                ": hello\n\nevent: message\ndata: {{\"jsonrpc\":\"2.0\",\ndata: \
                 \"method\":\"notifications/progress\"}}\n\ndata:{{\"jsonrpc\":\"2.0\",\"id\":{id},\
                 \"result\":{{\"tools\":[]}}}}\n\n"
            );
            Response::builder()
                .header("Content-Type", "text/event-stream; charset=utf-8")
                .body(AsyncBody::from(stream))
                .unwrap()
        }
        _ => Response::builder()
            .status(202)
            .body(AsyncBody::from("{}"))
            .unwrap(),
    });
    let server = mcp.server(Some(fixture.access(cx)));
    let mut heard = talk(
        &server,
        &[
            request(1, "initialize"),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        ],
    )
    .await;
    heard.extend(talk(&server, &[request(2, "tools/list")]).await);
    server.finish(&cx.background_executor).await;

    assert!(
        heard.iter().all(|message| message["jsonrpc"] == "2.0"),
        "an accepted notification is answered with nothing: {heard:?}"
    );
    assert_eq!(heard[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(heard.last().unwrap()["result"]["tools"], json!([]));
    assert!(!format!("{heard:?}").contains("secret"));
    let seen = mcp.seen.lock().clone();
    let first = &seen[0].headers;
    assert_eq!(first["authorization"], "Bearer access-secret-1", "renewed");
    assert_eq!(first["x-team"], "blue");
    assert!(!first.contains_key(SESSION_ID));
    for later in &seen[1..] {
        assert_eq!(later.headers[SESSION_ID], "the-session");
        assert_eq!(later.headers[PROTOCOL_VERSION], "2025-06-18");
        assert_eq!(later.headers["authorization"], "Bearer access-secret-1");
    }
    assert_eq!(seen.last().unwrap().method, "DELETE");
}

#[gpui::test]
async fn a_refused_token_is_renewed_and_tried_once_more(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    let mcp = FakeMcp::new(cx, |seen| {
        if seen.headers["authorization"] == "Bearer access-secret-1" {
            ok(seen, json!({}))
        } else {
            status(401)
        }
    });
    let server = mcp.server(Some(fixture.access(cx)));
    let heard = talk(&server, &[request(1, "ping")]).await;
    assert_eq!(heard[0]["result"], json!({}));
    assert_eq!(
        mcp.tokens_seen(),
        ["Bearer access-secret-0", "Bearer access-secret-1"]
    );
}

#[gpui::test]
async fn a_server_that_refuses_the_renewed_token_too_is_not_asked_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    let mcp = FakeMcp::new(cx, |_| status(401));
    let server = mcp.server(Some(fixture.access(cx)));
    let heard = talk(&server, &[request(7, "ping")]).await;
    assert_eq!(heard[0]["id"], 7);
    let message = heard[0]["error"]["message"].as_str().unwrap();
    assert_eq!(
        message,
        "Nobody is signed in to this server any more. Sign in again in Zode: Manage Agents, \
         MCP Servers."
    );
    assert_eq!(mcp.seen.lock().len(), 2);
    assert_eq!(fixture.server.token_requests.lock().len(), 1);
}

#[gpui::test]
async fn a_server_used_without_sign_in_that_refuses_is_blamed_on_its_saved_headers(
    cx: &mut TestAppContext,
) {
    let mcp = FakeMcp::new(cx, |_| status(401));
    let heard = talk(&mcp.server(None), &[request(7, "ping")]).await;
    assert_eq!(heard[0]["id"], 7);
    assert_eq!(
        heard[0]["error"]["message"],
        "The server refused the request (401). Check the headers saved for it, or sign in, in \
         Zode: Manage Agents, MCP Servers."
    );
    assert!(!heard[0].to_string().contains("secret"));
    assert_eq!(mcp.seen.lock().len(), 1);
}

#[gpui::test]
async fn nothing_follows_a_redirect_to_another_origin(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    for elsewhere in [
        "https://evil.example/mcp?from=mcp",
        "http://mcp.example.com/mcp",
        "https://mcp.example.com:8443/mcp",
        "//evil.example/mcp",
    ] {
        let mcp = FakeMcp::new(cx, move |_| moved(elsewhere));
        let server = mcp.server(Some(fixture.access(cx)));
        let heard = talk(&server, &[request(1, "ping")]).await;
        let message = heard[0]["error"]["message"].as_str().unwrap();
        assert!(message.contains("points to another address"), "{message}");
        assert_eq!(mcp.seen.lock().len(), 1, "{elsewhere}");
    }

    let mcp = FakeMcp::new(cx, |seen| {
        if seen.uri.ends_with("/mcp/") {
            ok(seen, json!({}))
        } else {
            moved("/mcp/")
        }
    });
    let server = mcp.server(Some(fixture.access(cx)));
    let heard = talk(&server, &[request(1, "ping")]).await;
    assert_eq!(heard[0]["result"], json!({}));
    assert_eq!(mcp.tokens_seen().len(), 2);

    let mcp = FakeMcp::new(cx, |_| moved("/mcp"));
    let heard = talk(&mcp.server(None), &[request(1, "ping")]).await;
    assert!(heard[0]["error"].is_object(), "a circle ends");
}

#[gpui::test]
async fn a_session_the_server_forgot_is_opened_again(cx: &mut TestAppContext) {
    let sessions = Arc::new(SyncMutex::new(0));
    let mcp = FakeMcp::new(cx, {
        let sessions = sessions.clone();
        move |seen| {
            if seen.body["method"] == "initialize" {
                let mut sessions = sessions.lock();
                *sessions += 1;
                let mut response = ok(seen, json!({ "protocolVersion": "2025-06-18" }));
                response.headers_mut().insert(
                    SESSION_ID,
                    HeaderValue::from_str(&sessions.to_string()).unwrap(),
                );
                return response;
            }
            // Forgets the first.
            if seen.headers[SESSION_ID] == "1" {
                return status(404);
            }
            if seen.body.get("id").is_none() {
                return Response::builder()
                    .status(202)
                    .body(AsyncBody::empty())
                    .unwrap();
            }
            ok(seen, json!({}))
        }
    });
    let server = mcp.server(None);
    let mut heard = talk(&server, &[request(1, "initialize")]).await;
    heard.extend(talk(&server, &[request(2, "ping"), request(3, "ping")]).await);
    assert_eq!(heard.len(), 3, "the second opening is not told: {heard:?}");
    assert!(heard.iter().all(|message| message["error"].is_null()));
    assert_eq!(*sessions.lock(), 2);
}

#[gpui::test]
async fn a_slow_answer_holds_nothing_else_up(cx: &mut TestAppContext) {
    let mcp = FakeMcp::new(cx, |seen| ok(seen, json!({})));
    let slow = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "slow" } });
    let heard = talk(&mcp.server(None), &[slow.to_string(), request(2, "ping")]).await;
    let ids: Vec<_> = heard.iter().map(|message| message["id"].clone()).collect();
    assert_eq!(ids, [2, 1]);
}

/// A server's end of a stream that is still open.
type OpenEnd = mpsc::UnboundedSender<std::io::Result<Vec<u8>>>;

fn say(end: &OpenEnd, message: &Value) {
    end.unbounded_send(Ok(format!("data: {message}\n\n").into_bytes()))
        .unwrap();
}

/// Answers each message on a stream that it then leaves open, as the
/// specification allows.
fn never_hangs_up(cx: &TestAppContext) -> (FakeMcp, Arc<SyncMutex<Vec<OpenEnd>>>) {
    let ends = Arc::new(SyncMutex::new(Vec::new()));
    let mcp = FakeMcp::new(cx, {
        let ends = ends.clone();
        move |seen| {
            let (end, stream) = mpsc::unbounded();
            if seen.body.get("id").is_some() {
                let result = json!({ "protocolVersion": "2025-06-18" });
                say(
                    &end,
                    &json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": result }),
                );
            }
            ends.lock().push(end);
            Response::builder()
                .header("Content-Type", "text/event-stream")
                .body(AsyncBody::from_reader(stream.into_async_read()))
                .unwrap()
        }
    });
    (mcp, ends)
}

#[gpui::test]
async fn an_answer_is_enough_when_the_server_leaves_its_stream_open(cx: &mut TestAppContext) {
    let (mcp, ends) = never_hangs_up(cx);
    let server = mcp.server(None);
    let heard = Rc::new(RefCell::new(Vec::new()));
    let (agent, input) = mpsc::unbounded();
    let _forwarding = cx.spawn({
        let heard = heard.clone();
        async move |_| {
            forward(&server, input, |line| {
                let message: Value = serde_json::from_str(line).unwrap();
                heard.borrow_mut().push(message);
                Ok(())
            })
            .await
        }
    });
    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    for line in [
        request(1, "initialize"),
        initialized.to_string(),
        request(2, "tools/list"),
    ] {
        agent.unbounded_send(line).unwrap();
    }
    cx.run_until_parked();
    let ids: Vec<_> = heard
        .take()
        .iter()
        .map(|heard| heard["id"].clone())
        .collect();
    assert_eq!(ids, [1, 2], "neither waits for the end of a stream");

    // What the server still says there is passed on.
    let news = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
    let open: Vec<OpenEnd> = ends.lock().clone();
    for end in &open {
        say(end, &news);
        cx.run_until_parked();
        assert_eq!(heard.take(), std::slice::from_ref(&news));
    }

    // They do not pile up without end.
    for id in 3..63 {
        agent.unbounded_send(request(id, "ping")).unwrap();
        cx.run_until_parked();
    }
    assert_eq!(heard.borrow().len(), 60);
    let still_open = ends.lock().iter().filter(|end| !end.is_closed()).count();
    assert!(still_open <= 16, "{still_open}");
    assert!(!ends.lock().last().unwrap().is_closed());
}

#[gpui::test]
async fn a_message_without_end_is_not_kept(cx: &mut TestAppContext) {
    let mcp = FakeMcp::new(cx, |seen| {
        const TOO_MUCH: usize = 33;
        let megabyte = || " ".repeat(1024 * 1024);
        let answer = json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": {} });
        let (content_type, body) = match seen.body["method"].as_str() {
            Some("line") => (
                "text/event-stream",
                format!("data: {}{answer}\n\n", megabyte().repeat(TOO_MUCH)),
            ),
            Some("event") => (
                "text/event-stream",
                format!(
                    "{}data: {answer}\n\n",
                    format!("data: {}\n", megabyte()).repeat(TOO_MUCH)
                ),
            ),
            _ => (
                "application/json",
                format!("{}{answer}", megabyte().repeat(TOO_MUCH)),
            ),
        };
        Response::builder()
            .header("Content-Type", content_type)
            .body(AsyncBody::from(body))
            .unwrap()
    });
    for method in ["line", "event", "body"] {
        let heard = talk(&mcp.server(None), &[request(1, method)]).await;
        let message = heard[0]["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("more than"), "{method}: {message:?}");
    }
}

#[gpui::test]
async fn an_agent_is_told_when_the_user_has_signed_out(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    let mcp = FakeMcp::new(cx, |seen| ok(seen, json!({})));
    let server = mcp.server(Some(fixture.access(cx)));
    let heard = talk(&server, &[request(1, "ping")]).await;
    assert_eq!(heard[0]["result"], json!({}));

    fixture
        .sign_ins
        .sign_out(&fixture.address, &cx.to_async())
        .await
        .unwrap();
    let heard = talk(&server, &[request(2, "ping")]).await;
    let message = heard[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("Sign in again in Zode"), "{message:?}");
    assert_eq!(mcp.seen.lock().len(), 1, "the token is not sent any more");
}

#[gpui::test]
async fn what_goes_wrong_is_told_without_what_anybody_else_said(cx: &mut TestAppContext) {
    let mcp = FakeMcp::new(cx, |seen| match seen.body["id"].as_u64() {
        Some(1) => status(500),
        Some(2) => answer(200, "").unwrap(),
        Some(3) => answer(
            400,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"no such tool"}}"#,
        )
        .unwrap(),
        Some(4) => answer(
            400,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"no"}}"#,
        )
        .unwrap(),
        _ => status(500),
    });
    let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
    let mut heard = talk(
        &mcp.server(None),
        &[
            notification.to_string(),
            request(1, "ping"),
            request(2, "ping"),
            request(3, "ping"),
            request(4, "ping"),
        ],
    )
    .await;
    heard.retain(|message| !message["id"].is_null());
    heard.sort_by_key(|message| message["id"].as_u64());
    let messages: Vec<_> = heard
        .iter()
        .map(|message| message["error"]["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        [
            "The server answered with error 500.",
            "The server closed the connection before it answered.",
            "no such tool",
            "The server answered with error 400.",
        ]
    );

    let quoted = unreachable(&anyhow::anyhow!(
        "error sending request for url (https://x.dev/mcp?key=secret)"
    ));
    assert!(!format!("{quoted} {quoted:?}").contains("secret"));
    let inner = unreachable(&anyhow::anyhow!("name not known").context("https://x.dev?key=secret"));
    assert_eq!(
        inner.to_string(),
        "The server could not be reached: name not known"
    );

    let refused = RemoteServer::new(
        mcp.http_client.clone(),
        Url::parse(ADDRESS).unwrap(),
        &BTreeMap::from([("X-Key".to_string(), "secret\n".to_string())]),
        None,
    );
    let error = format!("{:#}", refused.err().unwrap());
    assert!(error.contains("X-Key") && !error.contains("secret"));
}
