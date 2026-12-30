//! A remote MCP server spoken to on behalf of a program that only knows
//! standard input and output, with the sign-in the program is not shown.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use anyhow::{Context as _, Result};
use futures::{
    AsyncBufReadExt as _, AsyncReadExt as _, FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    io::BufReader,
    lock::Mutex,
    stream::FuturesUnordered,
};
use gpui::BackgroundExecutor;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, Response,
    http::{HeaderName, HeaderValue, header},
};
use serde_json::{Value, json};
use std::sync::Arc;
use url::Url;

use crate::{
    oauth::{self, WwwAuthenticate},
    shared_sign_in::{AccessError, SharedAccess},
};

const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const REDIRECTS: usize = 5;
/// The most that is read of an answer that says something went wrong.
const ERROR_BODY_LIMIT: u64 = 64 * 1024;
/// The most that is read of one message, which an agent also has to take whole.
const MESSAGE_LIMIT: usize = 32 * 1024 * 1024;
const TOO_LONG: RemoteError =
    RemoteError::Unavailable("The server sent more than 32 MB in one message");
/// How many streams are listened to on which the answer has come already.
const STREAMS_AFTER_ANSWER: usize = 16;
/// How long the server may take to hear that the session is over.
const GOODBYE_LIMIT: Duration = Duration::from_secs(2);
const SERVER_ERROR: i32 = -32000;

/// Why a message got no answer. In words for the user, without anything the
/// server or the network said, which could hold a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// With what the server said about how, when it was asked.
    SignInNeeded(Option<WwwAuthenticate>),
    /// The server sends its callers to another origin, where nothing was sent.
    Elsewhere(String),
    Status(u16),
    Unreachable(String),
    Unavailable(&'static str),
    Unanswered,
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignInNeeded(_) => formatter.write_str("The server asks for a sign-in"),
            Self::Elsewhere(origin) => write!(
                formatter,
                "The server points to another address, {origin}. Nothing was sent there; if you \
                 trust it, add that address instead"
            ),
            Self::Status(403) => formatter
                .write_str("The server refused this (403): the sign-in or key may not cover it"),
            Self::Status(404) => {
                formatter.write_str("There is no MCP server at this address (404)")
            }
            Self::Status(status) => write!(formatter, "The server answered with error {status}"),
            Self::Unreachable(cause) if cause.is_empty() => {
                formatter.write_str("The server could not be reached")
            }
            Self::Unreachable(cause) => {
                write!(formatter, "The server could not be reached: {cause}")
            }
            Self::Unavailable(problem) => formatter.write_str(problem),
            Self::Unanswered => {
                formatter.write_str("The server closed the connection before it answered")
            }
        }
    }
}

impl std::error::Error for RemoteError {}

impl From<AccessError> for RemoteError {
    fn from(error: AccessError) -> Self {
        match error {
            AccessError::SignInNeeded => Self::SignInNeeded(None),
            AccessError::Unavailable(problem) => Self::Unavailable(problem),
        }
    }
}

/// What the server sends as server-sent events. Any of it may never end.
struct Events(BufReader<AsyncBody>);

impl Events {
    /// The data of the next event, or `None` when there are no more.
    async fn next(&mut self) -> Result<Option<String>, RemoteError> {
        let mut data = String::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = (&mut self.0)
                .take(MESSAGE_LIMIT as u64 + 1)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|error| unreachable(&error.into()))?;
            if read == 0 {
                return Ok((!data.is_empty()).then_some(data));
            }
            if line.len() + data.len() > MESSAGE_LIMIT {
                return Err(TOO_LONG);
            }
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                return Ok(Some(data));
            }
            if let Some(rest) = line.strip_prefix("data:") {
                data.push_str(rest);
                data.push('\n');
            }
        }
    }
}

/// A stream the server left open after its answer.
pub struct AfterAnswer(Events);

impl AfterAnswer {
    /// Gives `reply` each message that still comes, until the server hangs up.
    async fn listen(mut self, reply: &mut dyn FnMut(String)) -> Result<(), RemoteError> {
        while let Some(data) = self.0.next().await? {
            if serde_json::from_str::<Value>(&data).is_ok() {
                reply(on_one_line(&data));
            }
        }
        Ok(())
    }
}

/// A line break can only be between two tokens of the JSON.
fn on_one_line(message: &str) -> String {
    message.replace(['\r', '\n'], " ")
}

