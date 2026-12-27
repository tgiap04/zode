//! Checks of made-up servers: programs of a few lines of shell and an HTTP
//! client that answers by itself. Nothing is reached.

use agent_toolkit::mcp_servers::parse;
use gpui::{
    TestAppContext,
    http_client::{AsyncBody, FakeHttpClient, Request, Response},
};

use super::*;

fn reach(
    respond: impl Fn(&str, &Value) -> Response<AsyncBody> + Send + Sync + 'static,
) -> (Reach, tempfile::TempDir) {
    let respond = Arc::new(respond);
    let http_client = FakeHttpClient::create(move |mut request: Request<AsyncBody>| {
        let respond = respond.clone();
        async move {
            let mut body = String::new();
            request.body_mut().read_to_string(&mut body).await?;
            let path = request.uri().path().to_string();
            Ok(respond(
                &path,
                &serde_json::from_str(&body).unwrap_or_default(),
            ))
        }
    });
    let locks = tempfile::tempdir().unwrap();
    let store = Arc::new(super::super::tests::Store::default());
    let sign_ins = SharedSignIns::new(store, http_client.clone(), locks.path().to_path_buf());
    let reach = Reach {
        http_client,
        sign_ins,
    };
    (reach, locks)
}

fn answer(status: u16, body: Value) -> Response<AsyncBody> {
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(body.to_string()))
        .unwrap()
}

/// What the check says in one line, for a sign-in too.
async fn checked(line: &str, reach: &Reach, cx: &TestAppContext) -> String {
    let server = parse(line).unwrap().remove(0);
    match check(&server, reach, &cx.to_async()).await {
        Outcome::Works { tools } => format!("{tools} tools"),
        Outcome::SignInNeeded(_) => "sign in".to_string(),
        Outcome::Failed(problem) => problem,
    }
}

fn mcp(message: &Value) -> Value {
    let result = match (
        message["method"].as_str(),
        message["params"]["cursor"].as_str(),
    ) {
        (Some("initialize"), _) => {
            json!({ "protocolVersion": "2025-03-26", "capabilities": { "tools": {} } })
        }
        (Some("tools/list"), None) => {
            json!({ "tools": [{ "name": "a" }, { "name": "b" }], "nextCursor": "more" })
        }
        (Some("tools/list"), Some(_)) => json!({ "tools": [{ "name": "c" }] }),
        _ => Value::Null,
    };
    json!({ "jsonrpc": "2.0", "id": message["id"], "result": result })
}

#[gpui::test]
async fn a_remote_server_is_asked_for_all_its_tools(cx: &mut TestAppContext) {
    let (reach, _locks) = reach(|_, message| answer(200, mcp(message)));
    assert_eq!(checked("https://x.dev/mcp", &reach, cx).await, "3 tools");
}

#[gpui::test]
async fn a_server_that_wants_a_sign_in_is_told_from_one_that_refuses_a_key(
    cx: &mut TestAppContext,
) {
    let wants = |metadata: bool| {
        reach(move |path, _| {
            if metadata && path.contains("oauth-protected-resource") {
                return answer(
                    200,
                    json!({ "resource": "https://x.dev/mcp",
                        "authorization_servers": ["https://auth.x.dev"] }),
                );
            }
            if metadata && path.contains("oauth-authorization-server") {
                return answer(
                    200,
                    json!({
                        "issuer": "https://auth.x.dev",
                        "authorization_endpoint": "https://auth.x.dev/authorize",
                        "token_endpoint": "https://auth.x.dev/token",
                        "registration_endpoint": "https://auth.x.dev/register",
                        "code_challenge_methods_supported": ["S256"],
                    }),
                );
            }
            answer(401, json!({}))
        })
    };
    let (with_metadata, _locks) = wants(true);
    assert_eq!(
        checked("https://x.dev/mcp", &with_metadata, cx).await,
        "sign in"
    );
    assert_eq!(
        checked(
            "claude mcp add -t http x https://x.dev/mcp -H 'Authorization: Bearer s3cret'",
            &with_metadata,
            cx
        )
        .await,
        "The server refused the key it was given (401)."
    );
    let mut ended = parse("https://x.dev/mcp").unwrap().remove(0);
    ended.signed_in = true;
    assert!(matches!(
        check(&ended, &with_metadata, &cx.to_async()).await,
        Outcome::SignInNeeded(_)
    ));
    let (without, _locks) = wants(false);
    let problem = checked("https://x.dev/mcp?key=s3cret", &without, cx).await;
    assert!(problem.contains("a kind Zode cannot do"), "{problem}");
}

