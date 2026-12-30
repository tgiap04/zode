//! Codex's plan quota, read over the app-server's JSON-RPC.
//!
//! `codex app-server` speaks newline-delimited JSON-RPC 2.0 on stdio, and
//! `account/rateLimits/read` answers with the windows this module turns into
//! [`UsageWindow`]s. The app-server is asked first: it holds its own session
//! and renews it, so nothing has to carry the user's token. Where it cannot
//! answer, or leaves something out, [`read`] asks the usage endpoint the way
//! Orca does (see [`crate::codex_backend`]).
//!
//! # Verified against a live `codex app-server`
//!
//! The shape below was recorded from `codex-cli 0.149.0` and cross-checked against
//! the protocol schema the CLI itself emits (`codex app-server
//! generate-json-schema`), where `GetAccountRateLimitsResponse` requires
//! `rateLimits` and `RateLimitWindow` requires `usedPercent`.
//!
//! The probe also caught something no documentation mentioned: **the server
//! answers `-32600 "Not initialized"` to anything sent before an `initialize`
//! request.** Without that handshake this method never returns data at all.
//!
//! The schema is still moving, so [`Unavailable::Unreadable`] remains, and it logs
//! the JSON *key names* it could not make sense of — never their values, since
//! this payload comes from a process holding an authenticated session.

use i18n::{Message, mark, tr_message};
use std::path::Path;
use std::time::Duration;

use futures::AsyncWriteExt as _;
use gpui::{BackgroundExecutor, SharedString};
use serde::Deserialize;
use util::command::{Command, Stdio};

use crate::usage_app_server_lines::Lines;
use crate::{
    Failure, FailureKind, Reading, UsageWindow,
    codex_auth::{Login, Presence, Source},
    codex_backend::Backend,
    codex_guard::Contact,
    codex_host::HostHome,
    codex_resets,
    codex_windows::{self, Answer, Raw},
    usage_cli,
};

/// How long to wait for the app-server to answer before giving up.
///
/// It has to cover process start plus a round trip. Generous, because the cost of
/// waiting is a status bar that fills in a moment later, while the cost of being
/// too eager is a working setup that reports itself broken.
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

const RATE_LIMITS_METHOD: &str = "account/rateLimits/read";

/// The app-server refuses every method until this one has been answered.
///
/// Found by probing, not by reading: nothing in the documentation says so, and the
/// failure is a flat `-32600 "Not initialized"` that looks like a refused request
/// rather than a missing step.
const INITIALIZE_METHOD: &str = "initialize";

/// The id the rate-limit request carries, so its reply can be told from the
/// initialize reply and from the notifications that arrive between them.
const RATE_LIMITS_ID: u32 = 2;

/// What `env` and a POSIX shell exit with when the program is not on `PATH`,
/// which is how a command reaching a remote host reports a missing `codex`.
const COMMAND_NOT_FOUND_EXIT: i32 = 127;

/// What `ssh` exits with when it could not reach the host at all.
const HOST_UNREACHABLE_EXIT: i32 = 255;

/// How a failure of the app-server's own request begins.
const REFUSED_BY_CODEX: &str = "codex refused the request: ";
const NO_ANSWER_IN_TIME: &str = mark("codex app-server did not answer in time");

/// Who started the app-server, which decides what its exit code means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Launched {
    /// This machine's `codex`, found on `PATH` before it was started.
    Directly,
    /// A command reaching a remote host, whose wrapper exits with codes of its
    /// own.
    ThroughHost,
}

/// Why there is nothing to show for Codex.
///
/// The three variants exist to be told apart. "Nothing shown" for a missing CLI,
/// a signed-out session, and a response this build could not read are three
/// different problems with three different fixes, and collapsing them into one
/// blank space is what makes an unverified schema unfixable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// No `codex` on `PATH`.
    NotInstalled,
    /// The remote host a project lives on could not be asked.
    HostUnavailable,
    /// The server answered, but this build could not find the windows in it.
    /// The payload is logged when this is produced.
    Unreadable(Message),
    /// The process could not be started, or did not answer in time.
    Failed(Message),
    /// The home holds no sign-in.
    NotSignedIn,
    /// A failure whose kind is known without reading the app-server's words.
    Answered(Failure),
}

#[derive(Deserialize)]
struct RpcEnvelope {
    #[serde(default)]
    result: Option<RateLimitsResult>,
    #[serde(default)]
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct RateLimitsResult {
    #[serde(rename = "rateLimits", default)]
    rate_limits: Option<RateLimits>,
    #[serde(rename = "rateLimitResetCredits", default)]
    reset_credits: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RateLimits {
    #[serde(default)]
    primary: Option<RateLimitWindow>,
    /// Absent on plans with a single window — observed `null` on a free plan.
    #[serde(default)]
    secondary: Option<RateLimitWindow>,
    /// A name for what is being metered, when the server offers one. `null` on the
    /// plan this was recorded from, so it is read but never relied on.
    #[serde(rename = "limitName", default)]
    limit_name: Option<String>,
    /// These three are read as plain JSON, so that a change in the shape of
    /// one costs that one and not the windows.
    #[serde(rename = "planType", default)]
    plan_type: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "stated")]
    credits: Option<serde_json::Value>,
    #[serde(rename = "individualLimit", default)]
    individual_limit: Option<serde_json::Value>,
}

/// A key that is there, `null` included, which `Option` alone would read as
/// left out.
fn stated<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RateLimitWindow {
    /// The schema types this as a required `int32`. Read as a float anyway: a JSON
    /// integer parses into one, so this accepts today's shape and tomorrow's if it
    /// gains a decimal, which costs nothing and cannot be wrong.
    #[serde(rename = "usedPercent", default)]
    used_percent: Option<f64>,
    /// Unix seconds. The Claude endpoint uses RFC 3339 for the same idea; this one
    /// does not, which is why the conversion lives here rather than being shared.
    #[serde(rename = "resetsAt", default)]
    resets_at: Option<f64>,
    /// How long this window is, in minutes.
    ///
    /// The only thing Codex says about *which* window this is — it names no kind
    /// at all. The recorded payload reads 43 200, which is thirty days, so the
    /// name has to be derived from this rather than assumed to be one of the two
    /// lengths Claude uses.
    #[serde(rename = "windowDurationMins", default)]
    window_duration_mins: Option<f64>,
}