/// What the server has to be told with every message.
#[derive(Clone, Default)]
struct Conversation {
    session_id: Option<HeaderValue>,
    protocol_version: Option<HeaderValue>,
    /// The message that opened it, to open it again after the server has
    /// forgotten it.
    opening: Option<String>,
}

pub struct RemoteServer {
    http_client: Arc<dyn HttpClient>,
    address: Url,
    headers: Vec<(HeaderName, HeaderValue)>,
    access: Option<SharedAccess>,
    conversation: RefCell<Conversation>,
    /// Locked while the conversation is opened again.
    reopening: Mutex<()>,
}

impl RemoteServer {
    /// `headers` are the user's own for this server. Its `Authorization` gives
    /// way to `access`.
    pub fn new(
        http_client: Arc<dyn HttpClient>,
        address: Url,
        headers: &BTreeMap<String, String>,
        access: Option<SharedAccess>,
    ) -> Result<Self> {
        let headers = headers
            .iter()
            .map(|(name, value)| {
                let mut value = HeaderValue::from_str(value)
                    .ok()
                    .with_context(|| format!("The value of the header {name:?} cannot be sent"))?;
                value.set_sensitive(true);
                let name = HeaderName::try_from(name)
                    .ok()
                    .with_context(|| format!("{name:?} cannot name a header"))?;
                Ok((name, value))
            })
            .filter(|header| {
                access.is_none()
                    || !matches!(header, Ok((name, _)) if name == header::AUTHORIZATION)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            http_client,
            address,
            headers,
            access,
            conversation: RefCell::default(),
            reopening: Mutex::new(()),
        })
    }

    /// Sends one JSON-RPC message and gives `reply` each one that comes back
    /// for it, on one line, up to its answer. A server may leave the stream open
    /// after that, which is then returned; dropping it hangs up.
    pub async fn send(
        &self,
        message: &str,
        reply: &mut dyn FnMut(String),
    ) -> Result<Option<AfterAnswer>, RemoteError> {
        let parsed: Value = serde_json::from_str(message).unwrap_or_default();
        let is_opening = parsed["method"] == "initialize";
        if is_opening {
            *self.conversation.borrow_mut() = Conversation {
                opening: Some(message.to_string()),
                ..Conversation::default()
            };
        }
        let asked = self.conversation.borrow().session_id.clone();
        let mut response = self.post(message).await?;
        if response.status().as_u16() == 404 && asked.is_some() {
            self.reopen(asked).await?;
            response = self.post(message).await?;
        }
        self.read(response, request_id(&parsed), is_opening, reply)
            .await
    }

    async fn read(
        &self,
        mut response: Response<AsyncBody>,
        request: Option<&Value>,
        is_opening: bool,
        reply: &mut dyn FnMut(String),
    ) -> Result<Option<AfterAnswer>, RemoteError> {
        let mut pass_on = |text: &str| {
            let Ok(message) = serde_json::from_str::<Value>(text) else {
                return false;
            };
            let answers = message
                .as_array()
                .map_or(std::slice::from_ref(&message), Vec::as_slice)
                .iter()
                .any(|message| message.get("method").is_none() && message.get("id") == request);
            if is_opening && answers {
                self.conversation.borrow_mut().protocol_version =
                    message["result"]["protocolVersion"]
                        .as_str()
                        .and_then(|version| HeaderValue::from_str(version).ok());
            }
            reply(on_one_line(text));
            answers
        };
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !status.is_success() {
            let mut body = String::new();
            let read = response
                .body_mut()
                .take(ERROR_BODY_LIMIT)
                .read_to_string(&mut body)
                .await;
            // Some servers put the answer in one of these.
            if read.is_ok() && request.is_some() && body.contains("\"jsonrpc\"") && pass_on(&body) {
                return Ok(None);
            }
            return Err(RemoteError::Status(status.as_u16()));
        }
        if is_opening && let Some(session_id) = response.headers().get(SESSION_ID) {
            self.conversation.borrow_mut().session_id = Some(session_id.clone());
        }
        // It only says that a message that wants no answer has come. What some
        // servers write under it is no message.
        if status.as_u16() == 202 {
            return if request.is_none() {
                Ok(None)
            } else {
                Err(RemoteError::Unanswered)
            };
        }
        if content_type.starts_with("text/event-stream") {
            let mut events = Events(BufReader::new(response.into_body()));
            if request.is_none() {
                return Ok(Some(AfterAnswer(events)));
            }
            while let Some(data) = events.next().await? {
                // Anything else than JSON is there to keep the line open.
                if pass_on(&data) {
                    return Ok(Some(AfterAnswer(events)));
                }
            }
            return Err(RemoteError::Unanswered);
        }
        let mut body = Vec::new();
        response
            .body_mut()
            .take(MESSAGE_LIMIT as u64 + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|error| unreachable(&error.into()))?;
        if body.len() > MESSAGE_LIMIT {
            return Err(TOO_LONG);
        }
        if pass_on(&String::from_utf8_lossy(&body)) || request.is_none() {
            Ok(None)
        } else {
            Err(RemoteError::Unanswered)
        }
    }

