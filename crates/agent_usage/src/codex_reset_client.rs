//! Using one of Codex's reset credits: through `codex app-server`, or at the
//! endpoint where the CLI does not know how. Ported from Orca's
//! `codex-rpc-rate-limit-probe.ts` and `codex-reset-credit-client.ts` (MIT).

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::AsyncWriteExt as _;
use gpui::BackgroundExecutor;
use http_client::HttpClient;
use serde_json::{Value, json};
use util::command::Stdio;

use crate::usage_app_server_lines::Lines;
use crate::{
    claude_reset_client::outcome_of,
    codex,
    codex_auth::Tokens,
    codex_backend,
    codex_resets::{app_server_outcome, endpoint_outcome},
    reset_outcome::ResetOutcome,
    usage_cli, usage_http,
};

const CONSUME_METHOD: &str = "account/rateLimitResetCredit/consume";
const CONSUME_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
const START_TIMEOUT: Duration = Duration::from_secs(10);
const CONSUME_TIMEOUT: Duration = Duration::from_secs(20);
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REPLY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Consumed {
    Ended(ResetOutcome),
    /// This CLI has no such method, so nothing was done.
    NoSuchMethod,
}

/// The `codex` of this machine, or of a test.
#[derive(Clone, Default)]
pub(crate) struct CodexProgram {
    #[cfg(test)]
    pub(crate) stand_in: Option<Arc<dyn Fn(&str) -> Consumed + Send + Sync>>,
}

impl CodexProgram {
    /// Has the app-server under `home` use a reset: this spends one of the
    /// account. `key` is the one its attempt is written down under.
    pub(crate) async fn consume(
        &self,
        executor: &BackgroundExecutor,
        home: Option<&Path>,
        key: &str,
        still_theirs: impl Future<Output = bool>,
    ) -> Consumed {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            // In the order of the real one: the start, then the look.
            let answer = stand_in(key);
            return if still_theirs.await {
                answer
            } else {
                Consumed::Ended(ResetOutcome::AccountChanged)
            };
        }
        if !crate::usage_parts::READS_THIS_MACHINE {
            return Consumed::Ended(ResetOutcome::Failed);
        }
        let asked = AtomicBool::new(false);
        let answer = self.ask(executor, home, key, &asked, still_theirs).await;
        answer.unwrap_or_else(|| never_answered(&asked))
    }

    async fn ask(
        &self,
        executor: &BackgroundExecutor,
        home: Option<&Path>,
        key: &str,
        asked: &AtomicBool,
        still_theirs: impl Future<Output = bool>,
    ) -> Option<Consumed> {
        let binary = executor
            .spawn(async { usage_cli::find_program("codex") })
            .await?;
        self.ask_program(&binary, executor, home, key, asked, still_theirs)
            .await
    }

    async fn ask_program(
        &self,
        binary: &Path,
        executor: &BackgroundExecutor,
        home: Option<&Path>,
        key: &str,
        asked: &AtomicBool,
        still_theirs: impl Future<Output = bool>,
    ) -> Option<Consumed> {
        let mut child = codex::app_server_command(binary, home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        // A CLI installed by npm is a script that starts the real one, which
        // would outlive it, and could use the reset after it was given up.
        #[cfg(windows)]
        let _tree = project::agent_print_mode::JobObject::holding(&child)
            .inspect_err(|error| log::debug!("codex app-server has no job object: {error:#}"))
            .ok();
        let answer = match child.stdin.take().zip(child.stdout.take()) {
            Some((stdin, stdout)) => {
                converse(stdin, stdout, key, executor, asked, still_theirs).await
            }
            None => None,
        };
        if let Err(error) = child.kill() {
            log::debug!("could not stop codex app-server: {error}");
        }
        if let Err(error) = child.status().await {
            log::warn!("could not reap codex app-server: {error}");
        }
        answer
    }
}

/// An app-server that gave no answer did nothing only where it was not asked.
fn never_answered(asked: &AtomicBool) -> Consumed {
    Consumed::Ended(if asked.load(Ordering::SeqCst) {
        ResetOutcome::Unconfirmed
    } else {
        ResetOutcome::Failed
    })
}