impl RateLimitWindow {
    fn into_raw(self) -> Option<Raw> {
        Some(Raw {
            used_percent: self.used_percent?,
            minutes: self.window_duration_mins.and_then(codex_windows::count),
            resets_at: self.resets_at.and_then(codex_windows::unix_seconds),
        })
    }
}

impl RateLimits {
    fn into_answer(self) -> Answer {
        // Only ever shown when there is no countdown to show instead.
        let label = self
            .limit_name
            .filter(|name| !name.trim().is_empty())
            .map(SharedString::from);
        let (session, weekly) = codex_windows::windows(
            self.primary.and_then(RateLimitWindow::into_raw),
            self.secondary.and_then(RateLimitWindow::into_raw),
            label.as_ref(),
        );
        let monthly = self
            .individual_limit
            .filter(|_| session.is_none() && weekly.is_none())
            .and_then(|limit| {
                codex_windows::monthly(
                    limit.get("remainingPercent")?.as_f64(),
                    limit
                        .get("resetsAt")
                        .and_then(serde_json::Value::as_f64)
                        .and_then(codex_windows::unix_seconds),
                    label.as_ref(),
                )
            });
        let credits = self.credits.map(|credits| {
            let flag = |name: &str| credits.get(name).and_then(serde_json::Value::as_bool);
            codex_windows::credits(
                flag("hasCredits") == Some(true),
                flag("unlimited") == Some(true),
                credits.get("balance"),
            )
        });
        Answer {
            session,
            weekly,
            monthly,
            plan: codex_windows::plan(self.plan_type.as_ref()),
            credits,
            resets: None,
        }
    }
}

/// Whether this line is the JSON-RPC reply to `id`.
///
/// Parsed rather than string-matched: `"id":2` can appear inside a payload that is
/// not the reply, and a notification carries no id at all.
fn is_reply_to(line: &str, id: u32) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|value| value.get("id").and_then(|id| id.as_u64()))
        .is_some_and(|found| found == u64::from(id))
}

/// The key paths in a JSON document, without any of its values.
///
/// This is what the diagnostic log needs and the most it should have. The whole
/// point of logging anything here is to say *which names came back* when the
/// expected ones did not — values add nothing to that, and a payload from a
/// process holding an authenticated session is not something to copy into a log
/// file on the off-chance it is interesting.
fn key_paths(line: &str) -> Vec<String> {
    fn walk(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    walk(child, &path, out);
                    if !out.iter().any(|seen| seen == &path) {
                        out.push(path);
                    }
                }
            }
            // An array's shape is its first element's shape; the rest repeat it.
            serde_json::Value::Array(items) => {
                if let Some(first) = items.first() {
                    walk(first, &format!("{prefix}[]"), out);
                }
            }
            _ => {}
        }
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return vec!["<not json>".to_string()];
    };
    let mut out = Vec::new();
    walk(&value, "", &mut out);
    out.sort();
    out
}

/// Turns one JSON-RPC response line into windows.
///
/// Separated from the process so the shape can be asserted without a `codex`
/// binary — which matters more here than anywhere else in this crate, because
/// these field names are the part nobody has verified against a live server.
pub fn parse_windows(line: &str) -> Result<Vec<UsageWindow>, Unavailable> {
    parse_answer(line).map(|answer| answer.into_reading().windows)
}

/// [`parse_windows`] with the plan and the credits the reply states.
fn parse_answer(line: &str) -> Result<Answer, Unavailable> {
    let envelope: RpcEnvelope = serde_json::from_str(line).map_err(|_| {
        log::warn!(
            "codex app-server sent a line that is not JSON ({} bytes)",
            line.len()
        );
        Unavailable::Unreadable(mark("the response was not JSON-RPC").into())
    })?;

    if let Some(error) = envelope.error {
        let message = error
            .message
            .map_or_else(|| Message::from(mark("no message")), Message::from);
        return Err(Unavailable::Failed(tr_message!(
            "codex refused the request: {message}",
            message
        )));
    }

    let (limits, resets) = envelope.result.map_or((None, None), |result| {
        (
            result.rate_limits,
            codex_resets::from_app_server(result.reset_credits.as_ref()),
        )
    });
    let replied = limits.is_some();
    let answer = Answer {
        resets,
        ..limits.map(RateLimits::into_answer).unwrap_or_default()
    };

    if answer.session.is_none() && answer.weekly.is_none() && answer.monthly.is_none() {
        // The one place a payload is logged, and the reason this variant exists:
        // these field names were taken from documentation rather than from an
        // observed response, so a mismatch has to be visible in one line rather
        // than looking like a signed-out session.
        log::warn!(
            "codex app-server answered {RATE_LIMITS_METHOD} but no rate-limit \
             windows could be read from it. Expected `result.rateLimits.primary` \
             and `.secondary`, each with `usedPercent` and `resetsAt`. Got these \
             keys instead: {}",
            key_paths(line).join(", ")
        );
        // With no `rateLimits` at all the shape is not one this build knows.
        // With it, the reply stands, and its plan and credits with it.
        if !replied {
            return Err(Unavailable::Unreadable(
                mark("codex answered, but this build could not read its rate limits").into(),
            ));
        }
    }

    Ok(answer)
}

