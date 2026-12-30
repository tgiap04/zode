use futures::{SinkExt as _, channel::mpsc};
use gpui::{
    App, AppContext, AsyncWindowContext, BackgroundExecutor, Entity, FutureExt as _, Task,
    WeakEntity, Window,
};
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request, Response, StatusCode, Url,
};
use i18n::{Message, mark, tr_message};
use jupyter_protocol::{
    ExecutionState, JupyterError, JupyterKernelspec, JupyterMessage, KernelInfoReply,
};

use async_tungstenite::WebSocketStream;
use async_tungstenite::tokio::{ConnectStream, connect_async_with_tls_connector_and_config};
use async_tungstenite::tungstenite::{
    self, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig,
};

use futures::{Stream, StreamExt};
use smol::io::AsyncReadExt as _;

use super::{
    KERNEL_CONNECT_TIMEOUT, KERNEL_STOP_TIMEOUT, KernelSession, MAX_QUOTED_LENGTH, RunningKernel,
    connect_unless_exited, contain_panic, describe_json_error, describe_unreadable_message,
    finish_even_if_cancelled, quoted,
};
use anyhow::{Context as _, Result};
use jupyter_websocket_client::{
    JupyterWebSocket, JupyterWebSocketReader, JupyterWebSocketWriter, KernelLaunchRequest,
    KernelSpecsResponse, ProtocolMode, RemoteServer,
};
use std::{fmt::Debug, sync::Arc, time::Duration};
use util::ResultExt as _;

/// The largest message, and the largest frame of one, taken from a Jupyter server. A
/// figure or a table arrives in one piece, and one that is refused costs the whole
/// connection, so this is well above what a notebook can show. It bounds what one
/// message makes this process hold while it arrives. It does not bound what reading
/// it costs, as a message is parsed whole, at many times its size, nor how many
/// messages wait to be shown.
const MAX_SERVER_MESSAGE_SIZE: usize = 64 * 1024 * 1024;

/// The longest answer that is read to a request for a new kernel. What Jupyter
/// answers is a few hundred bytes.
const MAX_KERNEL_ANSWER_LENGTH: usize = 64 * 1024;

/// How long the answer to a request for a new kernel is waited for, by the request
/// itself: it goes on when its caller has stopped waiting, so that a kernel that is
/// started late can still be deleted.
const LAUNCH_ANSWER_TIMEOUT: Duration = KERNEL_CONNECT_TIMEOUT.saturating_mul(2);

/// The longest list of a server's kernels that is read. Each entry is a few
/// hundred bytes.
const MAX_KERNEL_SPECS_LENGTH: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RemoteKernelSpecification {
    pub name: String,
    pub url: String,
    pub token: String,
    pub kernelspec: JupyterKernelspec,
}

pub async fn launch_remote_kernel(
    remote_server: &RemoteServer,
    http_client: Arc<dyn HttpClient>,
    kernel_name: &str,
    _path: &str,
) -> Result<String> {
    //
    let kernel_launch_request = KernelLaunchRequest {
        name: kernel_name.to_string(),
        // Note: since the path we have locally may not be the same as the one on the remote server,
        // we don't send it. We'll have to evaluate this decision along the way.
        path: None,
    };

    let kernel_launch_request = serde_json::to_string(&kernel_launch_request)?;

    let request = Request::builder()
        .method("POST")
        .uri(&remote_server.api_url("/kernels"))
        .header("Authorization", format!("token {}", remote_server.token))
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::from(kernel_launch_request))?;

    let response = send(&http_client, request).await?;
    ensure_not_redirected(&response)?;

    let status = response.status();
    if !status.is_success() {
        // One byte more than is shown, to see whether anything is left out.
        let mut answer = Vec::new();
        let read = response
            .into_body()
            .take(MAX_QUOTED_LENGTH as u64 + 1)
            .read_to_end(&mut answer)
            .await;
        if let Err(error) = read {
            log::warn!(
                "the Jupyter server's reason for refusing a kernel could not be read ({})",
                error.kind()
            );
        }
        anyhow::bail!(tr_message!(
            "Failed to launch kernel: {status}: {answer}",
            status,
            answer = quoted(&answer)
        ));
    }

    let body = read_answer(response.into_body(), MAX_KERNEL_ANSWER_LENGTH)
        .await?
        .context(mark(
            "the Jupyter server's answer to starting a kernel is too long. Its kernel was not taken, and may still run there."
        ))?;

    let response: jupyter_websocket_client::Kernel =
        serde_json::from_slice(&body).map_err(|error| unreadable_answer(&error))?;
    anyhow::ensure!(
        is_usable_kernel_id(&response.id),
        mark(
            "the Jupyter server answered with a kernel id that is not made of letters, digits, `-` and `_`. Its kernel was not taken, and may still run there."
        )
    );

    Ok(response.id)
}

/// The id is the server's choice and goes into the addresses its kernel is talked to
/// and deleted at. One with a `/` or a `..` in it would name another place there.
fn is_usable_kernel_id(kernel_id: &str) -> bool {
    !kernel_id.is_empty()
        && kernel_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

async fn delete_remote_kernel(
    http_client: Arc<dyn HttpClient>,
    url: String,
    token: String,
) -> Result<()> {
    let request = Request::builder()
        .method("DELETE")
        .uri(&url)
        .header("Authorization", format!("token {}", token))
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::default())?;

    let response = send(&http_client, request).await?;
    ensure_not_redirected(&response)?;

    match response.status() {
        StatusCode::NO_CONTENT => Ok(()),
        // Gone already, which is what was asked for.
        StatusCode::NOT_FOUND => Ok(()),
        status => anyhow::bail!(tr_message!("Failed to shutdown kernel: {status}", status)),
    }
}

