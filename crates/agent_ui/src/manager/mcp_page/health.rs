//! Whether a server of the list works: it is started or reached, asked for its
//! tools and let go again.

use std::{collections::BTreeMap, process::Stdio, sync::Arc, time::Duration};

use agent_toolkit::mcp_servers::{McpServer, McpTransport};
use context_server::{
    oauth::{OAuthDiscovery, WwwAuthenticate},
    remote_server::{RemoteError, RemoteServer},
    shared_sign_in::{self, SharedSignIns},
};
use futures::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, StreamExt as _, io::BufReader,
};
use gpui::{AsyncApp, BackgroundExecutor, http_client::HttpClient};
use i18n::{error_text, t, tr};
use serde_json::{Value, json};
use url::Url;
use util::{ResultExt as _, process::Child};

pub(super) const LIMIT: Duration = Duration::from_secs(15);
/// How long a program may take to end by itself once nobody talks to it.
const LEAVES_WITHIN: Duration = Duration::from_secs(1);
/// The newest of the versions agents speak that every server still answers.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// How much of what a program complains about is kept, for its last line.
const COMPLAINTS: usize = 4096;
/// A server that never comes to the end of its list has something wrong.
const PAGES: u32 = 100;

pub(super) enum Outcome {
    Works {
        tools: usize,
    },
    /// The user has to sign in, and this is how.
    SignInNeeded(Box<OAuthDiscovery>),
    Failed(String),
}

enum Failure {
    Remote(RemoteError),
    /// The program closed its output.
    Ended,
    /// The server answered with an error.
    Said(String),
    NotMcp,
}

/// What it takes to reach a server.
#[derive(Clone)]
pub(super) struct Reach {
    pub(super) http_client: Arc<dyn HttpClient>,
    pub(super) sign_ins: SharedSignIns,
}

pub(super) async fn check(server: &McpServer, reach: &Reach, cx: &AsyncApp) -> Outcome {
    match &server.transport {
        McpTransport::Stdio { command, args, env } => {
            check_program(server, command, args, env, cx.background_executor()).await
        }
        McpTransport::Http { url, headers } => {
            let work = check_remote(server, url, headers, reach, cx);
            within(cx.background_executor(), LIMIT, work)
                .await
                .unwrap_or_else(too_slow)
        }
        McpTransport::Sse { .. } => Outcome::Failed(
            t("Zode cannot check a server of the older SSE kind. Agents that take one still get it.")
                .to_string(),
        ),
    }
}

fn too_slow() -> Outcome {
    Outcome::Failed(tr!(
        "It did not answer within {seconds} seconds.",
        seconds = LIMIT.as_secs()
    ))
}

async fn within<T>(
    executor: &BackgroundExecutor,
    limit: Duration,
    work: impl Future<Output = T>,
) -> Option<T> {
    match futures::future::select(Box::pin(work), Box::pin(executor.timer(limit))).await {
        futures::future::Either::Left((done, _)) => Some(done),
        futures::future::Either::Right(_) => None,
    }
}

/// One side of a conversation with a server.
trait Conversation {
    /// Sends `message` and gives the answer with `id`, if one is asked for.
    async fn say(&mut self, message: Value, id: Option<u32>) -> Result<Value, Failure>;

    async fn ask(&mut self, id: u32, method: &str, params: Value) -> Result<Value, Failure> {
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = self.say(message, Some(id)).await?;
        if let Some(error) = answer.get("error") {
            let message = error["message"].as_str().unwrap_or_default();
            return Err(Failure::Said(message.to_string()));
        }
        answer.get("result").cloned().ok_or(Failure::NotMcp)
    }
}

