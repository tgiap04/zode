mod native_kernel;
use i18n::{Message, mark, t, tr_message, translate};
use std::{
    cell::RefCell, collections::VecDeque, fmt::Debug, future::Future, panic::AssertUnwindSafe,
    path::PathBuf, process::ExitStatus, rc::Rc, sync::Arc, time::Duration,
};

use futures::{channel::mpsc, future::Shared};
use gpui::{App, AsyncApp, BackgroundExecutor, Entity, Subscription, Task, WeakEntity, Window};
use language::LanguageName;
use log;
pub use native_kernel::*;

mod remote_kernels;
use project::{Fs, Project, ProjectPath, Toolchains, WorktreeId};
use remote::RemoteConnectionOptions;
pub use remote_kernels::*;

mod ssh_kernel;
pub use ssh_kernel::*;

mod wsl_kernel;
pub use wsl_kernel::*;

use std::collections::HashMap;

use anyhow::{Context as _, Result};
use futures::{AsyncBufReadExt as _, AsyncRead, FutureExt, StreamExt, io::BufReader};
use gpui::{AppContext, AsyncWindowContext, Context, FutureExt as _};
use jupyter_protocol::{JupyterKernelspec, JupyterMessageContent, connection_info::ConnectionInfo};
use runtimelib::{
    ClientControlConnection, ClientIoPubConnection, ClientShellConnection, ClientStdinConnection,
    ExecutionState, JupyterMessage, KernelInfoReply,
};
use ui::{Icon, IconName, SharedString};
use util::rel_path::RelPath;

pub(crate) const VENV_DIR_NAMES: &[&str] = &[".venv", "venv", ".env", "env"];

// Build a POSIX shell script that attempts to find and exec the best Python binary to run with the given arguments.
pub(crate) fn build_python_exec_shell_script(
    python_args: &str,
    cd_command: &str,
    env_command: &str,
) -> String {
    let venv_dirs = VENV_DIR_NAMES.join(" ");
    format!(
        "set -e; \
         {cd_command}\
         {env_command}\
         for venv_dir in {venv_dirs}; do \
           if [ -f \"$venv_dir/pyvenv.cfg\" ] || [ -f \"$venv_dir/bin/activate\" ]; then \
             if [ -x \"$venv_dir/bin/python\" ]; then \
               exec \"$venv_dir/bin/python\" {python_args}; \
             elif [ -x \"$venv_dir/bin/python3\" ]; then \
               exec \"$venv_dir/bin/python3\" {python_args}; \
             fi; \
           fi; \
         done; \
         if command -v python3 >/dev/null 2>&1; then \
           exec python3 {python_args}; \
         elif command -v python >/dev/null 2>&1; then \
           exec python {python_args}; \
         else \
           echo 'Error: Python not found in virtual environment or PATH' >&2; \
           exit 127; \
         fi"
    )
}

/// Build a POSIX shell script that outputs the best Python binary.
#[cfg(target_os = "windows")]
pub(crate) fn build_python_discovery_shell_script() -> String {
    let venv_dirs = VENV_DIR_NAMES.join(" ");
    format!(
        "for venv_dir in {venv_dirs}; do \
           if [ -f \"$venv_dir/pyvenv.cfg\" ] || [ -f \"$venv_dir/bin/activate\" ]; then \
             if [ -x \"$venv_dir/bin/python\" ]; then \
               echo \"$venv_dir/bin/python\"; exit 0; \
             elif [ -x \"$venv_dir/bin/python3\" ]; then \
               echo \"$venv_dir/bin/python3\"; exit 0; \
             fi; \
           fi; \
         done; \
         if command -v python3 >/dev/null 2>&1; then \
           echo python3; exit 0; \
         elif command -v python >/dev/null 2>&1; then \
           echo python; exit 0; \
         fi; \
         exit 1"
    )
}

/// How long a kernel that is still alive gets to accept its connections.
pub(crate) const KERNEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a server or a host gets to answer that it stopped a kernel. One that is
/// silent for this long has most likely lost its connection, and whoever waits for
/// the answer, such as a session that shuts down, has nothing to gain from it.
pub(crate) const KERNEL_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Waits for `connect` unless the kernel exits or takes too long first. A refused
/// connection is retried for ever, so a kernel that died before listening would
/// otherwise stay "starting".
pub(crate) async fn connect_unless_exited<T>(
    connect: impl Future<Output = Result<T>>,
    exit: impl Future<Output = std::io::Result<ExitStatus>>,
    timeout: impl Future<Output = ()>,
) -> Result<T> {
    let connect = connect.fuse();
    let exit = exit.fuse();
    let timeout = timeout.fuse();
    futures::pin_mut!(connect, exit, timeout);
    futures::select_biased! {
        connected = connect => connected,
        status = exit => match status {
            Ok(status) => anyhow::bail!(tr_message!("the kernel exited before it was ready ({status})", status)),
            Err(error) => anyhow::bail!(tr_message!("the kernel exited before it was ready: {error}", error)),
        },
        () = timeout => anyhow::bail!(mark("the kernel did not answer in time")),
    }
}

/// Runs `start` to its end even when the caller stops waiting: what was asked of
/// another machine happens there all the same. A result nobody waits for is
/// dropped, and has to clean up after itself then.
pub(crate) async fn finish_even_if_cancelled<T: Send + 'static>(
    executor: &BackgroundExecutor,
    start: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let (result_tx, result_rx) = futures::channel::oneshot::channel();
    executor
        .spawn(async move {
            if result_tx.send(start.await).is_err() {
                log::info!("a kernel launch was cancelled while its kernel was being started");
            }
        })
        .detach();
    result_rx.await?
}

/// A kernel process that is not running yet. It is killed when this is dropped, as
/// when the launch is cancelled, and when Zode quits: quitting leaves the launch
/// where it is, without dropping it.
pub(crate) struct StartingProcess<P: 'static> {
    process: Rc<RefCell<Option<P>>>,
    kill: fn(&mut P),
    _kill_on_quit: Subscription,
}

impl<P> StartingProcess<P> {
    pub(crate) fn new(process: P, kill: fn(&mut P), cx: &AsyncApp) -> Self {
        let process = Rc::new(RefCell::new(Some(process)));
        let kill_on_quit = cx.update(|cx| {
            let process = process.clone();
            cx.on_app_quit(move |_| {
                if let Some(mut process) = process.take() {
                    kill(&mut process);
                }
                async {}
            })
        });
        Self {
            process,
            kill,
            _kill_on_quit: kill_on_quit,
        }
    }

    pub(crate) fn into_running(self) -> Option<P> {
        self.process.take()
    }
}

impl<P> Drop for StartingProcess<P> {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            (self.kill)(&mut process);
        }
    }
}

/// A kernel's connection file, which holds the key that signs its messages.
/// Removed with the kernel, or with a launch that fails.
pub(crate) struct ConnectionFile(PathBuf);