/// Shakes hands, asks and waits for the answer: `None` where it does not come.
/// `asked` is set before the first byte of the question leaves.
async fn converse(
    mut stdin: impl futures::AsyncWrite + Unpin,
    stdout: impl futures::AsyncRead + Unpin,
    key: &str,
    executor: &BackgroundExecutor,
    asked: &AtomicBool,
    still_theirs: impl Future<Output = bool>,
) -> Option<Consumed> {
    let mut lines = Lines::new(stdout);
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "zode", "version": env!("CARGO_PKG_VERSION") } },
    });
    let greeting = async {
        write(&mut stdin, &hello).await?;
        reply_to(1, &mut lines).await
    };
    let greeted = within(executor, START_TIMEOUT, greeting).await?;
    if greeted.get("error").is_some_and(|error| !error.is_null()) {
        return None;
    }
    write(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized" }),
    )
    .await?;
    // The server took its time to start, and another may have signed in
    // meanwhile. Nothing is spent yet.
    if !still_theirs.await {
        return Some(Consumed::Ended(ResetOutcome::AccountChanged));
    }

    let question = json!({
        "jsonrpc": "2.0", "id": 2, "method": CONSUME_METHOD,
        "params": { "idempotencyKey": key },
    });
    asked.store(true, Ordering::SeqCst);
    let answering = async {
        write(&mut stdin, &question).await?;
        reply_to(2, &mut lines).await
    };
    let answer = within(executor, CONSUME_TIMEOUT, answering).await?;
    Some(match answer.get("error").filter(|error| !error.is_null()) {
        Some(error) if says_no_such_method(error) => Consumed::NoSuchMethod,
        Some(_) => Consumed::Ended(ResetOutcome::Unconfirmed),
        None => Consumed::Ended(app_server_outcome(answer.get("result"))),
    })
}

fn says_no_such_method(error: &Value) -> bool {
    match error.get("code").and_then(Value::as_i64) {
        Some(-32601) => true,
        // How a CLI refuses a method its list of them does not have. The same
        // words come from any reply it could not decode, so the method is to
        // be the one named.
        Some(-32600) => error
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| {
                message.contains("unknown variant") && message.contains(CONSUME_METHOD)
            }),
        _ => false,
    }
}

async fn within<T>(
    executor: &BackgroundExecutor,
    limit: Duration,
    work: impl Future<Output = Option<T>>,
) -> Option<T> {
    smol::future::or(work, async {
        executor.timer(limit).await;
        None
    })
    .await
}

async fn write(stdin: &mut (impl futures::AsyncWrite + Unpin), message: &Value) -> Option<()> {
    stdin
        .write_all(format!("{message}\n").as_bytes())
        .await
        .ok()?;
    stdin.flush().await.ok()
}

async fn reply_to(id: u64, lines: &mut Lines<impl futures::AsyncRead + Unpin>) -> Option<Value> {
    while let Some(line) = lines.next().await.ok()? {
        let Ok(reply) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // A request of the server's own has an id too, and a method.
        if reply.get("id").and_then(Value::as_u64) == Some(id) && reply.get("method").is_none() {
            return Some(reply);
        }
    }
    None
}

/// Uses a reset at the endpoint, with the same `key` the app-server was given.
pub(crate) async fn consume_at_endpoint(
    http_client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    tokens: &Tokens,
    key: &str,
) -> ResetOutcome {
    if tokens
        .expires_at
        .is_some_and(|expires_at| expires_at <= chrono::Utc::now())
    {
        return ResetOutcome::SignInRefused;
    }
    let Some(headers) = codex_backend::headers(tokens) else {
        return ResetOutcome::SignInRefused;
    };
    let reply = usage_http::post_json(
        http_client,
        executor,
        CONSUME_URL,
        headers,
        &json!({ "redeem_request_id": key }),
        MAX_REPLY_BYTES,
        ENDPOINT_TIMEOUT,
    )
    .await;
    outcome_of(reply, |body| endpoint_outcome(&body))
}

#[cfg(test)]
#[path = "codex_reset_client_tests.rs"]
mod tests;