/// The body of a Jupyter server's answer, or `None` for one that is longer than
/// `limit` bytes.
async fn read_answer(body: AsyncBody, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut answer = Vec::new();
    // One byte more than is taken, to see whether anything is left out.
    body.take(limit as u64 + 1).read_to_end(&mut answer).await?;
    Ok((answer.len() <= limit).then_some(answer))
}

/// Sends a request to a Jupyter server. When no answer comes, only the kind of
/// failure is kept of the error: its text names the address the request went to,
/// which holds the token when the address was copied from what Jupyter prints.
async fn send(
    http_client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
) -> Result<Response<AsyncBody>> {
    http_client.send(request).await.map_err(|error| {
        let kind = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        match kind {
            Some(kind) => anyhow::anyhow!(tr_message!(
                "the Jupyter server could not be reached ({kind})",
                kind
            )),
            None => anyhow::anyhow!(mark("the Jupyter server could not be reached")),
        }
    })
}

/// What is wrong with an answer that is no JSON of the expected kind, without what
/// it said: the parser quotes the values it stumbles over, at any length.
fn unreadable_answer(error: &serde_json::Error) -> anyhow::Error {
    anyhow::anyhow!(tr_message!(
        "the Jupyter server's answer could not be read: {error}",
        error = describe_json_error(error)
    ))
}

/// A redirect is not what was asked for, and is not followed either: the request
/// would go on as a GET to wherever the server points, such as a login page, and
/// that page's answer would be taken for the server's.
fn ensure_not_redirected(response: &Response<AsyncBody>) -> Result<()> {
    anyhow::ensure!(
        !response.status().is_redirection(),
        tr_message!(
            "the Jupyter server answered with a redirect ({status}) instead of doing what was asked",
            status = response.status()
        )
    );
    Ok(())
}

/// A kernel on a Jupyter server. The server would keep it for ever, so dropping this
/// deletes it.
struct ServerKernel {
    kernel_id: String,
    remote_server: RemoteServer,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    deleted: bool,
}

impl ServerKernel {
    fn new(
        kernel_id: String,
        remote_server: RemoteServer,
        http_client: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
    ) -> Self {
        Self {
            kernel_id,
            remote_server,
            http_client,
            executor,
            deleted: false,
        }
    }

    /// Asks the server to delete the kernel, unless it was asked before.
    fn delete(&mut self) -> Task<Result<()>> {
        if std::mem::replace(&mut self.deleted, true) {
            return Task::ready(Ok(()));
        }
        let deleted = delete_remote_kernel(
            self.http_client.clone(),
            self.remote_server
                .api_url(&format!("/kernels/{}", self.kernel_id)),
            self.remote_server.token.clone(),
        );
        let executor = self.executor.clone();
        self.executor.spawn(async move {
            deleted
                .with_timeout(KERNEL_STOP_TIMEOUT, &executor)
                .await
                .context(mark("the Jupyter server did not answer"))?
        })
    }

    fn delete_and_log(&mut self) -> Task<()> {
        let deleted = self.delete();
        self.executor.spawn(async move {
            deleted
                .await
                .context(mark("deleting the kernel on the Jupyter server"))
                .log_err();
        })
    }
}

impl Drop for ServerKernel {
    fn drop(&mut self) {
        if !self.deleted {
            self.delete_and_log().detach();
        }
    }
}

pub async fn list_remote_kernelspecs(
    remote_server: RemoteServer,
    http_client: Arc<dyn HttpClient>,
) -> Result<Vec<RemoteKernelSpecification>> {
    let url = remote_server.api_url("/kernelspecs");

    let request = Request::builder()
        .method("GET")
        .uri(&url)
        .header("Authorization", format!("token {}", remote_server.token))
        .body(AsyncBody::default())?;

    let response = send(&http_client, request).await?;

    anyhow::ensure!(
        response.status().is_success(),
        tr_message!(
            "Failed to fetch kernel specs: {status}",
            status = response.status()
        )
    );
    let body = read_answer(response.into_body(), MAX_KERNEL_SPECS_LENGTH)
        .await?
        .context(mark("the Jupyter server's list of kernels is too long"))?;

    let kernel_specs: KernelSpecsResponse =
        serde_json::from_slice(&body).map_err(|error| unreadable_answer(&error))?;

    let remote_kernelspecs = kernel_specs
        .kernelspecs
        .into_iter()
        .map(|(name, spec)| RemoteKernelSpecification {
            name,
            url: remote_server.base_url.clone(),
            token: remote_server.token.clone(),
            kernelspec: spec.spec,
        })
        .collect::<Vec<RemoteKernelSpecification>>();

    anyhow::ensure!(
        !remote_kernelspecs.is_empty(),
        mark("No kernel specs found")
    );
    Ok(remote_kernelspecs)
}

impl PartialEq for RemoteKernelSpecification {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.url == other.url
    }
}

impl Eq for RemoteKernelSpecification {}

pub struct RemoteRunningKernel {
    server_kernel: ServerKernel,
    _receiving_task: Task<Result<()>>,
    _routing_task: Task<Result<()>>,
    pub working_directory: std::path::PathBuf,
    pub request_tx: mpsc::Sender<JupyterMessage>,
    pub stdin_tx: mpsc::Sender<JupyterMessage>,
    pub execution_state: ExecutionState,
    pub kernel_info: Option<KernelInfoReply>,
}