impl ConnectionFile {
    pub(crate) async fn write(
        path: PathBuf,
        connection_info: &ConnectionInfo,
        fs: &dyn Fs,
    ) -> Result<Self> {
        let content = serde_json::to_string(connection_info)?;
        fs.atomic_write(path.clone(), content).await?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for ConnectionFile {
    fn drop(&mut self) {
        // A kernel that ended by itself may have removed it.
        std::fs::remove_file(&self.0).ok();
    }
}

/// What to tell the user when a kernel reports a state in which the process they
/// were talking to is gone. A Jupyter server reports it over a connection that stays
/// open, and may already have put an empty kernel in the old one's place.
pub(crate) fn kernel_stopped_message(state: &ExecutionState) -> Option<Message> {
    match state {
        ExecutionState::Dead | ExecutionState::Restarting | ExecutionState::AutoRestarting => {
            Some(tr_message!(
                "the kernel stopped ({state}), and its variables are lost",
                state = state.as_str()
            ))
        }
        ExecutionState::Unknown
        | ExecutionState::Starting
        | ExecutionState::Busy
        | ExecutionState::Idle
        | ExecutionState::Terminating
        | ExecutionState::Other(_) => None,
    }
}

/// The longest line of a kernel's output that is kept in one piece. Well above the
/// lines of an error message or a traceback, which is what they are kept for. A
/// program that never ends its line would otherwise fill the memory.
const MAX_OUTPUT_LINE_LENGTH: usize = 8 * 1024;

/// Hands on each line of what a process prints, until it closes its output. Text that
/// is not UTF-8 is replaced rather than given up on: a process whose output nobody
/// reads any more stops at its next line once the pipe is full.
pub(crate) async fn read_output_lines(
    output: Option<impl AsyncRead + Unpin>,
    mut handle_line: impl FnMut(String),
) {
    let Some(output) = output else {
        return;
    };
    let mut reader = BufReader::new(output);
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf().await {
            Ok(available) => available,
            Err(error) => {
                log::warn!("reading the output of a kernel: {error}");
                break;
            }
        };
        if available.is_empty() {
            break;
        }
        let room = MAX_OUTPUT_LINE_LENGTH - line.len();
        let available = available.get(..room).unwrap_or(available);
        let line_end = available.iter().position(|byte| *byte == b'\n');
        let content = line_end.map_or(available, |end| &available[..end]);
        line.extend_from_slice(content);
        let consumed = content.len() + usize::from(line_end.is_some());
        reader.consume_unpin(consumed);
        if line_end.is_some() || line.len() == MAX_OUTPUT_LINE_LENGTH {
            handle_line(output_line(&line));
            line.clear();
        }
    }
    if !line.is_empty() {
        handle_line(output_line(&line));
    }
}

fn output_line(line: &[u8]) -> String {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned()
}

/// How long the last lines of a process that has ended may take to arrive. They are
/// in the pipe already, but a child of its own can hold that open for ever.
const LAST_OUTPUT_TIMEOUT: Duration = Duration::from_secs(1);

/// The last lines a kernel printed, to say why it did not start.
#[derive(Clone, Default)]
pub(crate) struct KernelOutputTail(Arc<parking_lot::Mutex<VecDeque<String>>>);

impl KernelOutputTail {
    const MAX_LINES: usize = 30;

    pub(crate) fn push(&self, line: String) {
        let mut lines = self.0.lock();
        if lines.len() == Self::MAX_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// `error`, followed by what the kernel printed.
    pub(crate) fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        let lines = self.0.lock();
        if lines.is_empty() {
            return error;
        }
        let error = Message::of(&error);
        let mut output = String::new();
        for line in lines.iter() {
            output.push('\n');
            output.push_str(line);
        }
        anyhow::anyhow!(Message::new(
            format!("{error}{output}"),
            format!("{error:#}{output}")
        ))
    }

    /// Like `explain`, for a process that has just ended: its last lines may still
    /// be on the way through `reading`.
    pub(crate) async fn explain_exit(
        &self,
        error: anyhow::Error,
        reading: impl Future<Output = ()>,
        executor: &BackgroundExecutor,
    ) -> anyhow::Error {
        if reading
            .with_timeout(LAST_OUTPUT_TIMEOUT, executor)
            .await
            .is_err()
        {
            log::info!("something still holds the output of a kernel that failed to start");
        }
        self.explain(error)
    }
}

/// Reports a kernel that ends by itself, however it ends: no more replies will
/// come. A requested shutdown drops this task before the process ends.
pub(crate) fn watch_kernel_exit<S: KernelSession + 'static>(
    exit: impl Future<Output = std::io::Result<ExitStatus>> + 'static,
    session: WeakEntity<S>,
    cx: &mut AsyncWindowContext,
) -> Task<()> {
    watch_process_exit(mark("kernel process"), exit, session, cx)
}

/// `watch_kernel_exit` for any process the kernel cannot do without.
pub(crate) fn watch_process_exit<S: KernelSession + 'static>(
    process_name: &'static str,
    exit: impl Future<Output = std::io::Result<ExitStatus>> + 'static,
    session: WeakEntity<S>,
    cx: &mut AsyncWindowContext,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let process = Message::from(process_name);
        let error_message = match exit.await {
            Ok(status) => tr_message!("{process} exited ({status})", process, status),
            Err(error) => tr_message!("{process} exited with error: {error}", process, error),
        };
        log::error!("{error_message}");

        // Nothing is left to tell once the session is closed.
        session
            .update(cx, |session, cx| {
                session.kernel_errored(error_message, cx);
                cx.notify();
            })
            .ok();
    })
}

/// How much of a text that a kernel or a server sent is shown or logged where it
/// helps to make sense of a failure, such as a server's reason for a refusal. Enough
/// for a sentence. What comes after that is as likely a whole page, or what the
/// user's code printed.
pub(crate) const MAX_QUOTED_LENGTH: usize = 256;

/// The start of `text`, as much of it as may be shown or logged.
pub(crate) fn quoted(text: &[u8]) -> String {
    let start = text.get(..MAX_QUOTED_LENGTH).unwrap_or(text);
    let mut quoted = String::from_utf8_lossy(start).into_owned();
    if start.len() < text.len() {
        quoted.push('…');
    }
    quoted
}

/// What is wrong with a message, without quoting it: its text can hold what the
/// user's code printed or was asked for, and the log is not the place for that.
pub(crate) fn describe_json_error(error: &serde_json::Error) -> String {
    format!(
        "{:?} error at line {} column {}",
        error.classify(),
        error.line(),
        error.column()
    )
}

pub(crate) fn describe_unreadable_message(
    channel: &str,
    message_type: Option<&str>,
    error: &serde_json::Error,
) -> String {
    format!(
        "kernel: unreadable message on {channel} (type {}): {}",
        quoted(message_type.unwrap_or("unknown").as_bytes()),
        describe_json_error(error)
    )
}

/// Runs `work`, and takes a panic for an error. The libraries below index into what a
/// kernel or a server sent before they check its length, and take it for granted
/// that the other side stays while they greet it. `activity` says what was being
/// done, for whoever reads the error.
pub(crate) async fn contain_panic<T>(activity: &str, work: impl Future<Output = T>) -> Result<T> {
    AssertUnwindSafe(work).catch_unwind().await.map_err(|_| {
        // Without the panic's own words, which can quote what was read.
        log::error!("kernel: a panic was caught while {activity}");
        anyhow::anyhow!(tr_message!(
            "an unexpected failure while {activity}",
            activity
        ))
    })
}

/// The sockets of a client that is connected to a kernel.
pub(crate) struct KernelSockets {
    pub(crate) iopub: ClientIoPubConnection,
    pub(crate) shell: ClientShellConnection,
    pub(crate) control: ClientControlConnection,
    pub(crate) stdin: ClientStdinConnection,
}