impl Unavailable {
    /// What this failure proves of reaching the provider, as Orca's
    /// `classifyCodexProbeContact`: `None` where the request for the usage is
    /// not known to have got there.
    fn contact(&self) -> Option<Contact> {
        match self {
            Self::Unreadable(_) => Some(Contact::Busy),
            Self::Failed(reason) if &**reason == NO_ANSWER_IN_TIME => Some(Contact::Unclear),
            Self::Failed(reason) if reason.starts_with(REFUSED_BY_CODEX) => {
                if self.was_answered_401() {
                    return Some(Contact::Refused);
                }
                match self.clone().failure().kind {
                    FailureKind::Network => None,
                    FailureKind::RateLimited | FailureKind::Server => Some(Contact::Busy),
                    _ => Some(Contact::Unclear),
                }
            }
            _ => None,
        }
    }
}

/// Asks a fresh `codex app-server` for the current windows.
///
/// A short-lived process per read rather than one kept alive: a long-lived
/// app-server would be a second session running beside the one the agent panel
/// already starts, and OpenAI's own issue tracker warns that two processes can
/// race on refreshing `auth.json`. A process per minute is the cheaper mistake to
/// have made.
///
/// `home` is the config home of an account kept by Zode, or `None` for the one
/// Codex uses by itself.
pub async fn fetch(
    executor: BackgroundExecutor,
    home: Option<&Path>,
) -> Result<Vec<UsageWindow>, Unavailable> {
    app_server(executor, home)
        .await
        .map(|answer| answer.into_reading().windows)
}

// Counted so that a test can tell a read that must not start one did not.
#[cfg(test)]
thread_local! {
    static APP_SERVERS_STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn app_servers_started() -> usize {
    APP_SERVERS_STARTED.with(std::cell::Cell::get)
}

#[cfg(test)]
type StandIn = Box<dyn Fn() -> Answer>;

#[cfg(test)]
thread_local! {
    static STAND_IN: std::cell::RefCell<Option<StandIn>> = const { std::cell::RefCell::new(None) };
}

/// Has every app-server of this thread answer with what `answer` gives, until
/// it is called with `None`.
#[cfg(test)]
pub(crate) fn stand_in_for_app_server(answer: Option<StandIn>) {
    STAND_IN.with_borrow_mut(|stand_in| *stand_in = answer);
}

/// The app-server's own answer, which [`read`] may add to.
pub(crate) async fn app_server(
    executor: BackgroundExecutor,
    home: Option<&Path>,
) -> Result<Answer, Unavailable> {
    #[cfg(test)]
    APP_SERVERS_STARTED.with(|started| started.set(started.get() + 1));
    #[cfg(test)]
    if let Some(answer) = STAND_IN.with_borrow(|stand_in| stand_in.as_ref().map(|answer| answer()))
    {
        return Ok(answer);
    }
    // A CLI on the path is this machine's, and it would ask the real server.
    if !crate::usage_parts::READS_THIS_MACHINE {
        return Err(Unavailable::NotInstalled);
    }
    let binary = executor
        .spawn(async { usage_cli::find_program("codex") })
        .await
        .ok_or(Unavailable::NotInstalled)?;

    let command = app_server_command(&binary, home);
    within_deadline(&executor, read_answer(command, Launched::Directly)).await
}

/// `codex app-server` under `home`, `None` for the one Codex uses by itself.
pub(crate) fn app_server_command(binary: &Path, home: Option<&Path>) -> Command {
    let mut command = usage_cli::neutral_command(binary);
    command.arg("app-server");
    if let Some(home) = home {
        command.env("CODEX_HOME", home);
        for variable in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            command.env_remove(variable);
        }
    }
    command
}

/// [`app_server`] from the `codex` on `host`, which holds the session the
/// agents there spend.
pub(crate) async fn app_server_on_host(
    executor: BackgroundExecutor,
    at: HostHome,
) -> Result<Answer, Unavailable> {
    let command = at.command("codex", &["app-server"]).map_err(|error| {
        log::warn!(
            "codex usage: the app-server on the project's host could not be started: {error:#}"
        );
        Unavailable::HostUnavailable
    })?;
    within_deadline(&executor, read_answer(command, Launched::ThroughHost)).await
}

async fn within_deadline(
    executor: &BackgroundExecutor,
    read: impl std::future::Future<Output = Result<Answer, Unavailable>>,
) -> Result<Answer, Unavailable> {
    let timeout = async {
        executor.timer(RPC_TIMEOUT).await;
        Err(Unavailable::Failed(NO_ANSWER_IN_TIME.into()))
    };

    smol::future::or(read, timeout).await
}

/// The read itself, with no deadline of its own.
///
/// Split from [`app_server`] because a timeout is a policy and this is the work. It also
/// makes the work reachable from a test: under gpui's test executor the timer runs
/// on a virtual clock and fires immediately, so anything racing one can never
/// observe the other side win.
async fn read_answer(mut command: Command, launched: Launched) -> Result<Answer, Unavailable> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // `app_server` drops this future when its deadline wins, and every `?` below
        // returns early; either way the server must not outlive the read.
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            Unavailable::Failed(tr_message!(
                "codex app-server would not start: {error}",
                error
            ))
        })?;
    // A CLI installed by npm is a script that starts the real one, which
    // would outlive it: one left behind at each poll that is given up or
    // has its answer. A host's wrapper is left to end by itself, as below.
    #[cfg(windows)]
    let _tree = matches!(launched, Launched::Directly)
        .then(|| project::agent_print_mode::JobObject::holding(&child))
        .and_then(|tree| {
            tree.inspect_err(|error| log::debug!("codex app-server has no job object: {error:#}"))
                .ok()
        });

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| Unavailable::Failed(mark("codex app-server has no stdin").into()));
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Unavailable::Failed(mark("codex app-server has no stdout").into()));
    let (reply, stop) = match (stdin, stdout) {
        (Ok(stdin), Ok(stdout)) => {
            let reply = exchange(stdin, stdout).await;
            // Only a server that answered is known to linger. One that closed
            // its output is on its way out, and a wrapper (`ssh`, `wsl.exe`)
            // closes it before exiting with the host's verdict: stopping it
            // here would replace that verdict with a signal. The deadline in
            // `within_deadline` and `kill_on_drop` bound a wrapper that hangs.
            let answered = matches!(reply, Ok(Some(_)));
            (reply, answered)
        }
        (Err(error), _) | (_, Err(error)) => (Err(error), true),
    };

    if stop && let Err(error) = child.kill() {
        log::debug!("could not stop codex app-server: {error}");
    }
    // Waited on whichever way the read went, or one zombie would be left
    // behind per poll.
    let status = match child.status().await {
        Ok(status) => Some(status),
        Err(error) => {
            log::warn!("could not reap codex app-server: {error}");
            None
        }
    };

    let exit_code = status.and_then(|status| status.code());
    match reply {
        Ok(Some(reply)) => parse_answer(&reply),
        // The write or the read above can fail before the wrapper exits, so
        // its exit code is consulted on either path.
        _ if launched == Launched::ThroughHost && exit_code == Some(COMMAND_NOT_FOUND_EXIT) => {
            Err(Unavailable::NotInstalled)
        }
        _ if launched == Launched::ThroughHost && exit_code == Some(HOST_UNREACHABLE_EXIT) => {
            Err(Unavailable::HostUnavailable)
        }
        Ok(None) => Err(Unavailable::Failed(
            mark("codex app-server closed without answering").into(),
        )),
        Err(error) => Err(error),
    }
}