#[gpui::test]
async fn what_answers_wrongly_is_told_without_the_key(cx: &mut TestAppContext) {
    let (error, _locks) = reach(|_, message| {
        answer(
            200,
            json!({ "jsonrpc": "2.0", "id": message["id"],
                "error": { "code": 1, "message": "s3cret-key is not known" } }),
        )
    });
    assert_eq!(
        checked(
            "claude mcp add -t http x https://x.dev/mcp -H 'X-Key: s3cret-key'",
            &error,
            cx
        )
        .await,
        "The server answered with an error: •••• is not known"
    );
    let (other, _locks) = reach(|_, message| {
        answer(
            200,
            json!({ "id": message["id"], "result": { "hello": 1 } }),
        )
    });
    assert_eq!(
        checked("https://x.dev/mcp", &other, cx).await,
        "What answered is not an MCP server."
    );
    let problem = checked("claude mcp add -t sse x https://x.dev/sse", &other, cx).await;
    assert!(problem.contains("SSE"), "{problem}");
}

#[gpui::test]
async fn a_server_that_never_answers_is_given_up_on(cx: &mut TestAppContext) {
    let http_client = FakeHttpClient::create(|_| futures::future::pending());
    let (mut reach, _locks) = reach(|_, _| answer(200, json!({})));
    reach.http_client = http_client;
    let started = cx.background_executor.now();
    assert_eq!(
        checked("https://x.dev/mcp", &reach, cx).await,
        "It did not answer within 15 seconds."
    );
    assert!(cx.background_executor.now() - started >= LIMIT);
}

#[cfg(unix)]
mod programs {
    use super::*;

    /// A program that does `script`, as a line that adds it.
    fn line(directory: &std::path::Path, script: &str) -> String {
        let path = directory.join("server.sh");
        std::fs::write(&path, script).unwrap();
        format!(
            "claude mcp add x -e KEY=s3cret-key -- sh '{}'",
            path.display()
        )
    }

    const ANSWERS: &str = r#"
        echo "starting up"
        read hello
        echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
        read ready
        read list
        echo '{"jsonrpc":"2.0","method":"notifications/message"}'
        echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"a"}]}}'
    "#;

    async fn is_running(pid: &str) -> bool {
        util::command::new_command("kill")
            .args(["-0", pid.trim()])
            .output()
            .await
            .unwrap()
            .status
            .success()
    }

    #[gpui::test]
    async fn a_program_is_ended_with_what_it_started(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (reach, _locks) = reach(|_, _| answer(200, json!({})));
        let directory = tempfile::tempdir().unwrap();
        let pid = directory.path().join("pid");
        let script = format!(
            "sleep 300 >/dev/null 2>&1 &\necho $! > '{}'\n{ANSWERS}",
            pid.display()
        );
        assert_eq!(
            checked(&line(directory.path(), &script), &reach, cx).await,
            "1 tools"
        );
        let pid = std::fs::read_to_string(pid).unwrap();
        for _ in 0..100 {
            if !is_running(&pid).await {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("what the program started is still running");
    }

    #[gpui::test]
    async fn a_program_that_fails_says_why_without_its_key(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (reach, _locks) = reach(|_, _| answer(200, json!({})));
        let directory = tempfile::tempdir().unwrap();
        let script = "echo first >&2\necho \"bad key $KEY\" >&2\nexit 3\n";
        assert_eq!(
            checked(&line(directory.path(), script), &reach, cx).await,
            "The program ended before it answered. It said: bad key ••••"
        );
        assert_eq!(
            checked("no-such-program-anywhere --key s3cret-key", &reach, cx).await,
            "no-such-program-anywhere was not found. Install it, or give its full path."
        );
    }
}