impl KernelSockets {
    /// A kernel that ends at the wrong moment of the handshake, or anything else that
    /// listens on one of its ports, fails the connection like a refusal does.
    pub(crate) async fn connect(
        connection_info: &ConnectionInfo,
        session_id: &str,
    ) -> Result<Self> {
        contain_panic(
            "connecting to the kernel",
            Self::connect_each(connection_info, session_id),
        )
        .await?
    }

    async fn connect_each(connection_info: &ConnectionInfo, session_id: &str) -> Result<Self> {
        let iopub = runtimelib::create_client_iopub_connection(connection_info, "", session_id)
            .await
            .context(mark("failed to create iopub connection"))?;
        // A kernel answers a request for input only to the identity that ran the code.
        let peer_identity = runtimelib::peer_identity_for_session(session_id)?;
        let shell = runtimelib::create_client_shell_connection_with_identity(
            connection_info,
            session_id,
            peer_identity.clone(),
        )
        .await
        .context(mark("failed to create shell connection"))?;
        let control = runtimelib::create_client_control_connection(connection_info, session_id)
            .await
            .context(mark("failed to create control connection"))?;
        let stdin = runtimelib::create_client_stdin_connection_with_identity(
            connection_info,
            session_id,
            peer_identity,
        )
        .await
        .context(mark("failed to create stdin connection"))?;
        Ok(Self {
            iopub,
            shell,
            control,
            stdin,
        })
    }
}

/// The tasks hold the session weakly, so that a running kernel does not keep a
/// closed notebook alive. The kernel owns the returned task: dropping it ends the
/// reading and closes the connections.
pub(crate) fn start_kernel_tasks<S: KernelSession + 'static>(
    session: WeakEntity<S>,
    sockets: KernelSockets,
    cx: &mut AsyncWindowContext,
) -> (
    futures::channel::mpsc::Sender<JupyterMessage>,
    futures::channel::mpsc::Sender<JupyterMessage>,
    Task<()>,
) {
    let (mut shell_send, shell_recv) = sockets.shell.split();
    let (mut control_send, control_recv) = sockets.control.split();
    let (mut stdin_send, stdin_recv) = sockets.stdin.split();

    let (request_tx, mut request_rx) = futures::channel::mpsc::channel::<JupyterMessage>(100);
    let (stdin_tx, mut stdin_rx) = futures::channel::mpsc::channel::<JupyterMessage>(100);

    let recv_task = cx.spawn({
        let session = session.clone();
        let mut iopub = sockets.iopub;
        let mut shell = shell_recv;
        let mut control = control_recv;
        let mut stdin = stdin_recv;

        async move |cx| -> anyhow::Result<()> {
            loop {
                let (channel, result) = futures::select! {
                    msg = contain_panic("reading from iopub", iopub.read()).fuse() => ("iopub", msg),
                    msg = contain_panic("reading from shell", shell.read()).fuse() => ("shell", msg),
                    msg = contain_panic("reading from control", control.read()).fuse() => ("control", msg),
                    msg = contain_panic("reading from stdin", stdin.read()).fuse() => ("stdin", msg),
                };
                // A socket that panicked is in no state to be read again.
                match result? {
                    Ok(message) => {
                        let routed = session.update_in(cx, |session, window, cx| {
                            session.route(&message, window, cx);
                        });
                        // Nobody is left to read for.
                        if routed.is_err() {
                            return Ok(());
                        }
                    }
                    // Only this message is lost: the kernel and the channel are fine.
                    Err(runtimelib::RuntimeError::ParseError { msg_type, source }) => {
                        log::warn!(
                            "{}",
                            describe_unreadable_message(channel, Some(&msg_type), &source)
                        );
                    }
                    Err(runtimelib::RuntimeError::SerdeError(source)) => {
                        log::warn!("{}", describe_unreadable_message(channel, None, &source));
                    }
                    Err(err) => {
                        log::warn!("kernel: error reading from {channel}: {err:?}");
                        anyhow::bail!(tr_message!("{channel} recv: {err}", channel, err));
                    }
                }
            }
        }
    });

    let routing_task = cx.background_spawn(async move {
        while let Some(message) = request_rx.next().await {
            match message.content {
                JupyterMessageContent::DebugRequest(_)
                | JupyterMessageContent::InterruptRequest(_)
                | JupyterMessageContent::ShutdownRequest(_) => {
                    control_send.send(message).await?;
                }
                _ => {
                    shell_send.send(message).await?;
                }
            }
        }
        anyhow::Ok(())
    });

    let stdin_routing_task = cx.background_spawn(async move {
        while let Some(message) = stdin_rx.next().await {
            stdin_send.send(message).await?;
        }
        anyhow::Ok(())
    });

    let kernel_tasks = cx.spawn({
        async move |cx| {
            async fn with_name(
                name: &'static str,
                task: Task<Result<()>>,
            ) -> (&'static str, Result<()>) {
                (name, task.await)
            }

            let mut tasks = futures::stream::FuturesUnordered::new();
            tasks.push(with_name("recv task", recv_task));
            tasks.push(with_name("routing task", routing_task));
            tasks.push(with_name("stdin routing task", stdin_routing_task));

            while let Some((name, result)) = tasks.next().await {
                if let Err(err) = result {
                    session
                        .update(cx, |session, cx| {
                            session.kernel_errored(
                                tr_message!(
                                    "handling failed for {name}: {error}",
                                    name,
                                    error = Message::of(&err)
                                ),
                                cx,
                            );
                            cx.notify();
                        })
                        .ok();
                }
            }
        }
    });

    (request_tx, stdin_tx, kernel_tasks)
}

pub trait KernelSession: Sized {
    fn route(&mut self, message: &JupyterMessage, window: &mut Window, cx: &mut Context<Self>);
    fn kernel_errored(&mut self, error_message: Message, cx: &mut Context<Self>);
}

#[derive(Debug, Clone)]
pub struct PythonEnvKernelSpecification {
    pub name: String,
    pub path: PathBuf,
    pub kernelspec: JupyterKernelspec,
    pub has_ipykernel: bool,
    /// Display label for the environment type: "venv", "Conda", "Pyenv", etc.
    pub environment_kind: Option<String>,
}

impl PartialEq for PythonEnvKernelSpecification {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.path == other.path
    }
}

impl Eq for PythonEnvKernelSpecification {}

impl PythonEnvKernelSpecification {
    pub fn as_local_spec(&self) -> LocalKernelSpecification {
        LocalKernelSpecification {
            name: self.name.clone(),
            path: self.path.clone(),
            kernelspec: self.kernelspec.clone(),
        }
    }