    /// Opens the conversation again after the server has forgotten the one
    /// under `forgotten`. The program at the other end would not know to.
    async fn reopen(&self, forgotten: Option<HeaderValue>) -> Result<(), RemoteError> {
        let _reopening = self.reopening.lock().await;
        let opening = {
            let mut conversation = self.conversation.borrow_mut();
            if conversation.session_id != forgotten {
                return Ok(());
            }
            conversation.session_id = None;
            conversation.opening.clone()
        };
        let opening = opening.ok_or(RemoteError::Status(404))?;
        let parsed: Value = serde_json::from_str(&opening).unwrap_or_default();
        let response = self.post(&opening).await?;
        self.read(response, request_id(&parsed), true, &mut |_| {})
            .await?;
        let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        self.post(&ready.to_string()).await?;
        Ok(())
    }

    async fn post(&self, message: &str) -> Result<Response<AsyncBody>, RemoteError> {
        let token = match &self.access {
            Some(access) => Some(access.token(None).await?),
            None => None,
        };
        let response = self
            .request(Method::POST, message, token.as_deref())
            .await?;
        if response.status().as_u16() != 401 {
            return Ok(response);
        }
        let challenge = challenge(&response);
        let (Some(access), Some(refused)) = (&self.access, token) else {
            return Err(RemoteError::SignInNeeded(Some(challenge)));
        };
        let token = access.token(Some(&refused)).await?;
        let response = self.request(Method::POST, message, Some(&token)).await?;
        if response.status().as_u16() == 401 {
            return Err(RemoteError::SignInNeeded(Some(challenge)));
        }
        Ok(response)
    }

    /// Never leaves the origin of the address the user gave: the token and the
    /// user's headers are for it alone, and so is what the agent says.
    async fn request(
        &self,
        method: Method,
        message: &str,
        token: Option<&str>,
    ) -> Result<Response<AsyncBody>, RemoteError> {
        let mut address = self.address.clone();
        for _ in 0..=REDIRECTS {
            let request = self
                .build(method.clone(), &address, message, token)
                .map_err(|_| RemoteError::Unavailable("The address or a header cannot be sent"))?;
            let response = self
                .http_client
                .send(request)
                .await
                .map_err(|error| unreachable(&error))?;
            if !matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
                return Ok(response);
            }
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|location| location.to_str().ok())
                .and_then(|location| address.join(location).ok())
                .ok_or(RemoteError::Status(response.status().as_u16()))?;
            if next.origin() != self.address.origin() {
                return Err(RemoteError::Elsewhere(next.origin().ascii_serialization()));
            }
            address = next;
        }
        Err(RemoteError::Unavailable(
            "The server keeps pointing to other addresses",
        ))
    }

    fn build(
        &self,
        method: Method,
        address: &Url,
        message: &str,
        token: Option<&str>,
    ) -> Result<Request<AsyncBody>> {
        let mut request = Request::builder()
            .method(method)
            .uri(address.as_str())
            .follow_redirects(RedirectPolicy::NoFollow)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(token) = token {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        let conversation = self.conversation.borrow();
        if let Some(session_id) = &conversation.session_id {
            request = request.header(SESSION_ID, session_id);
        }
        if let Some(version) = &conversation.protocol_version {
            request = request.header(PROTOCOL_VERSION, version);
        }
        Ok(request.body(AsyncBody::from(message.to_string()))?)
    }

    /// Tells the server that the conversation is over, and lets a renewal of
    /// the sign-in under way be saved.
    pub async fn finish(&self, executor: &BackgroundExecutor) {
        if let Some(access) = &self.access {
            access.settle().await;
        }
        if self.conversation.borrow().session_id.is_none() {
            return;
        }
        let goodbye = async {
            // Not renewed for this: the process may end before it is saved.
            let token = match &self.access {
                Some(access) => access.held(None).await,
                None => None,
            };
            // Most servers let go of a session by themselves too.
            self.request(Method::DELETE, "", token.as_deref())
                .await
                .ok();
        };
        futures::future::select(Box::pin(goodbye), executor.timer(GOODBYE_LIMIT)).await;
    }
}