/// Sends the handshake and the request, then waits for the request's reply.
/// `None` when the server closed its output without one.
async fn exchange(
    mut stdin: impl futures::AsyncWrite + Unpin,
    stdout: impl futures::AsyncRead + Unpin,
) -> Result<Option<String>, Unavailable> {
    // The handshake first: everything else is met with `-32600 "Not initialized"`
    // until it has been answered. Nothing in the documentation says so -- it was
    // found by probing a live server.
    let initialize = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{INITIALIZE_METHOD}\",\
         \"params\":{{\"clientInfo\":{{\"name\":\"zode\",\"version\":\"{}\"}}}}}}\n",
        env!("CARGO_PKG_VERSION")
    );
    let request = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{RATE_LIMITS_ID},\"method\":\"{RATE_LIMITS_METHOD}\"}}\n"
    );
    for message in [initialize, request] {
        stdin.write_all(message.as_bytes()).await.map_err(|error| {
            Unavailable::Failed(tr_message!("could not talk to codex: {error}", error))
        })?;
    }
    if let Err(error) = stdin.flush().await {
        log::debug!("could not flush the request to codex: {error}");
    }

    // Both requests go out before either reply is read, so the one that matters has
    // to be found by its id. Between them the server also emits unsolicited
    // notifications -- `remoteControl/status/changed` was observed -- which carry
    // no id at all.
    let mut lines = Lines::new(stdout);
    while let Some(line) = lines.next().await.map_err(|error| {
        Unavailable::Failed(tr_message!("could not read codex's reply: {error}", error))
    })? {
        if is_reply_to(&line, RATE_LIMITS_ID) {
            return Ok(Some(line));
        }
    }
    Ok(None)
}

/// One read of the account whose sign-in is at `at`: `app_server` first, then
/// the usage endpoint for what it could not give. `managed` is a home Zode
/// keeps for an account.
pub(crate) async fn read(
    at: &Source,
    managed: bool,
    backend: &Backend,
    app_server: impl Future<Output = Result<Answer, Unavailable>>,
) -> Result<Reading, Unavailable> {
    match at.presence(&backend.executor).await {
        Presence::Present => {}
        Presence::InKeyring => return app_server.await.map(Answer::into_reading),
        Presence::Absent => return Err(Unavailable::NotSignedIn),
        Presence::Unreadable => {
            return Err(Unavailable::Answered(Failure::new(
                FailureKind::Unknown,
                mark("Codex sign-in status is unavailable"),
            )));
        }
    }

    let failure = match app_server.await {
        Ok(mut answer) => {
            let home = at.key();
            let marked = backend.guard.app_server_marks(&home);
            let lacking = answer.lacks_something();
            let login = if marked || lacking || answer.lacks_resets() {
                at.login(&backend.executor).await
            } else {
                None
            };
            // Codex has just used its token, so what it failed at is over.
            if marked && let Some(Login::ChatGpt(tokens)) = &login {
                backend
                    .guard
                    .app_server_answered(&home, tokens.fingerprint());
            }
            if lacking {
                match ask_endpoint(login.as_ref(), backend).await {
                    Ok(more) => answer.supplement(more),
                    // It has just said no, and would to the resets.
                    Err(_) => return Ok(answer.into_reading()),
                }
            }
            return Ok(with_resets(answer, login.as_ref(), backend).await);
        }
        // Nor can a host that could not run it be asked for its sign-in.
        Err(Unavailable::HostUnavailable) => return Err(Unavailable::HostUnavailable),
        // The endpoint stands in for a Codex that failed, never for one that
        // is not there, or the token would go out with every read on a
        // machine that only holds a sign-in file.
        Err(Unavailable::NotInstalled) => return Err(Unavailable::NotInstalled),
        Err(failure) => failure,
    };

    let login = at.login(&backend.executor).await;
    if let Some(contact) = failure.contact()
        && let Some(Login::ChatGpt(tokens)) = &login
    {
        backend
            .guard
            .app_server_failed(&at.key(), tokens.fingerprint(), contact);
    }
    if failure.asks_to_sign_in() {
        return after_refused_sign_in(login, managed, backend, failure).await;
    }
    let answer = match ask_endpoint(login.as_ref(), backend).await {
        Ok(answer) => return Ok(with_resets(answer, login.as_ref(), backend).await),
        Err(answer) => answer,
    };
    let says_more = match answer.kind {
        // How long to wait.
        FailureKind::RateLimited => true,
        // What would repair it. A reply that only could not be read is no
        // sign of a sign-in gone bad.
        FailureKind::StaleToken => !matches!(failure, Unavailable::Unreadable(_)),
        // An expired token says nothing here: Codex was there to renew it
        // and failed at something else, which is what to show.
        _ => false,
    };
    Err(if says_more {
        Unavailable::Answered(answer)
    } else {
        failure
    })
}