    pub fn is_uv(&self) -> bool {
        matches!(
            self.environment_kind.as_deref(),
            Some("uv" | "uv (Workspace)")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelSpecification {
    JupyterServer(RemoteKernelSpecification),
    Jupyter(LocalKernelSpecification),
    PythonEnv(PythonEnvKernelSpecification),
    SshRemote(SshRemoteKernelSpecification),
    WslRemote(WslKernelSpecification),
}

#[derive(Debug, Clone)]
pub struct SshRemoteKernelSpecification {
    pub name: String,
    pub path: SharedString,
    pub kernelspec: JupyterKernelspec,
}

#[derive(Debug, Clone)]
pub struct WslKernelSpecification {
    pub name: String,
    pub kernelspec: JupyterKernelspec,
    pub distro: String,
}

impl PartialEq for SshRemoteKernelSpecification {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kernelspec.argv == other.kernelspec.argv
            && self.path == other.path
            && self.kernelspec.display_name == other.kernelspec.display_name
            && self.kernelspec.language == other.kernelspec.language
            && self.kernelspec.interrupt_mode == other.kernelspec.interrupt_mode
            && self.kernelspec.env == other.kernelspec.env
            && self.kernelspec.metadata == other.kernelspec.metadata
    }
}

impl Eq for SshRemoteKernelSpecification {}

impl PartialEq for WslKernelSpecification {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kernelspec.argv == other.kernelspec.argv
            && self.kernelspec.display_name == other.kernelspec.display_name
            && self.kernelspec.language == other.kernelspec.language
            && self.kernelspec.interrupt_mode == other.kernelspec.interrupt_mode
            && self.kernelspec.env == other.kernelspec.env
            && self.kernelspec.metadata == other.kernelspec.metadata
            && self.distro == other.distro
    }
}

impl Eq for WslKernelSpecification {}

impl KernelSpecification {
    pub fn name(&self) -> SharedString {
        match self {
            Self::Jupyter(spec) => spec.name.clone().into(),
            Self::PythonEnv(spec) => spec.name.clone().into(),
            Self::JupyterServer(spec) => spec.name.clone().into(),
            Self::SshRemote(spec) => spec.name.clone().into(),
            Self::WslRemote(spec) => spec.kernelspec.display_name.clone().into(),
        }
    }

    pub fn type_name(&self) -> SharedString {
        match self {
            Self::Jupyter(_) => "Jupyter".into(),
            Self::PythonEnv(spec) => SharedString::from(
                spec.environment_kind
                    .clone()
                    .unwrap_or_else(|| t("Python Environment").to_string()),
            ),
            Self::JupyterServer(_) => t("Jupyter Server").into(),
            Self::SshRemote(_) => t("SSH Remote").into(),
            Self::WslRemote(_) => t("WSL Remote").into(),
        }
    }

    pub fn path(&self) -> SharedString {
        SharedString::from(match self {
            Self::Jupyter(spec) => spec.path.to_string_lossy().into_owned(),
            Self::PythonEnv(spec) => spec.path.to_string_lossy().into_owned(),
            Self::JupyterServer(spec) => spec.url.to_string(),
            Self::SshRemote(spec) => spec.path.to_string(),
            Self::WslRemote(spec) => spec.distro.clone(),
        })
    }

    pub fn language(&self) -> SharedString {
        SharedString::from(match self {
            Self::Jupyter(spec) => spec.kernelspec.language.clone(),
            Self::PythonEnv(spec) => spec.kernelspec.language.clone(),
            Self::JupyterServer(spec) => spec.kernelspec.language.clone(),
            Self::SshRemote(spec) => spec.kernelspec.language.clone(),
            Self::WslRemote(spec) => spec.kernelspec.language.clone(),
        })
    }

    pub fn has_ipykernel(&self) -> bool {
        match self {
            Self::Jupyter(_) | Self::JupyterServer(_) | Self::SshRemote(_) | Self::WslRemote(_) => {
                true
            }
            Self::PythonEnv(spec) => spec.has_ipykernel,
        }
    }

    pub fn environment_kind_label(&self) -> Option<SharedString> {
        match self {
            Self::PythonEnv(spec) => spec
                .environment_kind
                .as_ref()
                .map(|kind| SharedString::from(kind.clone())),
            Self::Jupyter(_) => Some("Jupyter".into()),
            Self::JupyterServer(_) => Some(t("Jupyter Server").into()),
            Self::SshRemote(_) => Some(t("SSH Remote").into()),
            Self::WslRemote(_) => Some(t("WSL Remote").into()),
        }
    }