async fn count_tools(server: &mut impl Conversation) -> Result<usize, Failure> {
    let hello = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": { "name": "Zode", "version": env!("CARGO_PKG_VERSION") },
    });
    let about = server.ask(1, "initialize", hello).await?;
    if !about["protocolVersion"].is_string() {
        return Err(Failure::NotMcp);
    }
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    server.say(ready, None).await?;
    if about["capabilities"].get("tools").is_none() {
        return Ok(0);
    }
    let mut tools = 0;
    let mut params = json!({});
    for page in 0..PAGES {
        let list = server.ask(2 + page, "tools/list", params).await?;
        tools += list["tools"].as_array().ok_or(Failure::NotMcp)?.len();
        match list["nextCursor"].as_str() {
            Some(cursor) => params = json!({ "cursor": cursor }),
            None => break,
        }
    }
    Ok(tools)
}

impl Conversation for &RemoteServer {
    async fn say(&mut self, message: Value, id: Option<u32>) -> Result<Value, Failure> {
        let mut answer = Value::Null;
        self.send(&message.to_string(), &mut |line| {
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && is_answer(&message, id)
            {
                answer = message;
            }
        })
        .await
        .map_err(Failure::Remote)?;
        Ok(answer)
    }
}

fn is_answer(message: &Value, id: Option<u32>) -> bool {
    message.get("method").is_none() && id.is_some_and(|id| message["id"] == id)
}

async fn check_remote(
    server: &McpServer,
    url: &str,
    headers: &BTreeMap<String, String>,
    reach: &Reach,
    cx: &AsyncApp,
) -> Outcome {
    let Ok(address) = Url::parse(url) else {
        return Outcome::Failed(t("Its address is not a URL.").to_string());
    };
    let is_signed_in = server.behind_sign_in().is_some();
    let access = is_signed_in.then(|| reach.sign_ins.access(&address, cx));
    let connect =
        |access| RemoteServer::new(reach.http_client.clone(), address.clone(), headers, access);
    let remote = match connect(access) {
        Ok(remote) => remote,
        Err(error) => return Outcome::Failed(format!("{}.", error_text(&error))),
    };
    let counted = count_tools(&mut &remote).await;
    remote.finish(cx.background_executor()).await;
    let challenge = match counted {
        Ok(tools) => return Outcome::Works { tools },
        Err(Failure::Remote(RemoteError::SignInNeeded(challenge))) => challenge,
        Err(Failure::Remote(error)) => return Outcome::Failed(format!("{error}.")),
        // What it says could repeat the token, which cannot be looked for here.
        Err(Failure::Said(_)) if is_signed_in => {
            return Outcome::Failed(t("The server answered with an error.").to_string());
        }
        Err(failure) => return Outcome::Failed(explain(&failure, server)),
    };
    if server.sign_in_address().is_none() {
        return Outcome::Failed(t("The server refused the key it was given (401).").to_string());
    }
    // A sign-in that has ended is noticed without asking the server, which
    // then still has to say what it wants.
    let challenge = match challenge {
        Some(challenge) => Some(challenge),
        None => match connect(None) {
            Ok(remote) => match count_tools(&mut &remote).await {
                Err(Failure::Remote(RemoteError::SignInNeeded(challenge))) => challenge,
                _ => None,
            },
            Err(_) => None,
        },
    };
    let challenge = challenge.unwrap_or(WwwAuthenticate {
        resource_metadata: None,
        scope: None,
        error: None,
        error_description: None,
    });
    match shared_sign_in::discover(&reach.http_client, &address, &challenge).await {
        Ok(discovery) => Outcome::SignInNeeded(Box::new(discovery)),
        Err(error) => {
            log::warn!(
                "no way to sign in to the MCP server {}: {error:#}",
                server.name
            );
            Outcome::Failed(
                t("The server asks for a sign-in of a kind Zode cannot do. Its docs may tell how to \
                 give it a key as a header.")
                    .to_string(),
            )
        }
    }
}

/// A program that is ended with everything it started, also when nobody waits
/// for the check any more.
struct Program {
    child: Child,
    has_ended: bool,
}

impl Program {
    async fn end(mut self, executor: &BackgroundExecutor) {
        // Most leave now that their input has ended, and clean up after
        // themselves.
        within(executor, LEAVES_WITHIN, self.child.status()).await;
        crate::automations::end_tree(&mut self.child)
            .await
            .log_err();
        self.has_ended = true;
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if !self.has_ended {
            self.child.kill().log_err();
        }
    }
}