/// The endpoint's answer for `login`.
async fn ask_endpoint(login: Option<&Login>, backend: &Backend) -> Result<Answer, Failure> {
    match login {
        Some(Login::ChatGpt(tokens)) => backend.ask(tokens).await,
        _ => Err(Failure::new(
            FailureKind::Unknown,
            mark("there is no ChatGPT sign-in to ask with"),
        )),
    }
}

/// The reading of `answer`, with the reset credits it leaves out asked for. One
/// that cannot be had takes nothing from the rest.
async fn with_resets(mut answer: Answer, login: Option<&Login>, backend: &Backend) -> Reading {
    if answer.lacks_resets()
        && let Some(Login::ChatGpt(tokens)) = login
        && let Some(resets) = backend.ask_resets(tokens).await
    {
        answer.resets = Some(resets);
    }
    answer.into_reading()
}

/// The app-server says the sign-in has to be made again. Codex's own home is
/// taken at its word. A home Zode keeps may only be at odds with the
/// keychain, so the file's token is tried there.
async fn after_refused_sign_in(
    login: Option<Login>,
    managed: bool,
    backend: &Backend,
    mut failure: Unavailable,
) -> Result<Reading, Unavailable> {
    if failure.is_refused_as_a_key_login() {
        if matches!(login, Some(Login::Other)) {
            return Err(failure);
        }
        // Codex saved some ChatGPT sign-ins as key logins once, and signing
        // in again repairs those.
        failure = Unavailable::Answered(Failure::new(
            FailureKind::StaleToken,
            mark("codex asks for a ChatGPT sign-in"),
        ));
    }
    if !managed {
        return Err(failure);
    }
    match ask_endpoint(login.as_ref(), backend).await {
        Ok(answer) => Ok(with_resets(answer, login.as_ref(), backend).await),
        Err(answer) if answer.kind == FailureKind::RateLimited => {
            Err(Unavailable::Answered(answer))
        }
        Err(_) => Err(failure),
    }
}