    pub fn icon(&self, cx: &App) -> Icon {
        let lang_name = match self {
            Self::Jupyter(spec) => spec.kernelspec.language.clone(),
            Self::PythonEnv(spec) => spec.kernelspec.language.clone(),
            Self::JupyterServer(spec) => spec.kernelspec.language.clone(),
            Self::SshRemote(spec) => spec.kernelspec.language.clone(),
            Self::WslRemote(spec) => spec.kernelspec.language.clone(),
        };

        file_icons::FileIcons::get(cx)
            .get_icon_for_type(&lang_name.to_lowercase(), cx)
            .map(Icon::from_path)
            .unwrap_or(Icon::new(IconName::ReplNeutral))
    }
}

fn extract_environment_kind(toolchain_json: &serde_json::Value) -> Option<String> {
    let kind_str = toolchain_json.get("kind")?.as_str()?;
    let label = match kind_str {
        "Conda" => "Conda",
        "Pixi" => "pixi",
        "Homebrew" => "Homebrew",
        "Pyenv" => "global (Pyenv)",
        "GlobalPaths" => "global",
        "PyenvVirtualEnv" => "Pyenv",
        "Pipenv" => "Pipenv",
        "Poetry" => "Poetry",
        "MacPythonOrg" => "global (Python.org)",
        "MacCommandLineTools" => "global (Command Line Tools for Xcode)",
        "LinuxGlobal" => "global",
        "MacXCode" => "global (Xcode)",
        "Venv" => "venv",
        "VirtualEnv" => "virtualenv",
        "VirtualEnvWrapper" => "virtualenvwrapper",
        "WindowsStore" => "global (Windows Store)",
        "WindowsRegistry" => "global (Windows Registry)",
        "Uv" => "uv",
        "UvWorkspace" => "uv (Workspace)",
        _ => kind_str,
    };
    Some(label.to_string())
}

pub fn python_env_kernel_specifications(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    cx: &mut App,
) -> impl Future<Output = Result<Vec<KernelSpecification>>> + use<> {
    let python_language = LanguageName::new_static("Python");
    let is_remote = project.read(cx).is_remote();
    let wsl_distro = project
        .read(cx)
        .remote_connection_options(cx)
        .and_then(|opts| {
            if let RemoteConnectionOptions::Wsl(wsl) = opts {
                Some(wsl.distro_name)
            } else {
                None
            }
        });

    let toolchains = project.read(cx).available_toolchains(
        ProjectPath {
            worktree_id,
            path: RelPath::empty().into(),
        },
        python_language,
        cx,
    );
    #[allow(unused)]
    let worktree_root_path: Option<std::sync::Arc<std::path::Path>> = project
        .read(cx)
        .worktree_for_id(worktree_id, cx)
        .map(|w| w.read(cx).abs_path());

    let background_executor = cx.background_executor().clone();

    async move {
        let (toolchains, user_toolchains) = if let Some(Toolchains {
            toolchains,
            root_path: _,
            user_toolchains,
        }) = toolchains.await
        {
            (toolchains, user_toolchains)
        } else {
            return Ok(Vec::new());
        };

        let kernelspecs = user_toolchains
            .into_values()
            .flatten()
            .chain(toolchains.toolchains)
            .map(|toolchain| {
                let wsl_distro = wsl_distro.clone();
                background_executor.spawn(async move {
                    // For remote projects, we assume python is available assuming toolchain is reported.
                    // We can skip the `ipykernel` check or run it remotely.
                    // For MVP, lets trust the toolchain existence or do the check if it's cheap.
                    // `new_smol_command` runs locally. We need to run remotely if `is_remote`.

                    if is_remote {
                        let default_kernelspec = JupyterKernelspec {
                            argv: vec![
                                toolchain.path.to_string(),
                                "-m".to_string(),
                                "ipykernel_launcher".to_string(),
                                "-f".to_string(),
                                "{connection_file}".to_string(),
                            ],
                            display_name: toolchain.name.to_string(),
                            language: "python".to_string(),
                            interrupt_mode: None,
                            metadata: None,
                            env: None,
                        };

                        if let Some(distro) = wsl_distro {
                            log::debug!(
                                "python_env_kernel_specifications: returning WslRemote for toolchain {}",
                                toolchain.name
                            );
                            return Some(KernelSpecification::WslRemote(WslKernelSpecification {
                                name: toolchain.name.to_string(),
                                kernelspec: default_kernelspec,
                                distro,
                            }));
                        }

                        log::debug!(
                            "python_env_kernel_specifications: returning SshRemote for toolchain {}",
                            toolchain.name
                        );
                        return Some(KernelSpecification::SshRemote(
                            SshRemoteKernelSpecification {
                                name: format!("Remote {}", toolchain.name),
                                path: toolchain.path.clone(),
                                kernelspec: default_kernelspec,
                            },
                        ));
                    }

                    let python_path = toolchain.path.to_string();
                    let environment_kind = extract_environment_kind(&toolchain.as_json);

                    let has_ipykernel = util::command::new_command(&python_path)
                        .args(&["-c", "import ipykernel"])
                        .output()
                        .await
                        .map(|output| output.status.success())
                        .unwrap_or(false);

                    let mut env = HashMap::new();
                    if let Some(python_bin_dir) = PathBuf::from(&python_path).parent() {
                        if let Some(path_var) = std::env::var_os("PATH") {
                            let mut paths = std::env::split_paths(&path_var).collect::<Vec<_>>();
                            paths.insert(0, python_bin_dir.to_path_buf());
                            if let Ok(new_path) = std::env::join_paths(paths) {
                                env.insert("PATH".to_string(), new_path.to_string_lossy().to_string());
                            }
                        }

                        if let Some(venv_root) = python_bin_dir.parent() {
                            env.insert("VIRTUAL_ENV".to_string(), venv_root.to_string_lossy().to_string());
                        }
                    }

                    log::info!("Preparing Python kernel for toolchain: {}", toolchain.name);
                    log::info!("Python path: {}", python_path);
                    if let Some(path) = env.get("PATH") {
                         log::info!("Kernel PATH: {}", path);
                    } else {
                         log::info!("Kernel PATH not set in env");
                    }
                    if let Some(venv) = env.get("VIRTUAL_ENV") {
                         log::info!("Kernel VIRTUAL_ENV: {}", venv);
                    }

                    let kernelspec = JupyterKernelspec {
                        argv: vec![
                            python_path.clone(),
                            "-m".to_string(),
                            "ipykernel_launcher".to_string(),
                            "-f".to_string(),
                            "{connection_file}".to_string(),
                        ],
                        display_name: toolchain.name.to_string(),
                        language: "python".to_string(),
                        interrupt_mode: None,
                        metadata: None,
                        env: Some(env),
                    };

                    Some(KernelSpecification::PythonEnv(PythonEnvKernelSpecification {
                        name: toolchain.name.to_string(),
                        path: PathBuf::from(&python_path),
                        kernelspec,
                        has_ipykernel,
                        environment_kind,
                    }))
                })
            });

        #[allow(unused_mut)]
        let mut kernel_specs: Vec<KernelSpecification> = futures::stream::iter(kernelspecs)
            .buffer_unordered(4)
            .filter_map(|x| async move { x })
            .collect::<Vec<_>>()
            .await;

        #[cfg(target_os = "windows")]
        if kernel_specs.is_empty() && !is_remote {
            if let Some(root_path) = worktree_root_path {
                let root_path_str: std::borrow::Cow<str> = root_path.to_string_lossy();
                let (distro, internal_path) =
                    if let Some(path_without_prefix) = root_path_str.strip_prefix(r"\\wsl$\") {
                        if let Some((distro, path)) = path_without_prefix.split_once('\\') {
                            let replaced_path: String = path.replace('\\', "/");
                            (Some(distro), Some(format!("/{}", replaced_path)))
                        } else {
                            (Some(path_without_prefix), Some("/".to_string()))
                        }
                    } else if let Some(path_without_prefix) =
                        root_path_str.strip_prefix(r"\\wsl.localhost\")
                    {
                        if let Some((distro, path)) = path_without_prefix.split_once('\\') {
                            let replaced_path: String = path.replace('\\', "/");
                            (Some(distro), Some(format!("/{}", replaced_path)))
                        } else {
                            (Some(path_without_prefix), Some("/".to_string()))
                        }
                    } else {
                        (None, None)
                    };

                if let (Some(distro), Some(internal_path)) = (distro, internal_path) {
                    let discovery_script = build_python_discovery_shell_script();
                    let script = format!(
                        "cd {} && {}",
                        shlex::try_quote(&internal_path)
                            .unwrap_or(std::borrow::Cow::Borrowed(&internal_path)),
                        discovery_script
                    );
                    let output = util::command::new_command("wsl")
                        .arg("-d")
                        .arg(distro)
                        .arg("bash")
                        .arg("-l")
                        .arg("-c")
                        .arg(&script)
                        .output()
                        .await;

                    if let Ok(output) = output {
                        if output.status.success() {
                            let python_cmd =
                                String::from_utf8_lossy(&output.stdout).trim().to_string();
                            let (python_path, display_suffix) = if python_cmd.contains('/') {
                                let venv_name = python_cmd.split('/').next().unwrap_or("venv");
                                (
                                    format!("{}/{}", internal_path, python_cmd),
                                    format!("({})", venv_name),
                                )
                            } else {
                                (python_cmd, "(System)".to_string())
                            };

                            let display_name = format!("WSL: {} {}", distro, display_suffix);
                            let default_kernelspec = JupyterKernelspec {
                                argv: vec![
                                    python_path,
                                    "-m".to_string(),
                                    "ipykernel_launcher".to_string(),
                                    "-f".to_string(),
                                    "{connection_file}".to_string(),
                                ],
                                display_name: display_name.clone(),
                                language: "python".to_string(),
                                interrupt_mode: None,
                                metadata: None,
                                env: None,
                            };

                            kernel_specs.push(KernelSpecification::WslRemote(
                                WslKernelSpecification {
                                    name: display_name,
                                    kernelspec: default_kernelspec,
                                    distro: distro.to_string(),
                                },
                            ));
                        }
                    }
                }
            }
        }

        anyhow::Ok(kernel_specs)
    }
}

pub trait RunningKernel: Send + Debug {
    fn request_tx(&self) -> mpsc::Sender<JupyterMessage>;
    fn stdin_tx(&self) -> mpsc::Sender<JupyterMessage>;
    fn working_directory(&self) -> &PathBuf;
    fn execution_state(&self) -> &ExecutionState;
    fn set_execution_state(&mut self, state: ExecutionState);
    fn kernel_info(&self) -> Option<&KernelInfoReply>;
    fn set_kernel_info(&mut self, info: KernelInfoReply);
    /// Stops the kernel, and resolves once it is known to be stopped.
    fn force_shutdown(&mut self, cx: &mut App) -> Task<anyhow::Result<()>>;
    /// Stops the kernel when Zode quits. The task is what quitting has to wait for
    /// so that the stop is not lost with the process.
    fn kill(&mut self) -> Task<()>;
}

#[derive(Debug, Clone)]
pub enum KernelStatus {
    Idle,
    Busy,
    Starting,
    Error,
    ShuttingDown,
    Shutdown,
    Restarting,
}

impl KernelStatus {
    pub fn is_connected(&self) -> bool {
        matches!(self, KernelStatus::Idle | KernelStatus::Busy)
    }
}

impl KernelStatus {
    /// The name in English, which is also what telemetry is told.
    fn name(&self) -> &'static str {
        match self {
            KernelStatus::Idle => mark("Idle"),
            KernelStatus::Busy => mark("Busy"),
            KernelStatus::Starting => mark("Starting"),
            KernelStatus::Error => mark("Error"),
            KernelStatus::ShuttingDown => mark("Shutting Down"),
            KernelStatus::Shutdown => mark("Shutdown"),
            KernelStatus::Restarting => mark("Restarting"),
        }
    }

    pub fn shown(&self) -> &'static str {
        translate(self.name())
    }
}