impl RemoteRunningKernel {
    pub fn new<S: KernelSession + 'static>(
        kernelspec: RemoteKernelSpecification,
        working_directory: std::path::PathBuf,
        session: Entity<S>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        let session = session.downgrade();
        let remote_server = RemoteServer {
            base_url: kernelspec.url,
            token: kernelspec.token,
        };

        let http_client = cx.http_client();

        window.spawn(cx, async move |cx| {
            let executor = cx.background_executor().clone();
            let launch = finish_even_if_cancelled(&executor, {
                let remote_server = RemoteServer {
                    base_url: remote_server.base_url.clone(),
                    token: remote_server.token.clone(),
                };
                let http_client = http_client.clone();
                let executor = executor.clone();
                let working_directory = working_directory.clone();
                async move {
                    let kernel_id = launch_remote_kernel(
                        &remote_server,
                        http_client.clone(),
                        &kernelspec.name,
                        working_directory.to_str().unwrap_or_default(),
                    )
                    .with_timeout(LAUNCH_ANSWER_TIMEOUT, &executor)
                    .await
                    .context(mark("the Jupyter server did not answer"))??;
                    Ok(ServerKernel::new(
                        kernel_id,
                        remote_server,
                        http_client,
                        executor,
                    ))
                }
            });
            // The kernel runs elsewhere, so only the time limit ends the wait.
            let timeout = cx.background_executor().timer(KERNEL_CONNECT_TIMEOUT);
            let connect = connect_to_launched_kernel(launch, &remote_server, &*cx);
            let (server_kernel, ws_stream) =
                connect_unless_exited(connect, futures::future::pending(), timeout).await?;

            let kernel_socket = JupyterWebSocket {
                inner: ws_stream,
                protocol_mode: ProtocolMode::Json,
            };
            let (mut w, r): (JupyterWebSocketWriter, JupyterWebSocketReader) =
                kernel_socket.split();

            let (request_tx, mut request_rx) =
                futures::channel::mpsc::channel::<JupyterMessage>(100);

            let routing_task = cx.background_spawn({
                async move {
                    while let Some(message) = request_rx.next().await {
                        w.send(message)
                            .await
                            .context(mark("sending to the Jupyter server"))
                            .log_err();
                    }
                    Ok(())
                }
            });

            let receiving_task = cx.spawn(async move |cx| {
                receive_messages(r, session, cx).await;
                Ok(())
            });

            let stdin_tx = request_tx.clone();

            anyhow::Ok(Box::new(Self {
                _routing_task: routing_task,
                _receiving_task: receiving_task,
                server_kernel,
                working_directory,
                request_tx,
                stdin_tx,
                // todo(kyle): pull this from the kernel API to start with
                execution_state: ExecutionState::Idle,
                kernel_info: None,
            }) as Box<dyn RunningKernel>)
        })
    }
}

async fn connect_to_launched_kernel(
    launch: impl Future<Output = Result<ServerKernel>>,
    remote_server: &RemoteServer,
    cx: &impl AppContext,
) -> Result<(ServerKernel, WebSocketStream<ConnectStream>)> {
    let kernel = launch.await?;
    let stream = connect_to_channels(remote_server, &kernel.kernel_id, cx).await?;
    Ok((kernel, stream))
}

/// The address a kernel's messages are exchanged at.
fn channels_address(remote_server: &RemoteServer, kernel_id: &str) -> Result<Url> {
    let mut address = Url::parse(&remote_server.api_url(&format!("/kernels/{kernel_id}/channels")))
        .context(mark("the address of the Jupyter server"))?;
    let scheme = match address.scheme() {
        "http" => "ws",
        "https" => "wss",
        other => anyhow::bail!(tr_message!(
            "a Jupyter server is reached over http or https, not {other}",
            other
        )),
    };
    address
        .set_scheme(scheme)
        .map_err(|()| anyhow::anyhow!(mark("the address of the Jupyter server cannot be used")))?;
    address
        .query_pairs_mut()
        .append_pair("token", &remote_server.token);
    Ok(address)
}

fn server_message_limits() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_SERVER_MESSAGE_SIZE))
        .max_frame_size(Some(MAX_SERVER_MESSAGE_SIZE))
}

async fn connect_to_channels(
    remote_server: &RemoteServer,
    kernel_id: &str,
    cx: &impl AppContext,
) -> Result<WebSocketStream<ConnectStream>> {
    let address = channels_address(remote_server, kernel_id)?;
    let mut req: Request<()> = address.as_str().into_client_request()?;
    let headers = req.headers_mut();

    headers.insert(
        "User-Agent",
        HeaderValue::from_str(&format!(
            "Zode/{} ({}; {})",
            "repl",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))?,
    );

    let config = server_message_limits();
    // Without a connector the library trusts no certificate at all, so an `https`
    // server gets the one the rest of the app uses.
    let tls_config = Arc::new(http_client_tls::tls_config());
    // The socket is Tokio's, which opens one only from inside its runtime.
    let (ws_stream, _response) = gpui_tokio::Tokio::spawn_result(cx, async move {
        let connector = Some(tls_config.into());
        Ok(connect_async_with_tls_connector_and_config(req, connector, Some(config)).await?)
    })
    .await?;
    Ok(ws_stream)
}