#[cfg(test)]
#[path = "codex_read_tests.rs"]
mod read_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    #[cfg(unix)]
    use util::command::CommandHost as _;

    use super::*;
    use crate::WindowKind;

    #[gpui::test]
    async fn a_line_without_end_is_not_read_to_its_end(_: &mut gpui::TestAppContext) {
        let flood = "x".repeat(2 * 1024 * 1024);
        let reply = format!("{{\"id\":{RATE_LIMITS_ID},\"result\":{{}}}}");

        let printed = format!("a notice\n{reply}\n");
        let answer = exchange(futures::io::sink(), printed.as_bytes()).await;
        assert_eq!(answer.unwrap(), Some(reply.clone()));

        let printed = format!("{flood}\n{reply}\n");
        let answer = exchange(futures::io::sink(), printed.as_bytes()).await;
        assert!(answer.is_err(), "{answer:?}");
    }

    /// A stand-in `codex` that records its pid, optionally answers, then lingers
    /// the way a real app-server does after replying.
    #[cfg(unix)]
    struct FakeCodex {
        directory: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl FakeCodex {
        fn new(name: &str, reply: Option<&str>) -> Self {
            use std::os::unix::fs::PermissionsExt as _;

            let directory =
                std::env::temp_dir().join(format!("agent-usage-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&directory).expect("create the fake codex directory");
            let pid_file = directory.join("pid");
            // A file left by an earlier run would hand the test a stale pid.
            if let Err(error) = std::fs::remove_file(&pid_file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                panic!("could not clear {}: {error}", pid_file.display());
            }
            let reply_line = reply
                .map(|reply| format!("echo '{reply}'\n"))
                .unwrap_or_default();
            let script = format!(
                "#!/bin/sh\necho $$ > '{}'\n{reply_line}exec sleep 60\n",
                pid_file.display()
            );
            let binary = directory.join("codex");
            std::fs::write(&binary, script).expect("write the fake codex");
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .expect("make the fake codex executable");
            Self { directory }
        }

        fn binary(&self) -> std::path::PathBuf {
            self.directory.join("codex")
        }

        fn command(&self) -> Command {
            let mut command = util::command::new_command(self.binary());
            command.arg("app-server");
            command
        }

        fn pid(&self) -> Option<u32> {
            std::fs::read_to_string(self.directory.join("pid"))
                .ok()?
                .trim()
                .parse()
                .ok()
        }

        /// `kill -0` still succeeds on a zombie, so this passes only once the
        /// process has been both stopped and reaped.
        fn assert_reaped(&self) {
            let pid = self.pid().expect("the fake codex wrote its pid");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let still_there = smol::block_on(
                    util::command::new_command("/bin/sh")
                        .args(["-c", &format!("kill -0 {pid} 2>/dev/null")])
                        .status(),
                )
                .expect("run kill -0")
                .success();
                if !still_there {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "codex app-server {pid} was left running or as a zombie"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[cfg(unix)]
    impl Drop for FakeCodex {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.directory) {
                eprintln!("could not remove {}: {error}", self.directory.display());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_read_reaps_the_app_server() {
        let codex = FakeCodex::new(
            "answers",
            Some(
                r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":5,"windowDurationMins":300,"resetsAt":1789913696}}}}"#,
            ),
        );
        let windows = smol::block_on(read_answer(codex.command(), Launched::Directly));
        assert!(windows.is_ok(), "the fake reply must parse: {windows:?}");
        codex.assert_reaped();
    }

    #[cfg(unix)]
    #[test]
    fn an_abandoned_read_kills_and_reaps_the_app_server() {
        let codex = FakeCodex::new("silent", None);
        let finished = smol::block_on(smol::future::or(
            async { Some(read_answer(codex.command(), Launched::Directly).await) },
            async {
                while codex.pid().is_none() {
                    smol::unblock(|| std::thread::sleep(Duration::from_millis(5))).await;
                }
                None
            },
        ));
        assert!(
            finished.is_none(),
            "a server that never answers cannot finish the read: {finished:?}"
        );
        codex.assert_reaped();
    }

    /// What npm installs on Windows: a script that starts the real `codex`,
    /// here one that holds `beat` open for as long as it lives.
    #[cfg(windows)]
    struct InstalledCodex {
        folder: tempfile::TempDir,
    }

    #[cfg(windows)]
    impl InstalledCodex {
        fn new(reply: Option<&str>) -> Self {
            let folder = tempfile::tempdir().expect("a folder for the scripts");
            let script = |name: &str, lines: &str| {
                std::fs::write(
                    folder.path().join(name),
                    format!("@echo off\r\n{lines}\r\n"),
                )
                .expect("write the script");
            };
            let reply = reply
                .map(|reply| format!("echo {reply}\r\n"))
                .unwrap_or_default();
            // Held open before the reply is out, by the script and by what it
            // waits on. That ends by itself, so a failed test leaves nothing
            // running for long.
            script(
                "real.cmd",
                &format!(
                    "call :held 2>>\"%~dp0beat\"\r\nexit /b\r\n:held\r\necho x>&2\r\n\
                     {reply}ping -n 30 127.0.0.1 >nul"
                ),
            );
            script("codex.cmd", "cmd /d /c \"%~dp0real.cmd\"");
            Self { folder }
        }

        fn command(&self) -> Command {
            app_server_command(&self.folder.path().join("codex.cmd"), None)
        }

        fn beats(&self) -> u64 {
            std::fs::metadata(self.folder.path().join("beat")).map_or(0, |beat| beat.len())
        }

        /// The whole tree is told at once and goes in its own time: it is gone
        /// once `beat` can be had by nobody else. The wait ends well before
        /// what is left running would end by itself.
        fn assert_stopped(&self) {
            use std::os::windows::fs::OpenOptionsExt as _;

            let beat = self.folder.path().join("beat");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while let Err(error) = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&beat)
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the real app-server is still running: {error}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_finished_read_stops_the_whole_tree_of_an_installed_codex() {
        let codex = InstalledCodex::new(Some(
            r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":5,"windowDurationMins":300,"resetsAt":1789913696}}}}"#,
        ));
        let answer = smol::block_on(read_answer(codex.command(), Launched::Directly));
        assert!(answer.is_ok(), "the reply must parse: {answer:?}");
        codex.assert_stopped();
    }

    #[cfg(windows)]
    #[test]
    fn an_abandoned_read_stops_the_whole_tree_of_an_installed_codex() {
        let codex = InstalledCodex::new(None);
        let finished = smol::block_on(smol::future::or(
            async { Some(read_answer(codex.command(), Launched::Directly).await) },
            async {
                while codex.beats() == 0 {
                    smol::unblock(|| std::thread::sleep(Duration::from_millis(5))).await;
                }
                None
            },
        ));
        assert!(
            finished.is_none(),
            "a server that never answers cannot finish the read: {finished:?}"
        );
        codex.assert_stopped();
    }

    /// The whole path against the real `codex` on this machine.
    ///
    /// `#[ignore]` on purpose and permanently: it spawns a process and depends on
    /// whoever is signed in, which is precisely the kind of I/O the rest of this
    /// crate goes out of its way to keep out of the suite. It exists because the
    /// schema behind `parse_windows` is still moving, and a fixture cannot notice
    /// that. Run it deliberately when the CLI is upgraded:
    ///
    /// ```text
    /// cargo test -p agent_usage -- --ignored --nocapture reading_a_live_codex
    /// ```
    /// A plain `#[test]` on its own executor, not a `#[gpui::test]`: gpui's test
    /// scheduler forbids parking, which is exactly what awaiting a real subprocess
    /// does. That is the right rule for the suite and the reason this one test has
    /// to step outside it.
    #[test]
    #[ignore = "spawns the real codex CLI; run by hand after a CLI upgrade"]
    fn reading_a_live_codex_app_server() {
        let Some(binary) = which::which_all("codex")
            .ok()
            .and_then(|mut found| found.find(|program| program.is_absolute()))
        else {
            eprintln!("skipped: no codex on PATH");
            return;
        };
        let command = app_server_command(&binary, None);
        match smol::block_on(read_answer(command, Launched::Directly))
            .map(|answer| answer.into_reading().windows)
        {
            Ok(windows) => {
                assert!(
                    !windows.is_empty(),
                    "a signed-in codex must report at least one window"
                );
                for window in &windows {
                    eprintln!(
                        "codex: {}% used, resets_at {:?}, label {:?}",
                        window.percent, window.resets_at, window.label
                    );
                    assert!(window.percent <= 100);
                }
            }
            Err(Unavailable::NotInstalled) => {
                eprintln!("skipped: no codex on PATH");
            }
            Err(other) => {
                panic!("codex is installed, so this should have produced windows: {other:?}")
            }
        }
    }

    /// Recorded from `codex-cli 0.149.0` on a live, signed-in machine.
    ///
    /// Kept whole rather than trimmed: `credits`, `planType`, `individualLimit`
    /// and `rateLimitsByLimitId` are all things this module must walk past without
    /// tripping, and a fixture that omits them would not prove that.
    const REAL_RESPONSE: &str = r#"{"id":2,"result":{
        "rateLimits":{
            "limitId":"codex","limitName":null,
            "primary":{"usedPercent":0,"windowDurationMins":43200,"resetsAt":1789913696},
            "secondary":null,
            "credits":{"hasCredits":false,"unlimited":false,"balance":null},
            "individualLimit":null,"spendControlReached":false,
            "planType":"free","rateLimitReachedType":null
        },
        "rateLimitsByLimitId":{"codex":{
            "limitId":"codex","limitName":null,
            "primary":{"usedPercent":0,"windowDurationMins":43200,"resetsAt":1789913696},
            "secondary":null
        }},
        "rateLimitResetCredits":{"availableCount":0}
    }}"#;

    #[test]
    fn the_recorded_response_yields_its_one_window() {
        let windows = parse_windows(REAL_RESPONSE).expect("the recorded response must parse");

        assert_eq!(
            windows.len(),
            1,
            "this account has one metered window; `secondary` is null and must not \
             become a phantom second row"
        );
        assert_eq!(windows[0].percent, 0);
        assert_eq!(
            windows[0].resets_at.map(|at| at.timestamp()),
            Some(1789913696),
            "unix seconds become an instant"
        );
        assert!(
            windows[0].label.is_none(),
            "`limitName` is null on this plan, so nothing stands in for the countdown"
        );
    }

    /// Codex names no kind, so the kind comes from the window's length — and the
    /// length in the recorded payload is neither of Claude's two.
    ///
    /// `windowDurationMins: 43200` is thirty days. A display that assumed the two
    /// familiar lengths would have labelled this `5h` with total confidence.
    #[test]
    fn the_window_kind_is_derived_from_its_length() {
        let windows = parse_windows(REAL_RESPONSE).unwrap();

        assert_eq!(
            windows[0].kind,
            WindowKind::Span(Duration::from_secs(43_200 * 60)),
            "the recorded account meters a thirty-day window"
        );
        assert_eq!(windows[0].kind.short_tag(), "30d");
        assert_eq!(windows[0].kind.long_name(), "30d window");
    }

    /// Codex's first window is the session's, so one that states no length is
    /// read as that rather than left unnamed, as Orca reads it.
    #[test]
    fn a_window_with_no_stated_length_takes_its_position() {
        let windows = parse_windows(
            r#"{"id":2,"result":{"rateLimits":{
                "primary": {"usedPercent": 12, "resetsAt": 1789913696}
            }}}"#,
        )
        .unwrap();

        assert_eq!(windows[0].kind, WindowKind::Session);
        assert_eq!(windows[0].percent, 12, "the number is still read");
    }

    /// A shorter window reads in hours, so the tag is not always days.
    #[test]
    fn a_span_shorter_than_a_day_reads_in_hours() {
        let windows = parse_windows(
            r#"{"id":2,"result":{"rateLimits":{
                "primary": {"usedPercent": 5, "windowDurationMins": 300, "resetsAt": 1789913696}
            }}}"#,
        )
        .unwrap();

        assert_eq!(windows[0].kind.short_tag(), "5h");
    }

    /// A plan reporting both windows yields both.
    #[test]
    fn both_windows_are_read_when_both_are_present() {
        let two = r#"{"id":2,"result":{"rateLimits":{
            "primary":   {"usedPercent": 42, "resetsAt": 1789913696},
            "secondary": {"usedPercent": 8,  "resetsAt": 1790913696}
        }}}"#;

        let windows = parse_windows(two).unwrap();
        assert_eq!(
            windows.iter().map(|w| w.percent).collect::<Vec<_>>(),
            vec![42, 8]
        );
    }

    /// `usedPercent` is typed as an integer, but a float must not break the parse.
    #[test]
    fn a_fractional_percentage_is_rounded_rather_than_refused() {
        let fractional = r#"{"result":{"rateLimits":{"primary":{"usedPercent":7.5}}}}"#;
        let windows = parse_windows(fractional).expect("a float is still a number");
        assert_eq!(windows[0].percent, 8);
    }

    /// `limitName`, when the server sends one, stands in for a missing countdown —
    /// the same role the model name plays on the Claude side.
    #[test]
    fn a_named_limit_with_no_reset_shows_its_name() {
        let named = r#"{"result":{"rateLimits":{
            "limitName":"Codex Cloud",
            "primary":{"usedPercent":12}
        }}}"#;

        let windows = parse_windows(named).unwrap();
        assert_eq!(windows[0].resets_at, None);
        assert_eq!(windows[0].label, Some("Codex Cloud".into()));
    }

    /// The reply is found by its id, not by arrival order.
    ///
    /// Two requests are in flight and the server interleaves notifications between
    /// their replies — a real one was observed doing exactly that — so matching
    /// loosely would parse the handshake's reply and report the schema unreadable.
    #[test]
    fn only_the_reply_with_the_right_id_is_taken() {
        let initialize_reply = r#"{"id":1,"result":{"userAgent":"zode/0.149.0","codexHome":"/x"}}"#;
        let notification =
            r#"{"method":"remoteControl/status/changed","params":{"status":"disabled"}}"#;

        assert!(
            !is_reply_to(initialize_reply, RATE_LIMITS_ID),
            "the handshake's own reply must not be mistaken for the answer"
        );
        assert!(
            !is_reply_to(notification, RATE_LIMITS_ID),
            "a notification carries no id at all"
        );
        assert!(is_reply_to(REAL_RESPONSE, RATE_LIMITS_ID));
    }

    /// Sending anything before `initialize` earns this, and it is a refusal rather
    /// than an unreadable payload — the distinction the usage panel depends on.
    #[test]
    fn the_not_initialized_refusal_is_reported_as_one() {
        let refused = r#"{"error":{"code":-32600,"message":"Not initialized"},"id":1}"#;

        match parse_windows(refused) {
            Err(Unavailable::Failed(reason)) => assert!(
                reason.contains("Not initialized"),
                "the server's own words are the most useful thing to show: {reason}"
            ),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// A response that arrives but cannot be read is its own outcome.
    ///
    /// This is the variant that exists because the field names above came from
    /// documentation rather than a live server: if they are wrong, this fires and
    /// the log says which names were expected.
    #[test]
    fn a_response_with_unexpected_field_names_is_unreadable_not_empty() {
        let renamed = r#"{"jsonrpc":"2.0","id":1,"result":{"rate_limits":{
            "primary": {"used_percent": 42.0, "resets_at": 1787000000}
        }}}"#;

        assert_eq!(
            parse_windows(renamed),
            Err(Unavailable::Unreadable(
                "codex answered, but this build could not read its rate limits".into()
            )),
            "a schema this build does not recognise must be reported, not silently blank"
        );
    }

    /// An explicit JSON-RPC error is a refusal, not an unreadable payload — a
    /// signed-out session lands here, and it needs a different sentence.
    #[test]
    fn a_json_rpc_error_is_reported_as_a_refusal() {
        let refused =
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"not signed in"}}"#;

        match parse_windows(refused) {
            Err(Unavailable::Failed(reason)) => {
                assert!(
                    reason.contains("not signed in"),
                    "the server's own words are the most useful thing to show: {reason}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The diagnostic log carries key names and no values.
    ///
    /// That is the whole reason it exists — to say which names came back when the
    /// expected ones did not — and it is also the reason it must not carry values:
    /// this payload comes from a process holding an authenticated session.
    #[test]
    fn the_diagnostic_reports_key_names_and_never_values() {
        let renamed = r#"{"jsonrpc":"2.0","id":1,"result":{"rate_limits":{
            "primary": {"used_percent": 42.0, "secret_ish": "sk-do-not-log-me"}
        }}}"#;

        let paths = key_paths(renamed);

        assert!(
            paths.iter().any(|path| path == "result.rate_limits"),
            "the actual names are what makes the mismatch fixable: {paths:?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path == "result.rate_limits.primary.used_percent"),
            "including the leaf names: {paths:?}"
        );
        assert!(
            !paths.iter().any(|path| path.contains("sk-do-not-log-me")),
            "a value must never appear, whatever it is: {paths:?}"
        );
        assert!(
            !paths.iter().any(|path| path.contains("42")),
            "not even harmless-looking ones: {paths:?}"
        );
    }

    #[test]
    fn a_line_that_is_not_json_is_unreadable() {
        assert!(matches!(
            parse_windows("codex: command not found"),
            Err(Unavailable::Unreadable(_))
        ));
    }

    /// A window with no percentage is dropped; the one beside it survives.
    #[test]
    fn a_window_without_a_percentage_is_skipped() {
        let partial = r#"{"result":{"rateLimits":{
            "primary":   {"resetsAt": 1787000000},
            "secondary": {"usedPercent": 7.0, "resetsAt": 1787500000}
        }}}"#;

        let windows = parse_windows(partial).expect("one usable window is enough");
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].percent, 7);
    }

    /// A percentage outside 0..=100 is clamped rather than trusted.
    #[test]
    fn a_percentage_is_clamped() {
        let odd = r#"{"result":{"rateLimits":{"primary":{"usedPercent":250.0,"resetsAt":0}}}}"#;
        let windows = parse_windows(odd).unwrap();
        assert_eq!(windows[0].percent, 100);
        assert_eq!(
            windows[0].resets_at, None,
            "a zero timestamp is absent data, not 1970"
        );
    }

    #[cfg(unix)]
    const ONE_WINDOW_REPLY: &str = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":5,"windowDurationMins":300,"resetsAt":1789913696}}}}"#;

    /// The app-server a remote project's quota comes from is the one on its
    /// host, reached through the host's command, and it is reaped there too.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_remote_project_s_app_server_runs_through_its_host(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let codex = FakeCodex::new("on-host", Some(ONE_WINDOW_REPLY));
        let host = Arc::new(crate::test_support::RecordingHost::running(&format!(
            "exec '{}' app-server",
            codex.binary().display()
        )));

        let windows = app_server_on_host(cx.executor(), HostHome::of(host.clone()))
            .await
            .map(|answer| answer.into_reading().windows);

        assert_eq!(windows.map(|windows| windows.len()), Ok(1));
        let asked = host.asked();
        assert_eq!(asked.len(), 1, "one app-server per read: {asked:?}");
        assert_eq!(asked[0].program, "codex");
        assert_eq!(asked[0].args, vec!["app-server"]);
        codex.assert_reaped();
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_host_without_codex_reports_it_not_installed(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let host = Arc::new(crate::test_support::RecordingHost::running(
            "exec 0<&-; exit 127",
        ));

        assert_eq!(
            app_server_on_host(cx.executor(), HostHome::of(host)).await,
            Err(Unavailable::NotInstalled)
        );
    }

    /// Driven without the deadline: under gpui's test executor its virtual
    /// timer can win against a host that takes real time to exit.
    #[cfg(unix)]
    fn read_through(
        host: &crate::test_support::RecordingHost,
    ) -> Result<Vec<UsageWindow>, Unavailable> {
        let command = host
            .command("codex", &["app-server"], &[], None)
            .expect("a connected host builds the command");
        smol::block_on(read_answer(command, Launched::ThroughHost))
            .map(|answer| answer.into_reading().windows)
    }

    /// `ssh` and `wsl.exe` close the server's output before they exit with the
    /// host's verdict, so that verdict must be waited for rather than cut off.
    #[cfg(unix)]
    #[test]
    fn a_wrapper_that_closes_its_output_before_exiting_is_heard_out() {
        let codex = FakeCodex::new("wrapper-exits-late", None);
        let host = crate::test_support::RecordingHost::running(&format!(
            "echo $$ > '{}'; exec 1>&-; sleep 0.2; exit 127",
            codex.directory.join("pid").display()
        ));

        assert_eq!(read_through(&host), Err(Unavailable::NotInstalled));
        codex.assert_reaped();
    }

    /// `ssh` exits 255 when it could not reach the host at all, which says
    /// nothing about whether `codex` is there.
    #[cfg(unix)]
    #[test]
    fn a_host_the_wrapper_cannot_reach_is_unavailable() {
        let host = crate::test_support::RecordingHost::running("exec 1>&-; sleep 0.2; exit 255");

        assert_eq!(read_through(&host), Err(Unavailable::HostUnavailable));
    }

    #[gpui::test]
    async fn a_host_that_cannot_be_reached_is_unavailable(cx: &mut gpui::TestAppContext) {
        let host = Arc::new(crate::test_support::RecordingHost::disconnected());

        assert_eq!(
            app_server_on_host(cx.executor(), HostHome::of(host.clone())).await,
            Err(Unavailable::HostUnavailable)
        );
        assert_eq!(host.asked().len(), 1);
    }
}