struct Talk<Input, Output> {
    input: Input,
    lines: futures::io::Lines<Output>,
}

impl<Input, Output> Conversation for Talk<Input, Output>
where
    Input: futures::AsyncWrite + Unpin,
    Output: futures::AsyncBufRead + Unpin,
{
    async fn say(&mut self, message: Value, id: Option<u32>) -> Result<Value, Failure> {
        let line = format!("{message}\n");
        let sent = async {
            self.input.write_all(line.as_bytes()).await?;
            self.input.flush().await
        };
        sent.await.map_err(|_: std::io::Error| Failure::Ended)?;
        if id.is_none() {
            return Ok(Value::Null);
        }
        while let Some(line) = self.lines.next().await {
            let line = line.map_err(|_| Failure::Ended)?;
            // Some programs also print other things there, which agents skip.
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && is_answer(&message, id)
            {
                return Ok(message);
            }
        }
        Err(Failure::Ended)
    }
}

async fn check_program(
    server: &McpServer,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    executor: &BackgroundExecutor,
) -> Outcome {
    // Found the way it is for an agent.
    let Ok(program) = which::which(command) else {
        return Outcome::Failed(tr!(
            "{command} was not found. Install it, or give its full path.",
            command
        ));
    };
    let mut started = util::command::new_std_command(program);
    started.args(args).envs(env);
    // Zode's own folder is wherever it was started from. One that is not there
    // would be taken for a missing program.
    if util::paths::home_dir().is_dir() {
        started.current_dir(util::paths::home_dir());
    }
    let child = Child::spawn(started, Stdio::piped(), Stdio::piped(), Stdio::piped());
    let mut child = match child {
        Ok(child) => child,
        // The ones around it repeat the command with its variables.
        Err(error) => {
            return Outcome::Failed(tr!(
                "{command} could not be started: {root_cause}.",
                command,
                root_cause = error.root_cause()
            ));
        }
    };
    let streams = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let program = Program {
        child,
        has_ended: false,
    };
    let (Some(input), Some(output), Some(mut complaints)) = streams else {
        return Outcome::Failed(tr!("{command} could not be started.", command));
    };
    let listening = executor.spawn(async move {
        let mut kept = Vec::new();
        let mut chunk = [0; 1024];
        while let Ok(read) = complaints.read(&mut chunk).await
            && read > 0
        {
            kept.extend_from_slice(&chunk[..read]);
            let excess = kept.len().saturating_sub(COMPLAINTS);
            kept.drain(..excess);
        }
        String::from_utf8_lossy(&kept).into_owned()
    });
    let mut talk = Talk {
        input,
        lines: BufReader::new(output).lines(),
    };
    let counted = within(executor, LIMIT, count_tools(&mut talk)).await;
    drop(talk);
    program.end(executor).await;
    match counted {
        None => too_slow(),
        Some(Ok(tools)) => Outcome::Works { tools },
        Some(Err(Failure::Ended)) => {
            // Something it left running may hold the stream open.
            let said = within(executor, LEAVES_WITHIN, listening)
                .await
                .unwrap_or_default();
            let last = said.lines().map(str::trim).rfind(|line| !line.is_empty());
            Outcome::Failed(match last {
                Some(last) => tr!(
                    "The program ended before it answered. It said: {last}",
                    last = shortened(&server.without_keys(last))
                ),
                None => t("The program ended before it answered.").to_string(),
            })
        }
        Some(Err(failure)) => Outcome::Failed(explain(&failure, server)),
    }
}

fn explain(failure: &Failure, server: &McpServer) -> String {
    match failure {
        Failure::Remote(error) => format!("{error}."),
        Failure::Ended => t("The program ended before it answered.").to_string(),
        Failure::Said(message) => tr!(
            "The server answered with an error: {message}",
            message = shortened(&server.without_keys(message))
        ),
        Failure::NotMcp => t("What answered is not an MCP server.").to_string(),
    }
}

fn shortened(text: &str) -> String {
    util::truncate_and_trailoff(text.trim(), 300)
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;