impl ToString for KernelStatus {
    fn to_string(&self) -> String {
        self.name().to_string()
    }
}

#[derive(Debug)]
pub enum Kernel {
    RunningKernel(Box<dyn RunningKernel>),
    StartingKernel(Shared<Task<()>>),
    ErroredLaunch(Message),
    ShuttingDown,
    Shutdown,
    Restarting,
}

impl From<&Kernel> for KernelStatus {
    fn from(kernel: &Kernel) -> Self {
        match kernel {
            Kernel::RunningKernel(kernel) => match kernel.execution_state() {
                ExecutionState::Idle => KernelStatus::Idle,
                ExecutionState::Busy => KernelStatus::Busy,
                ExecutionState::Unknown => KernelStatus::Error,
                ExecutionState::Starting => KernelStatus::Starting,
                ExecutionState::Restarting => KernelStatus::Restarting,
                ExecutionState::Terminating => KernelStatus::ShuttingDown,
                ExecutionState::AutoRestarting => KernelStatus::Restarting,
                ExecutionState::Dead => KernelStatus::Error,
                ExecutionState::Other(_) => KernelStatus::Error,
            },
            Kernel::StartingKernel(_) => KernelStatus::Starting,
            Kernel::ErroredLaunch(_) => KernelStatus::Error,
            Kernel::ShuttingDown => KernelStatus::ShuttingDown,
            Kernel::Shutdown => KernelStatus::Shutdown,
            Kernel::Restarting => KernelStatus::Restarting,
        }
    }
}

impl Kernel {
    pub fn status(&self) -> KernelStatus {
        self.into()
    }

    pub fn set_execution_state(&mut self, status: &ExecutionState) {
        if let Kernel::RunningKernel(running_kernel) = self {
            running_kernel.set_execution_state(status.clone());
        }
    }

    pub fn set_kernel_info(&mut self, kernel_info: &KernelInfoReply) {
        if let Kernel::RunningKernel(running_kernel) = self {
            running_kernel.set_kernel_info(kernel_info.clone());
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        match self {
            Kernel::Restarting | Kernel::ShuttingDown => true,
            Kernel::RunningKernel(_)
            | Kernel::StartingKernel(_)
            | Kernel::ErroredLaunch(_)
            | Kernel::Shutdown => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    use jupyter_protocol::connection_info::Transport;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// zeromq runs its connection attempts on a process-wide dispatcher, which
    /// must outlive any one test's executor.
    pub(crate) struct ThreadDispatcher;

    impl async_dispatcher::Dispatcher for ThreadDispatcher {
        fn dispatch(&self, runnable: async_dispatcher::Runnable) {
            std::thread::spawn(move || runnable.run());
        }

        // The test executor's clock would not move for zeromq.
        #[allow(clippy::disallowed_methods)]
        fn dispatch_after(&self, duration: Duration, runnable: async_dispatcher::Runnable) {
            std::thread::spawn(move || {
                std::thread::sleep(duration);
                runnable.run()
            });
        }
    }

    /// How long a test waits, in real time, for what a real process or socket does.
    /// Far more than any of them needs on a machine that is busy with other tests:
    /// a test that passes never waits it out.
    pub(crate) const REAL_TIME_LIMIT: Duration = Duration::from_secs(60);

    /// Waits for something a real process does, in real time.
    #[cfg(unix)]
    #[allow(clippy::disallowed_methods)]
    pub(crate) async fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let interval = Duration::from_millis(10);
        for _ in 0..REAL_TIME_LIMIT.as_millis() / interval.as_millis() {
            if done() {
                return true;
            }
            smol::Timer::after(interval).await;
        }
        false
    }

    // Answers at once, so blocking the test on it does no harm.
    #[cfg(unix)]
    #[allow(clippy::disallowed_methods)]
    pub(crate) fn is_running(process_id: u32) -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", &process_id.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("/bin/kill is needed to see whether a process runs")
            .success()
    }

    /// The errors logged in this test binary that speak of a panic.
    struct PanicLog(parking_lot::Mutex<Vec<String>>);

    impl log::Log for PanicLog {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            let line = record.args().to_string();
            if line.contains("panic") {
                self.0.lock().push(line);
            }
        }

        fn flush(&self) {}
    }

    static PANIC_LOG: PanicLog = PanicLog(parking_lot::Mutex::new(Vec::new()));