/// What is wrong with a message, without what it said.
fn describe_unreadable_server_message(error: &anyhow::Error) -> String {
    let message_type = error.chain().find_map(|cause| match cause.downcast_ref() {
        Some(JupyterError::ParseError { msg_type, .. }) => Some(msg_type.as_str()),
        _ => None,
    });
    let json_error = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<serde_json::Error>());
    match json_error {
        Some(json_error) => {
            describe_unreadable_message("the Jupyter server", message_type, json_error)
        }
        None => "kernel: unreadable message on the Jupyter server".to_string(),
    }
}

/// Hands every message to the session until the server closes the connection, or
/// sends what cannot be read without a panic. The kernel is dropped by its session
/// then, which deletes it on the server.
async fn receive_messages<S: KernelSession + 'static>(
    mut messages: impl Stream<Item = Result<JupyterMessage>> + Unpin,
    session: WeakEntity<S>,
    cx: &mut AsyncWindowContext,
) {
    let mut error_message = Message::from(mark("the connection to the Jupyter server was closed"));
    loop {
        let message = match contain_panic("reading from the Jupyter server", messages.next()).await
        {
            Ok(Some(message)) => message,
            Ok(None) => break,
            // A stream that panicked is in no state to be read again.
            Err(error) => {
                error_message = tr_message!(
                    "the kernel was given up: {error}",
                    error = Message::of(&error)
                );
                break;
            }
        };
        match message {
            Ok(message) => {
                let routed = session.update_in(cx, |session, window, cx| {
                    session.route(&message, window, cx);
                });
                // Nobody is left to read for.
                if routed.is_err() {
                    return;
                }
            }
            Err(error) if error.is::<tungstenite::Error>() => {
                error_message = Message::new(
                    format!("{error_message}: {error}"),
                    format!("{error_message:#}: {error}"),
                );
                break;
            }
            // Only this message is lost: the connection is fine.
            Err(error) => {
                log::warn!("{}", describe_unreadable_server_message(&error));
            }
        }
    }

    // Nothing is left to tell once the session is closed.
    session
        .update(cx, |session, cx| {
            session.kernel_errored(error_message, cx);
            cx.notify();
        })
        .ok();
}

impl Debug for RemoteRunningKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRunningKernel")
            // custom debug that keeps tokens out of logs
            .field(
                "remote_server url",
                &self.server_kernel.remote_server.base_url,
            )
            .field("working_directory", &self.working_directory)
            .field("request_tx", &self.request_tx)
            .field("execution_state", &self.execution_state)
            .field("kernel_info", &self.kernel_info)
            .finish()
    }
}

impl RunningKernel for RemoteRunningKernel {
    fn request_tx(&self) -> futures::channel::mpsc::Sender<runtimelib::JupyterMessage> {
        self.request_tx.clone()
    }

    fn stdin_tx(&self) -> futures::channel::mpsc::Sender<runtimelib::JupyterMessage> {
        self.stdin_tx.clone()
    }

    fn working_directory(&self) -> &std::path::PathBuf {
        &self.working_directory
    }

    fn execution_state(&self) -> &runtimelib::ExecutionState {
        &self.execution_state
    }

    fn set_execution_state(&mut self, state: runtimelib::ExecutionState) {
        self.execution_state = state;
    }

    fn kernel_info(&self) -> Option<&runtimelib::KernelInfoReply> {
        self.kernel_info.as_ref()
    }

    fn set_kernel_info(&mut self, info: runtimelib::KernelInfoReply) {
        self.kernel_info = Some(info);
    }

    fn force_shutdown(&mut self, _cx: &mut App) -> Task<anyhow::Result<()>> {
        self.server_kernel.delete()
    }

    fn kill(&mut self) -> Task<()> {
        self.request_tx.close_channel();
        self.stdin_tx.close_channel();
        self.server_kernel.delete_and_log()
    }
}

#[cfg(test)]
pub(crate) mod jupyter_server_test_support {
    use super::*;