/// The id of a request, which gets an answer; anything else does not.
fn request_id(message: &Value) -> Option<&Value> {
    message.get("method")?;
    message.get("id")
}

fn challenge(response: &Response<AsyncBody>) -> WwwAuthenticate {
    response
        .headers()
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| oauth::parse_www_authenticate(value).ok())
        .unwrap_or(WwwAuthenticate {
            resource_metadata: None,
            scope: None,
            error: None,
            error_description: None,
        })
}

/// Only the innermost cause: the ones around it quote the address, which may
/// hold a key.
fn unreachable(error: &anyhow::Error) -> RemoteError {
    let cause = error.root_cause().to_string();
    if cause.contains("://") {
        return RemoteError::Unreachable(String::new());
    }
    RemoteError::Unreachable(cause)
}

/// Carries a program's messages, one a line, to the server and what comes back
/// to the program, until the program has closed its side or `output` fails. A
/// request that gets no answer is answered with the reason.
pub async fn forward(
    server: &RemoteServer,
    mut input: mpsc::UnboundedReceiver<String>,
    output: impl Fn(&str) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let deliver = async |line: String| -> std::io::Result<Option<AfterAnswer>> {
        let mut written = Ok(());
        let sent = server
            .send(&line, &mut |message| {
                if written.is_ok() {
                    written = output(&message);
                }
            })
            .await;
        written?;
        let error = match sent {
            Ok(after_answer) => return Ok(after_answer),
            Err(error) => error,
        };
        let message: Value = serde_json::from_str(&line).unwrap_or_default();
        let Some(id) = request_id(&message) else {
            return Ok(None);
        };
        let explanation = match &error {
            RemoteError::SignInNeeded(_) if server.access.is_none() => {
                "The server refused the request (401). Check the headers saved for it, or sign \
                 in, in Zode: Manage Agents, MCP Servers."
                    .to_string()
            }
            RemoteError::SignInNeeded(_) => {
                "Nobody is signed in to this server any more. Sign in again in Zode: Manage \
                 Agents, MCP Servers."
                    .to_string()
            }
            error => format!("{error}."),
        };
        output(
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": SERVER_ERROR, "message": explanation },
            })
            .to_string(),
        )?;
        Ok(None)
    };
    let listen = async |after_answer: AfterAnswer, hang_up: oneshot::Receiver<()>| {
        let mut written = Ok(());
        {
            let mut pass_on = |message: String| {
                if written.is_ok() {
                    written = output(&message);
                }
            };
            let listening = std::pin::pin!(after_answer.listen(&mut pass_on));
            // Its request has been answered, so how it ends is nobody's concern.
            futures::future::select(listening, hang_up).await;
        }
        written
    };
    let mut under_way = FuturesUnordered::new();
    let mut listening = FuturesUnordered::new();
    // Dropping one hangs up.
    let mut open: VecDeque<oneshot::Sender<()>> = VecDeque::new();
    let mut keep = |after_answer: Option<AfterAnswer>| {
        let after_answer = after_answer?;
        open.retain(|stream| !stream.is_canceled());
        if open.len() >= STREAMS_AFTER_ANSWER {
            open.pop_front();
        }
        let (stream, hang_up) = oneshot::channel();
        open.push_back(stream);
        Some(listen(after_answer, hang_up))
    };
    loop {
        futures::select_biased! {
            done = under_way.select_next_some() => listening.extend(keep(done?)),
            written = listening.select_next_some() => written?,
            line = input.next().fuse() => {
                let Some(line) = line else {
                    return Ok(());
                };
                if line.trim().is_empty() {
                    continue;
                }
                let message: Value = serde_json::from_str(&line).unwrap_or_default();
                // Nothing may overtake these two.
                if matches!(
                    message["method"].as_str(),
                    Some("initialize" | "notifications/initialized")
                ) {
                    listening.extend(keep(deliver(line).await?));
                } else {
                    under_way.push(deliver(line));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "remote_server_tests.rs"]
mod tests;