    /// Call before what is expected to log. The tests of this crate install no
    /// other logger.
    pub(crate) fn capture_logged_panics() {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            log::set_logger(&PANIC_LOG).expect("no other logger is installed");
            log::set_max_level(log::LevelFilter::Error);
        });
    }

    /// The whole line is compared, so nothing of what was read can be in it.
    pub(crate) fn assert_a_caught_panic_was_logged(activity: &str) {
        let expected = format!("kernel: a panic was caught while {activity}");
        let logged = PANIC_LOG.0.lock();
        assert!(
            logged.contains(&expected),
            "{expected:?} is not in {logged:?}"
        );
    }

    /// Counts how often it was told to stop.
    #[derive(Debug)]
    pub(crate) struct FakeKernel {
        pub(crate) stops: Arc<AtomicUsize>,
        pub(crate) request_tx: mpsc::Sender<JupyterMessage>,
        pub(crate) working_directory: PathBuf,
        pub(crate) execution_state: ExecutionState,
    }

    impl RunningKernel for FakeKernel {
        fn request_tx(&self) -> mpsc::Sender<JupyterMessage> {
            self.request_tx.clone()
        }

        fn stdin_tx(&self) -> mpsc::Sender<JupyterMessage> {
            self.request_tx.clone()
        }

        fn working_directory(&self) -> &PathBuf {
            &self.working_directory
        }

        fn execution_state(&self) -> &ExecutionState {
            &self.execution_state
        }

        fn set_execution_state(&mut self, state: ExecutionState) {
            self.execution_state = state;
        }

        fn kernel_info(&self) -> Option<&KernelInfoReply> {
            None
        }

        fn set_kernel_info(&mut self, _info: KernelInfoReply) {}

        fn force_shutdown(&mut self, _cx: &mut App) -> Task<anyhow::Result<()>> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Task::ready(Ok(()))
        }

        fn kill(&mut self) -> Task<()> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Task::ready(())
        }
    }

    pub(crate) fn connection_info(ports: [u16; 5]) -> ConnectionInfo {
        ConnectionInfo {
            transport: Transport::TCP,
            ip: "127.0.0.1".to_string(),
            stdin_port: ports[0],
            control_port: ports[1],
            hb_port: ports[2],
            shell_port: ports[3],
            iopub_port: ports[4],
            signature_scheme: "hmac-sha256".to_string(),
            key: "key".to_string(),
            kernel_name: None,
        }
    }

    /// The sockets of a kernel. Another test can take a port between the look for a
    /// free one and its use, so this starts over with other ports then.
    pub(crate) async fn bind_kernel_sockets(
        session_id: &str,
    ) -> (
        ConnectionInfo,
        runtimelib::KernelIoPubConnection,
        runtimelib::KernelShellConnection,
        runtimelib::KernelControlConnection,
        runtimelib::KernelStdinConnection,
    ) {
        for _ in 0..20 {
            let ports = runtimelib::peek_ports([127, 0, 0, 1].into(), 5)
                .await
                .expect("free ports");
            let info = connection_info(ports.try_into().expect("five ports"));
            let bound = futures::try_join!(
                runtimelib::create_kernel_iopub_connection(&info, session_id),
                runtimelib::create_kernel_shell_connection(&info, session_id),
                runtimelib::create_kernel_control_connection(&info, session_id),
                runtimelib::create_kernel_stdin_connection(&info, session_id),
            );
            if let Ok((iopub, shell, control, stdin)) = bound {
                return (info, iopub, shell, control, stdin);
            }
        }
        panic!("no five ports stayed free");
    }

    #[derive(Default)]
    pub(crate) struct Listener {
        pub(crate) messages: Vec<JupyterMessage>,
        pub(crate) errors: Vec<String>,
    }

    impl KernelSession for Listener {
        fn route(&mut self, message: &JupyterMessage, _: &mut Window, cx: &mut Context<Self>) {
            self.messages.push(message.clone());
            cx.notify();
        }

        fn kernel_errored(&mut self, error_message: Message, _: &mut Context<Self>) {
            self.errors.push(error_message.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        Listener, REAL_TIME_LIMIT, ThreadDispatcher, assert_a_caught_panic_was_logged,
        bind_kernel_sockets, capture_logged_panics, connection_info,
    };
    use super::*;

    use gpui::TestAppContext;
    use gpui::{Entity, VisualTestContext};
    use jupyter_protocol::{KernelInfoRequest, Status};
    use project::RealFs;
    use std::io::{Read as _, Write as _};

    #[gpui::test]
    async fn test_a_kernel_that_never_answers_runs_out_of_time(cx: &mut TestAppContext) {
        let executor = cx.executor();
        let mut connecting = Box::pin(connect_unless_exited(
            futures::future::pending::<Result<()>>(),
            futures::future::pending(),
            executor.timer(KERNEL_CONNECT_TIMEOUT),
        ));

        executor.advance_clock(KERNEL_CONNECT_TIMEOUT - Duration::from_secs(1));
        assert!((&mut connecting).now_or_never().is_none());

        executor.advance_clock(Duration::from_secs(1));
        let error = (&mut connecting)
            .now_or_never()
            .expect("the time is up")
            .expect_err("nothing was connected");
        assert_eq!(error.to_string(), "the kernel did not answer in time");
    }

    #[gpui::test]
    async fn test_a_connection_file_goes_with_its_launch(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let fs = RealFs::new(None, cx.executor());
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("kernel.json");

        let file = ConnectionFile::write(path.clone(), &connection_info([1, 2, 3, 4, 5]), &fs)
            .await
            .expect("the file is written");
        assert!(path.exists());
        drop(file);

        assert!(!path.exists(), "the file is still there");
    }

    /// The kernel here is a set of sockets in this process.
    #[gpui::test]
    async fn test_an_unreadable_message_does_not_end_the_kernel(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let session_id = "session";
        let (connection_info, _kernel_iopub, mut kernel_shell, _kernel_control, _kernel_stdin) =
            bind_kernel_sockets(session_id).await;

        let identity = runtimelib::peer_identity_for_session(session_id).expect("an identity");
        let iopub = runtimelib::create_client_iopub_connection(&connection_info, "", session_id)
            .await
            .expect("iopub connects");
        let shell = runtimelib::create_client_shell_connection_with_identity(
            &connection_info,
            session_id,
            identity.clone(),
        )
        .await
        .expect("shell connects");
        let control = runtimelib::create_client_control_connection(&connection_info, session_id)
            .await
            .expect("control connects");
        let stdin = runtimelib::create_client_stdin_connection_with_identity(
            &connection_info,
            session_id,
            identity,
        )
        .await
        .expect("stdin connects");

        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let weak_session = session.downgrade();
        let (mut request_tx, _stdin_tx, _kernel_tasks) = cx
            .update(|window, cx| {
                window.spawn(cx, async move |cx| {
                    start_kernel_tasks(
                        weak_session,
                        KernelSockets {
                            iopub,
                            shell,
                            control,
                            stdin,
                        },
                        cx,
                    )
                })
            })
            .await;

        let status = || -> JupyterMessage {
            Status {
                execution_state: ExecutionState::Idle,
            }
            .into()
        };
        // A status has none of what display data must have.
        let mut unreadable = status();
        unreadable.header.msg_type = "display_data".to_string();

        let mut arrivals = cx.notifications(&session);
        request_tx
            .try_send(KernelInfoRequest {}.into())
            .expect("the request is sent");
        let request = kernel_shell.read().await.expect("the request arrives");
        for mut reply in [unreadable, status()] {
            reply.zmq_identities = request.zmq_identities.clone();
            kernel_shell.send(reply).await.expect("the reply is sent");
        }
        arrivals.next().await;

        session.read_with(cx, |session, _| {
            assert!(session.errors.is_empty(), "{:?}", session.errors);
            assert_eq!(session.messages.len(), 1, "the next message arrives");
        });
    }

    /// One frame of a ZeroMQ message: whether more follow, and its content.
    fn frame(more: bool, content: &[u8]) -> Vec<u8> {
        let mut frame = vec![u8::from(more), content.len() as u8];
        frame.extend(content);
        frame
    }

    /// The status of a kernel that has nothing to do, as it goes over the wire.
    fn idle_status() -> Vec<u8> {
        let header = br#"{"msg_id":"1","username":"","session":"","date":"2026-01-01T00:00:00Z","msg_type":"status","version":"5.3"}"#;
        let content = br#"{"execution_state":"idle"}"#;
        // Of the parts below, with the key of `connection_info`.
        let signature = b"e005f6462e570f248bc2173180b438317af5afa1c34c13ca2f1ad868941af456";
        let mut message = frame(true, b"<IDS|MSG>");
        message.extend(frame(true, signature));
        message.extend(frame(true, header));
        message.extend(frame(true, b"{}"));
        message.extend(frame(true, b"{}"));
        message.extend(frame(false, content));
        message
    }

    /// A socket that speaks for itself, to send what no library would. It exchanges
    /// greetings with the one client it accepts, and goes on as `after_greeting` says.
    /// Returns its port.
    fn raw_peer(
        after_greeting: impl FnOnce(std::net::TcpStream) -> std::io::Result<()> + Send + 'static,
    ) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        std::thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            let mut greeting = [0; 64];
            greeting[0] = 0xff;
            greeting[9] = 0x7f;
            greeting[10] = 3;
            greeting[12..16].copy_from_slice(b"NULL");
            stream.write_all(&greeting)?;
            stream.read_exact(&mut greeting)?;
            after_greeting(stream)
        });
        port
    }

    /// Says that the handshake is done, as a kernel's output socket does.
    fn send_ready(stream: &mut std::net::TcpStream) -> std::io::Result<()> {
        let mut ready = b"\x05READY\x0bSocket-Type".to_vec();
        ready.extend(3u32.to_be_bytes());
        ready.extend(b"PUB");
        stream.write_all(&[4, ready.len() as u8])?;
        stream.write_all(&ready)
    }

    /// A kernel's output socket as a `raw_peer`. Each `send` is written to the client
    /// as it is. The receiver is told when the client has closed the connection.
    fn raw_iopub() -> (
        u16,
        std::sync::mpsc::Sender<Vec<u8>>,
        futures::channel::oneshot::Receiver<()>,
    ) {
        let (send_tx, send_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (closed_tx, closed_rx) = futures::channel::oneshot::channel();
        let port = raw_peer(move |mut stream| {
            send_ready(&mut stream)?;

            let mut output = stream.try_clone()?;
            std::thread::spawn(move || {
                while let Ok(bytes) = send_rx.recv() {
                    if output.write_all(&bytes).is_err() {
                        break;
                    }
                }
            });
            std::io::copy(&mut stream, &mut std::io::sink()).ok();
            closed_tx.send(()).ok();
            Ok(())
        });
        (port, send_tx, closed_rx)
    }

    #[gpui::test]
    async fn test_a_handshake_that_goes_wrong_is_a_failed_connection(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        capture_logged_panics();
        let sends_an_empty_command = raw_peer(|mut stream| {
            stream.write_all(&[4, 0])?;
            std::io::copy(&mut stream, &mut std::io::sink())?;
            Ok(())
        });

        let connected =
            KernelSockets::connect(&connection_info([sends_an_empty_command; 5]), "session").await;

        assert!(connected.is_err(), "the client is connected");
        assert_a_caught_panic_was_logged("connecting to the kernel");
    }

    #[gpui::test]
    async fn test_a_kernel_that_closes_its_output_socket_does_not_take_the_client_with_it(
        cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        // Its side of the handshake is never read, so the client's next write fails
        // and the library panics, unless the client writes before it learns that the
        // peer is gone. Then it goes on to the other sockets, which have to be there:
        // the library tries a refused connection again for ever.
        let (mut connection_info, _iopub, _shell, _control, _stdin) =
            bind_kernel_sockets("session").await;
        connection_info.iopub_port = raw_peer(|mut stream| send_ready(&mut stream));

        let has_returned = happens(KernelSockets::connect(&connection_info, "session")).await;

        assert!(has_returned, "the client still waits for the kernel");
    }

    /// Starts the tasks of a kernel that sends its output as `raw_iopub` does.
    async fn kernel_with_a_raw_iopub(
        session: &Entity<Listener>,
        cx: &mut VisualTestContext,
    ) -> (
        std::sync::mpsc::Sender<Vec<u8>>,
        futures::channel::oneshot::Receiver<()>,
        Task<()>,
        impl Sized + use<>,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let (mut connection_info, _iopub, shell, control, stdin) =
            bind_kernel_sockets("session").await;
        let (port, output_tx, closed_rx) = raw_iopub();
        connection_info.iopub_port = port;
        let sockets = KernelSockets::connect(&connection_info, "session")
            .await
            .expect("the client connects");
        let weak_session = session.downgrade();
        let (request_tx, stdin_tx, kernel_tasks) = cx
            .update(|window, cx| {
                window.spawn(cx, async move |cx| {
                    start_kernel_tasks(weak_session, sockets, cx)
                })
            })
            .await;
        let rest = (request_tx, stdin_tx, shell, control, stdin);
        (output_tx, closed_rx, kernel_tasks, rest)
    }

    /// Waits for `event` in real time, for as long as a loopback connection could
    /// possibly need.
    #[allow(clippy::disallowed_methods)]
    async fn happens(event: impl Future) -> bool {
        let limit = async {
            smol::Timer::after(REAL_TIME_LIMIT).await;
        }
        .fuse();
        let event = event.fuse();
        futures::pin_mut!(event, limit);
        futures::select_biased! {
            _ = event => true,
            _ = limit => false,
        }
    }

    #[gpui::test]
    async fn test_a_malformed_message_ends_only_its_kernel(cx: &mut TestAppContext) {
        capture_logged_panics();
        let delimiter = b"<IDS|MSG>";
        let mut too_few_parts = frame(true, delimiter);
        too_few_parts.extend(frame(true, b"00"));
        too_few_parts.extend(frame(false, b"{}"));
        let mut impossible_length = vec![2];
        impossible_length.extend((1u64 << 63).to_be_bytes());
        impossible_length.push(b'x');

        for (name, message) in [
            ("nothing after the delimiter", frame(false, delimiter)),
            ("too few parts", too_few_parts),
            ("a frame of 2^63 bytes", impossible_length),
        ] {
            let mut cx = cx.new_app();
            let cx = cx.add_empty_window();
            let session = cx.new(|_| Listener::default());
            let (output_tx, closed_rx, _kernel_tasks, _rest) =
                kernel_with_a_raw_iopub(&session, cx).await;

            output_tx.send(message).expect("the kernel is connected");
            assert!(happens(closed_rx).await, "{name}: nothing more is read");
            cx.run_until_parked();

            session.read_with(cx, |session, _| {
                assert_eq!(session.errors.len(), 1, "{name}: {:?}", session.errors);
            });
        }
        assert_a_caught_panic_was_logged("reading from iopub");
    }

    #[gpui::test]
    async fn test_a_kernel_that_goes_away_is_not_read_any_more(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let (output_tx, closed_rx, kernel_tasks, _rest) =
            kernel_with_a_raw_iopub(&session, cx).await;

        drop(kernel_tasks);
        cx.run_until_parked();
        // The library lets go of a connection only once something happens on it.
        output_tx
            .send(idle_status())
            .expect("the kernel is connected");

        assert!(happens(closed_rx).await, "the connection is still open");
        cx.run_until_parked();
        session.read_with(cx, |session, _| assert!(session.messages.is_empty()));
    }

    #[gpui::test]
    async fn test_nothing_is_read_for_a_session_that_is_gone(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let (output_tx, closed_rx, _kernel_tasks, _rest) =
            kernel_with_a_raw_iopub(&session, cx).await;
        drop(session);
        cx.update(|_, _| {});

        output_tx
            .send(idle_status())
            .expect("the kernel is connected");

        assert!(happens(closed_rx).await, "the connection is still open");
    }

    #[test]
    fn test_what_a_kernel_sent_is_not_logged() {
        let source = serde_json::from_str::<u32>("\"the user's secret\"")
            .expect_err("a string is not a number");
        for message_type in [Some("display_data"), None] {
            let description = describe_unreadable_message("iopub", message_type, &source);
            assert!(!description.contains("secret"), "{description}");
            assert!(description.contains("iopub"), "{description}");
            assert!(description.contains("line 1 column 19"), "{description}");
        }

        // The type of a message is the kernel's to choose, at any length.
        let message_type = format!("display_data{}the user's secret", "x".repeat(64 * 1024));
        let description = describe_unreadable_message("iopub", Some(&message_type), &source);
        assert!(description.contains("display_data"), "{description}");
        assert!(!description.contains("secret"), "the whole type is logged");
        assert!(description.len() < 2 * MAX_QUOTED_LENGTH);
    }
}