    /// A kernel whose server is the app's HTTP client, with no messages.
    pub(crate) fn running_kernel(cx: &App) -> RemoteRunningKernel {
        let (request_tx, _) = mpsc::channel(1);
        RemoteRunningKernel {
            server_kernel: ServerKernel::new(
                "kernel-1".to_string(),
                RemoteServer {
                    base_url: "http://jupyter.invalid".to_string(),
                    token: "token".to_string(),
                },
                cx.http_client(),
                cx.background_executor().clone(),
            ),
            _receiving_task: Task::ready(Ok(())),
            _routing_task: Task::ready(Ok(())),
            working_directory: std::path::PathBuf::new(),
            stdin_tx: request_tx.clone(),
            request_tx,
            execution_state: ExecutionState::Idle,
            kernel_info: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures::{FutureExt as _, channel::oneshot};
    use gpui::{TestAppContext, VisualTestContext};
    use http_client::{FakeHttpClient, RedirectPolicy, Response};
    use jupyter_protocol::{ExecutionState, JupyterMessageContent, Status, StreamContent};
    use parking_lot::Mutex;
    use std::{
        pin::Pin,
        sync::atomic::{AtomicBool, Ordering},
        task::Poll,
    };

    use super::jupyter_server_test_support::running_kernel;
    use crate::kernels::MAX_QUOTED_LENGTH;
    use crate::kernels::test_support::{
        Listener, assert_a_caught_panic_was_logged, capture_logged_panics,
    };

    type Requests = Arc<Mutex<Vec<String>>>;

    /// A server that starts a kernel when asked, once `hold` ends, and remembers
    /// what it was asked.
    fn fake_server(hold: Option<oneshot::Receiver<()>>, cx: &mut VisualTestContext) -> Requests {
        fake_server_with_kernel_id("kernel-1", hold, cx)
    }

    fn fake_server_with_kernel_id(
        kernel_id: &'static str,
        hold: Option<oneshot::Receiver<()>>,
        cx: &mut VisualTestContext,
    ) -> Requests {
        let requests = Requests::default();
        let hold = Arc::new(Mutex::new(hold));
        let http_client = FakeHttpClient::create({
            let requests = requests.clone();
            move |request| {
                requests
                    .lock()
                    .push(format!("{} {}", request.method(), request.uri().path()));
                let hold = hold.lock().take();
                let is_delete = request.method() == "DELETE";
                async move {
                    if let Some(hold) = hold {
                        hold.await?;
                    }
                    if is_delete {
                        return Ok(Response::builder().status(204).body(AsyncBody::default())?);
                    }
                    Ok(Response::builder().status(200).body(
                        serde_json::json!({
                            "id": kernel_id,
                            "name": "python3",
                            "last_activity": "2026-01-01T00:00:00Z",
                            "execution_state": "starting",
                            "connections": 0,
                        })
                        .to_string()
                        .into(),
                    )?)
                }
            }
        });
        cx.update(|_, cx| cx.set_http_client(http_client));
        requests
    }

    fn launch(token: &str, cx: &mut VisualTestContext) -> Task<Result<Box<dyn RunningKernel>>> {
        launch_on("http://jupyter.invalid", token, cx)
    }

    fn launch_on(
        url: &str,
        token: &str,
        cx: &mut VisualTestContext,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        let session = cx.new(|_| Listener::default());
        let specification = RemoteKernelSpecification {
            name: "python3".to_string(),
            url: url.to_string(),
            token: token.to_string(),
            kernelspec: JupyterKernelspec {
                argv: Vec::new(),
                display_name: "python3".to_string(),
                language: "python".to_string(),
                interrupt_mode: None,
                metadata: None,
                env: None,
            },
        };
        cx.update(|window, cx| {
            RemoteRunningKernel::new(
                specification,
                std::path::PathBuf::new(),
                session,
                window,
                cx,
            )
        })
    }

    #[gpui::test]
    async fn test_a_kernel_that_cannot_be_connected_to_is_deleted(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let requests = fake_server(None, cx);

        // Fine for the fake server, but messages do not come from there.
        let launched = launch_on("ftp://jupyter.invalid", "token", cx).await;
        cx.run_until_parked();

        assert!(launched.is_err());
        assert_eq!(
            *requests.lock(),
            ["POST /api/kernels", "DELETE /api/kernels/kernel-1"]
        );
    }

    #[gpui::test]
    async fn test_a_kernel_id_that_does_not_fit_into_an_address_is_refused(
        cx: &mut TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        for kernel_id in [
            "../../../b/api/kernels/other",
            "kernel/1",
            "kernel 1",
            "kernel-1?next",
            "k\u{e9}rnel",
            "",
        ] {
            let requests = fake_server_with_kernel_id(kernel_id, None, cx);

            // Messages do not come from there, so a kernel that is taken is deleted.
            let launched = launch_on("ftp://jupyter.invalid", "token", cx).await;
            cx.run_until_parked();

            let error = match launched {
                Ok(_) => panic!("{kernel_id:?}: there is no kernel to connect to"),
                Err(error) => format!("{error:#}"),
            };
            assert_eq!(
                *requests.lock(),
                ["POST /api/kernels"],
                "{kernel_id:?} went into an address"
            );
            assert!(error.contains("kernel id"), "{kernel_id:?}: {error}");
            assert!(
                kernel_id.is_empty() || !error.contains(kernel_id),
                "{kernel_id:?}: {error}"
            );
        }
    }

    #[gpui::test]
    async fn test_a_kernel_whose_launch_was_cancelled_is_deleted(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (release, hold) = oneshot::channel();
        let requests = fake_server(Some(hold), cx);

        let launch = launch("token", cx);
        cx.run_until_parked();
        drop(launch);
        cx.run_until_parked();
        // Without the request nobody would learn which kernel was started.
        assert!(release.send(()).is_ok(), "the request is not given up");
        cx.run_until_parked();

        assert_eq!(
            *requests.lock(),
            ["POST /api/kernels", "DELETE /api/kernels/kernel-1"]
        );
    }

    #[gpui::test]
    async fn test_a_running_kernel_that_goes_away_is_deleted(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let requests = fake_server(None, cx);

        drop(cx.update(|_, cx| running_kernel(cx)));
        cx.run_until_parked();

        assert_eq!(*requests.lock(), ["DELETE /api/kernels/kernel-1"]);
    }

    #[gpui::test]
    async fn test_a_kernel_that_was_shut_down_is_deleted_once(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let requests = fake_server(None, cx);
        let mut kernel = cx.update(|_, cx| running_kernel(cx));

        cx.update(|_, cx| kernel.force_shutdown(cx))
            .await
            .expect("the server deletes it");
        drop(kernel);
        cx.run_until_parked();

        assert_eq!(*requests.lock(), ["DELETE /api/kernels/kernel-1"]);
    }

    /// A server that answers every request with `status` and `body`, and remembers
    /// whether it was asked not to be followed to another address.
    fn server_that_answers(
        status: u16,
        body: &str,
        cx: &mut VisualTestContext,
    ) -> Arc<Mutex<Vec<Option<RedirectPolicy>>>> {
        let body = body.to_string();
        let redirect_policies = Arc::new(Mutex::new(Vec::new()));
        let http_client = FakeHttpClient::create({
            let redirect_policies = redirect_policies.clone();
            move |request| {
                redirect_policies
                    .lock()
                    .push(request.extensions().get::<RedirectPolicy>().cloned());
                let body = body.clone();
                async move {
                    Ok(Response::builder()
                        .status(status)
                        .header("Location", "http://elsewhere.invalid/hub/login")
                        .body(body.into())?)
                }
            }
        });
        cx.update(|_, cx| cx.set_http_client(http_client));
        redirect_policies
    }

    #[gpui::test]
    async fn test_a_kernel_is_deleted_only_when_the_server_says_so(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for (status, is_deleted) in [
            (204, true),
            (404, true),
            (200, false),
            (301, false),
            (302, false),
            (303, false),
            (500, false),
        ] {
            let redirect_policies =
                server_that_answers(status, "<html>the user's secret</html>", cx);
            let mut kernel = cx.update(|_, cx| running_kernel(cx));

            let deleted = cx.update(|_, cx| kernel.force_shutdown(cx)).await;

            assert_eq!(deleted.is_ok(), is_deleted, "{status}: {deleted:?}");
            assert_eq!(
                *redirect_policies.lock(),
                [Some(RedirectPolicy::NoFollow)],
                "{status}: the request may be sent on to another address"
            );
            if let Err(error) = deleted {
                let error = format!("{error:#}");
                assert_eq!(
                    error.contains("redirect"),
                    (300..400).contains(&status),
                    "{status}: {error}"
                );
                assert!(error.contains(&status.to_string()), "{error}");
                assert!(!error.contains("secret"), "{error}");
                assert!(!error.contains("elsewhere"), "{error}");
            }
        }
    }

    #[gpui::test]
    async fn test_a_launch_that_is_redirected_fails(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let redirect_policies = server_that_answers(302, "<html>Sign in</html>", cx);

        let launched = launch("token", cx).await;

        let error = launch_error(launched);
        assert!(error.contains("redirect"), "{error}");
        assert!(error.contains("302"), "{error}");
        assert!(!error.contains("elsewhere"), "{error}");
        assert_eq!(
            *redirect_policies.lock(),
            [Some(RedirectPolicy::NoFollow)],
            "the request may be sent on to another address"
        );
    }

    fn launch_error(launched: Result<Box<dyn RunningKernel>>) -> String {
        match launched {
            Ok(_) => panic!("the server started no kernel"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[gpui::test]
    async fn test_a_refused_launch_shows_only_the_start_of_the_answer(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let page = format!("No such kernel{}the user's secret", " ".repeat(64 * 1024));
        server_that_answers(403, &page, cx);

        let error = launch_error(launch("token", cx).await);

        assert!(error.contains("403"), "{error}");
        assert!(error.contains("No such kernel"), "{error}");
        assert!(!error.contains("secret"), "the whole answer is shown");
        assert!(error.len() < 2 * MAX_QUOTED_LENGTH, "{}", error.len());
    }

    #[gpui::test]
    async fn test_an_answer_that_cannot_be_read_is_not_shown(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let kernel = serde_json::json!({
            "id": "kernel-1",
            "name": "python3",
            "last_activity": "2026-01-01T00:00:00Z",
            "execution_state": "starting",
            "connections": "the user's secret",
        });
        server_that_answers(200, &kernel.to_string(), cx);
        let launched = launch_error(launch("token", cx).await);

        let kernelspecs = serde_json::json!({
            "default": "python3",
            "kernelspecs": "the user's secret",
        });
        server_that_answers(200, &kernelspecs.to_string(), cx);
        let server = RemoteServer {
            base_url: "http://jupyter.invalid".to_string(),
            token: "token".to_string(),
        };
        let listed = list_remote_kernelspecs(server, cx.update(|_, cx| cx.http_client()))
            .await
            .expect_err("these are no kernelspecs");

        for error in [launched, format!("{listed:#}"), format!("{listed:?}")] {
            assert!(!error.contains("secret"), "{error}");
            assert!(error.contains("line 1 column"), "{error}");
        }
    }

    #[gpui::test]
    async fn test_a_request_that_fails_does_not_show_its_address(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        // What the app's own client answers with when nothing listens.
        let http_client = FakeHttpClient::create(|request| async move {
            let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
            Err(anyhow::Error::new(refused)
                .context(format!("error sending request for url ({})", request.uri())))
        });
        cx.update(|_, cx| cx.set_http_client(http_client.clone()));
        // The address as Jupyter prints it, token included.
        let address = "http://localhost:8888/?token=SECRET";
        let server = RemoteServer {
            base_url: address.to_string(),
            token: "SECRET".to_string(),
        };

        let listed = list_remote_kernelspecs(server, http_client)
            .await
            .expect_err("nothing listens there");
        let launched = launch_error(launch_on(address, "SECRET", cx).await);
        let deleted = delete_remote_kernel(
            cx.update(|_, cx| cx.http_client()),
            format!("{address}/api/kernels/kernel-1"),
            "SECRET".to_string(),
        )
        .await
        .expect_err("nothing listens there");

        for error in [
            format!("{listed:#}"),
            format!("{listed:?}"),
            launched,
            format!("{deleted:#}"),
            format!("{deleted:?}"),
        ] {
            assert!(!error.contains("SECRET"), "{error}");
            assert!(!error.contains("localhost"), "{error}");
            assert!(error.contains("connection refused"), "{error}");
        }
    }

    #[gpui::test]
    async fn test_quitting_waits_for_the_kernel_to_be_deleted(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (release, hold) = oneshot::channel();
        let requests = fake_server(Some(hold), cx);
        let mut kernel = cx.update(|_, cx| running_kernel(cx));

        let mut stopped = kernel.kill();
        cx.run_until_parked();
        assert_eq!(*requests.lock(), ["DELETE /api/kernels/kernel-1"]);
        assert!((&mut stopped).now_or_never().is_none());

        release.send(()).expect("the server is still deleting it");
        stopped.await;
    }

    #[gpui::test]
    async fn test_a_server_that_never_answers_ends_the_launch(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (_release, hold) = oneshot::channel();
        fake_server(Some(hold), cx);

        let launch = launch("token", cx);
        cx.run_until_parked();
        cx.executor().advance_clock(KERNEL_CONNECT_TIMEOUT);
        cx.run_until_parked();

        assert!(
            launch.now_or_never().is_some_and(|result| result.is_err()),
            "the launch is still waiting"
        );
    }

    fn kernel_answer(length: usize) -> String {
        let kernel = serde_json::json!({
            "id": "kernel-1",
            "name": "python3",
            "last_activity": "2026-01-01T00:00:00Z",
            "execution_state": "starting",
            "connections": 0,
        })
        .to_string();
        // JSON followed by spaces is the same JSON.
        format!(
            "{kernel}{}",
            " ".repeat(length.saturating_sub(kernel.len()))
        )
    }

    #[gpui::test]
    async fn test_an_answer_to_a_launch_that_is_too_long_is_refused(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for (length, is_read) in [
            (MAX_KERNEL_ANSWER_LENGTH, true),
            (MAX_KERNEL_ANSWER_LENGTH + 1, false),
            (32 * MAX_KERNEL_ANSWER_LENGTH, false),
        ] {
            server_that_answers(201, &kernel_answer(length), cx);

            // Messages do not come from there, so a launch that reads the answer
            // fails all the same, later.
            let error = launch_error(launch_on("ftp://jupyter.invalid", "token", cx).await);
            cx.run_until_parked();

            assert_eq!(
                error.contains("too long"),
                !is_read,
                "{length} bytes: {error}"
            );
        }
    }

    /// A body of which nothing ever arrives. Says when it is given up.
    struct SilentBody(Arc<AtomicBool>);

    impl futures::AsyncRead for SilentBody {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Pending
        }
    }

    impl Drop for SilentBody {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[gpui::test]
    async fn test_a_launch_nobody_waits_for_gives_up_on_its_answer(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let is_given_up = Arc::new(AtomicBool::new(false));
        let http_client = FakeHttpClient::create({
            let is_given_up = is_given_up.clone();
            move |_| {
                let body = SilentBody(is_given_up.clone());
                async move {
                    Ok(Response::builder()
                        .status(201)
                        .body(AsyncBody::from_reader(body))?)
                }
            }
        });
        cx.update(|_, cx| cx.set_http_client(http_client));

        let launch = launch("token", cx);
        cx.run_until_parked();
        drop(launch);
        cx.executor()
            .advance_clock(LAUNCH_ANSWER_TIMEOUT - Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!is_given_up.load(Ordering::SeqCst), "given up too early");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();

        assert!(
            is_given_up.load(Ordering::SeqCst),
            "the answer is still being read"
        );
    }

    #[gpui::test]
    async fn test_a_kernel_that_is_started_too_late_to_be_used_is_deleted(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let (release, hold) = oneshot::channel();
        let requests = fake_server(Some(hold), cx);

        let launch = launch("token", cx);
        cx.run_until_parked();
        cx.executor().advance_clock(KERNEL_CONNECT_TIMEOUT);
        cx.run_until_parked();
        assert!(launch.now_or_never().is_some_and(|result| result.is_err()));
        assert!(release.send(()).is_ok(), "the request is not given up");
        cx.run_until_parked();

        assert_eq!(
            *requests.lock(),
            ["POST /api/kernels", "DELETE /api/kernels/kernel-1"]
        );
    }

    #[gpui::test]
    async fn test_a_list_of_kernels_that_is_too_long_is_refused(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let kernelspecs = serde_json::json!({
            "default": "python3",
            "kernelspecs": {},
        })
        .to_string();
        let padding = " ".repeat(MAX_KERNEL_SPECS_LENGTH);
        server_that_answers(200, &format!("{kernelspecs}{padding}"), cx);
        let server = RemoteServer {
            base_url: "http://jupyter.invalid".to_string(),
            token: "token".to_string(),
        };

        let listed = list_remote_kernelspecs(server, cx.update(|_, cx| cx.http_client()))
            .await
            .expect_err("the answer is too long");

        assert!(format!("{listed:#}").contains("too long"), "{listed:#}");
    }

    #[gpui::test]
    async fn test_a_closed_connection_is_reported(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let messages = futures::stream::iter([
            Err(anyhow::anyhow!("not a message")),
            Ok(Status {
                execution_state: ExecutionState::Idle,
            }
            .into()),
        ]);

        let weak_session = session.downgrade();
        cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                receive_messages(messages, weak_session, cx).await;
            })
        })
        .await;

        session.read_with(cx, |session, _| {
            assert_eq!(session.messages.len(), 1);
            assert_eq!(session.errors.len(), 1, "{:?}", session.errors);
        });
    }

    #[test]
    fn test_only_the_scheme_of_the_address_changes() {
        let address = |base_url: &str, token: &str| {
            channels_address(
                &RemoteServer {
                    base_url: base_url.to_string(),
                    token: token.to_string(),
                },
                "kernel-1",
            )
        };

        assert_eq!(
            address("http://localhost:8888", "token")
                .expect("an address")
                .as_str(),
            "ws://localhost:8888/api/kernels/kernel-1/channels?token=token"
        );
        assert_eq!(
            address("https://http.example/http/", "a&b=c#d e")
                .expect("an address")
                .as_str(),
            "wss://http.example/http/api/kernels/kernel-1/channels?token=a%26b%3Dc%23d+e"
        );
        assert!(address("ftp://jupyter.example", "token").is_err());
    }

    #[test]
    fn test_a_message_and_a_frame_of_a_server_have_one_limit() {
        let limits = server_message_limits();

        assert_eq!(limits.max_message_size, Some(64 * 1024 * 1024));
        assert_eq!(limits.max_frame_size, limits.max_message_size);
    }

    #[test]
    fn test_what_a_server_sent_is_not_logged() {
        let message = |content: serde_json::Value| {
            let error = JupyterMessage::from_value(serde_json::json!({
                "header": {
                    "msg_id": "1",
                    "username": "",
                    "session": "",
                    "date": "2026-01-01T00:00:00Z",
                    "msg_type": "status",
                    "version": "5.3",
                },
                "parent_header": {},
                "metadata": {},
                "content": content,
            }))
            .err()
            .expect("the content is no status");
            describe_unreadable_server_message(
                &anyhow::Error::new(error).context("Failed to create a message"),
            )
        };

        let description = message(serde_json::json!("the user's secret"));

        assert!(!description.contains("secret"), "{description}");
        assert!(description.contains("status"), "{description}");
        assert!(description.contains("Data error"), "{description}");
    }

    #[gpui::test]
    async fn test_a_broken_connection_says_what_broke_it(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let weak_session = session.downgrade();
        let error =
            tungstenite::Error::Capacity(tungstenite::error::CapacityError::MessageTooLong {
                size: 2,
                max_size: 1,
            });
        // Nothing that comes after such an error belongs to a message.
        let status = Status {
            execution_state: ExecutionState::Idle,
        }
        .into();
        let messages = futures::stream::iter([Err(error.into()), Ok(status)]);

        cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                receive_messages(messages, weak_session, cx).await;
            })
        })
        .await;

        session.read_with(cx, |session, _| {
            assert_eq!(session.errors.len(), 1, "{:?}", session.errors);
            assert!(
                session.errors[0].contains("Message too long: 2 > 1"),
                "{:?}",
                session.errors
            );
            assert!(session.messages.is_empty());
        });
    }

    /// A Jupyter server that sends one message to whoever connects. Returns its
    /// address.
    fn server_that_sends(message: tungstenite::Message) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let address = listener.local_addr().expect("an address");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("a client");
            let mut socket = tungstenite::accept(stream).expect("a websocket");
            socket.send(message).ok();
            // Until the client is done with it.
            while socket.read().is_ok() {}
        });
        format!("http://{address}")
    }

    #[gpui::test]
    async fn test_a_large_figure_arrives(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_tokio::init);
        // More than a websocket takes in one piece unless told to.
        let text = "x".repeat(17 * 1024 * 1024);
        let mut message: JupyterMessage = StreamContent::stdout(&text).into();
        message.channel = None;
        let server = RemoteServer {
            base_url: server_that_sends(
                serde_json::to_string(&message)
                    .expect("the message is written")
                    .into(),
            ),
            token: "token".to_string(),
        };

        let stream = connect_to_channels(&server, "kernel-1", &*cx)
            .await
            .expect("the server answers");
        let mut messages = JupyterWebSocket {
            inner: stream,
            protocol_mode: ProtocolMode::Json,
        };
        let received = messages.next().await.expect("something arrives");

        match received.map(|message| message.content) {
            Ok(JupyterMessageContent::StreamContent(content)) => {
                assert_eq!(content.text.len(), text.len())
            }
            Ok(_) => panic!("another message arrives"),
            Err(error) => panic!("{error}"),
        }
    }

    #[gpui::test]
    async fn test_a_frame_that_cannot_be_read_ends_only_its_kernel(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_tokio::init);
        capture_logged_panics();
        // Read as the binary form of a message, it announces more parts than fit
        // into any memory.
        let frame = vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x1f];
        let server = RemoteServer {
            base_url: server_that_sends(tungstenite::Message::Binary(frame.into())),
            token: "token".to_string(),
        };
        let stream = connect_to_channels(&server, "kernel-1", &*cx)
            .await
            .expect("the server answers");
        let (_writer, reader) = JupyterWebSocket {
            inner: stream,
            protocol_mode: ProtocolMode::Json,
        }
        .split();
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let weak_session = session.downgrade();

        cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                receive_messages(reader, weak_session, cx).await;
            })
        })
        .await;

        session.read_with(cx, |session, _| {
            assert_eq!(session.errors.len(), 1, "{:?}", session.errors);
            assert!(
                session.errors[0].contains("given up"),
                "{:?}",
                session.errors
            );
            assert!(session.messages.is_empty());
        });
        assert_a_caught_panic_was_logged("reading from the Jupyter server");
    }
}
