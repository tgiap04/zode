use super::{
    KERNEL_CONNECT_TIMEOUT, KERNEL_STOP_TIMEOUT, KernelOutputTail, KernelSession, KernelSockets,
    RunningKernel, SshRemoteKernelSpecification, StartingProcess, connect_unless_exited,
    finish_even_if_cancelled, read_output_lines, start_kernel_tasks, watch_process_exit,
};
use anyhow::{Context as _, Result};
use client::{AnyProtoClient, proto};
use i18n::{Message, mark, tr_message};

use futures::{
    FutureExt as _,
    channel::mpsc::{self},
    future::{Fuse, LocalBoxFuture},
};
use gpui::{
    App, AppContext as _, AsyncApp, AsyncWindowContext, BackgroundExecutor, Entity, FutureExt as _,
    Task, WeakEntity, Window,
};
use jupyter_protocol::connection_info::ConnectionInfo;
use project::Project;
use runtimelib::{ExecutionState, JupyterMessage, KernelInfoReply};
use std::{cell::RefCell, path::PathBuf, process::ExitStatus, time::Duration};
use util::{ResultExt, command::Stdio};

/// How long to wait before asking a kernel again that did not answer. The tunnel is
/// up long before a kernel that has to load Python, and refuses for it until then.
const TUNNEL_RETRY_INTERVAL: Duration = Duration::from_millis(200);

/// A kernel process on the project's host. Nothing there ends it once nobody
/// needs it, so dropping this asks the host to stop it.
struct HostKernel {
    client: AnyProtoClient,
    project_id: u64,
    kernel_id: String,
    executor: BackgroundExecutor,
    stopped: bool,
}

impl HostKernel {
    /// The kernel, and the content of its connection file.
    async fn start(
        client: AnyProtoClient,
        request: proto::SpawnKernel,
        executor: BackgroundExecutor,
    ) -> Result<(Self, String)> {
        let project_id = request.project_id;
        let response = client.request(request);
        // Only the answer says which kernel to stop.
        finish_even_if_cancelled(&executor.clone(), async move {
            let response = response.await?;
            let kernel = Self {
                client,
                project_id,
                kernel_id: response.kernel_id,
                executor,
                stopped: false,
            };
            Ok((kernel, response.connection_file))
        })
        .await
    }

    /// Asks the host to stop the kernel, unless it was asked before.
    fn stop(&mut self) -> Task<Result<()>> {
        if std::mem::replace(&mut self.stopped, true) {
            return Task::ready(Ok(()));
        }
        let response = self.client.request(proto::KillKernel {
            kernel_id: self.kernel_id.clone(),
            project_id: self.project_id,
        });
        let executor = self.executor.clone();
        self.executor.spawn(async move {
            response
                .with_timeout(KERNEL_STOP_TIMEOUT, &executor)
                .await
                .context(mark("the host did not answer"))??;
            Ok(())
        })
    }

    fn stop_and_log(&mut self) -> Task<()> {
        let stopped = self.stop();
        self.executor.spawn(async move {
            stopped
                .await
                .context(mark("stopping the kernel on its host"))
                .log_err();
        })
    }
}

impl std::fmt::Debug for HostKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKernel")
            .field("kernel_id", &self.kernel_id)
            .field("stopped", &self.stopped)
            .finish()
    }
}

impl Drop for HostKernel {
    fn drop(&mut self) {
        if !self.stopped {
            self.stop_and_log().detach();
        }
    }
}

/// What holds a kernel's forwarded ports, and so what the end of the process that
/// asked for them means.
#[derive(Clone, Copy)]
enum ForwardsCarrier {
    /// The process is the tunnel itself: the ports are gone when it ends.
    ForwardingProcess,
    /// The project's shared SSH connection took the ports over. The process may end
    /// at any time, with any status, and the ports stay.
    SharedConnection,
}

impl ForwardsCarrier {
    fn for_this_system() -> Self {
        // Mirrors `ssh_command_options` in `crates/remote/src/transport/ssh.rs`: on
        // every system but Windows the forwarding command gets `ControlMaster=no` and
        // the `ControlPath` of the project's connection. Such an `ssh` is only a
        // client of that connection. It hands the forwards over, and then runs a
        // shell at the far side, because a multiplexing client ignores `-N`. With no
        // input to read, that shell ends at once, and the client ends with the
        // shell's status, whatever it is, while the forwards go on working. On
        // Windows there is no shared connection, and the process holds the forwards
        // itself for as long as it runs.
        if cfg!(windows) {
            Self::ForwardingProcess
        } else {
            Self::SharedConnection
        }
    }
}

/// The process that asks for a kernel's ports to be forwarded from its host to this
/// machine.
struct Tunnel {
    carrier: ForwardsCarrier,
    process: StartingProcess<util::command::Child>,
    exit: Fuse<LocalBoxFuture<'static, std::io::Result<ExitStatus>>>,
    output: KernelOutputTail,
    reading: Task<()>,
}

impl Tunnel {
    fn open(
        mut command: util::command::Command,
        carrier: ForwardsCarrier,
        cx: &AsyncApp,
    ) -> Result<Self> {
        // A full or closed pipe, or the terminal Zode was started from, must not be
        // what decides over the tunnel's life.
        let mut process = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context(mark("failed to spawn ssh tunnel"))?;

        let output = KernelOutputTail::default();
        let stdout = process.stdout.take();
        let stderr = process.stderr.take();
        // Each pipe and the end of the process are waited for in a task of their own.
        // On Unix in a debug build a pipe, or a process, that is polled again while
        // still pending wakes its task again, so two of them in one task, or one next
        // to the connection attempts, keep that task running without end.
        let errors = cx.background_spawn({
            let output = output.clone();
            read_output_lines(stderr, move |line| {
                log::warn!("ssh tunnel stderr: {line}");
                output.push(line);
            })
        });
        let printed = cx.background_spawn(read_output_lines(stdout, |line| {
            log::debug!("ssh tunnel stdout: {line}");
        }));
        let reading = cx.background_spawn(async move {
            futures::join!(errors, printed);
        });
        let exit = cx.background_spawn(process.status()).boxed_local().fuse();
        let process = StartingProcess::new(
            process,
            |process| {
                process.kill().log_err();
            },
            cx,
        );
        Ok(Self {
            carrier,
            process,
            exit,
            output,
            reading,
        })
    }

    /// Connects to the kernel at the other end. The tunnel accepts connections long
    /// before the kernel does, and closes them again until then.
    async fn connect(
        &mut self,
        connection_info: &ConnectionInfo,
        session_id: &str,
        timeout: impl Future<Output = ()>,
        executor: &BackgroundExecutor,
    ) -> Result<KernelSockets> {
        let last_error = RefCell::new(None);
        let connect = async {
            loop {
                match KernelSockets::connect(connection_info, session_id).await {
                    Ok(sockets) => break sockets,
                    Err(error) => {
                        last_error.replace(Some(error));
                    }
                }
                executor.timer(TUNNEL_RETRY_INTERVAL).await;
            }
        }
        .fuse();
        let timeout = timeout.fuse();
        let carrier = self.carrier;
        let exit = &mut self.exit;
        let tunnel_closed = async move {
            match carrier {
                ForwardsCarrier::ForwardingProcess => exit.await,
                // The end of the process says nothing about ports it does not hold:
                // the kernel answers, or the time runs out.
                ForwardsCarrier::SharedConnection => futures::future::pending().await,
            }
        }
        .fuse();
        futures::pin_mut!(connect, timeout, tunnel_closed);
        futures::select_biased! {
            sockets = connect => Ok(sockets),
            status = tunnel_closed => {
                let error = match status {
                    Ok(status) => anyhow::anyhow!(tr_message!("the SSH tunnel to the kernel closed before the kernel was ready ({status})", status)),
                    Err(error) => anyhow::anyhow!(tr_message!("the SSH tunnel to the kernel closed before the kernel was ready: {error}", error)),
                };
                Err(self
                    .output
                    .explain_exit(error, &mut self.reading, executor)
                    .await)
            }
            () = timeout => {
                let mut message = Message::from(mark("the kernel did not answer in time. Is `ipykernel` installed in the remote environment? Try running `pip install ipykernel` on the remote host."));
                if let Some(error) = last_error.take() {
                    let error = Message::of(&error);
                    message = Message::new(format!("{message} ({error})"), format!("{message:#} ({error:#})"));
                }
                Err(self.output.explain(anyhow::anyhow!(message)))
            }
        }
    }
}

#[derive(Debug)]
pub struct SshRunningKernel {
    request_tx: mpsc::Sender<JupyterMessage>,
    stdin_tx: mpsc::Sender<JupyterMessage>,
    execution_state: ExecutionState,
    kernel_info: Option<KernelInfoReply>,
    working_directory: PathBuf,
    ssh_tunnel_process: util::command::Child,
    _tunnel_status_task: Option<Task<()>>,
    _kernel_tasks: Task<()>,
    host_kernel: HostKernel,
}

impl SshRunningKernel {
    pub fn new<S: KernelSession + 'static>(
        kernel_spec: SshRemoteKernelSpecification,
        working_directory: PathBuf,
        project: Entity<Project>,
        session: Entity<S>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        let session = session.downgrade();
        let remote_client = project.read(cx).remote_client();
        let project_id = project
            .read(cx)
            .remote_id()
            .unwrap_or(proto::REMOTE_SERVER_PROJECT_ID);

        window.spawn(cx, async move |cx| {
            let remote_client = remote_client.context(mark("no remote client"))?;
            let proto_client = remote_client.read_with(cx, |remote_client, _| {
                // The ports are known only once the kernel runs. A connection that
                // cannot forward any has to say so before that.
                remote_client.build_forward_ports_command(Vec::new())?;
                anyhow::Ok(remote_client.proto_client())
            })?;

            let command = kernel_spec
                .kernelspec
                .argv
                .first()
                .cloned()
                .unwrap_or_default();
            let args = kernel_spec
                .kernelspec
                .argv
                .iter()
                .skip(1)
                .cloned()
                .collect();

            let request = proto::SpawnKernel {
                kernel_name: kernel_spec.name.clone(),
                working_directory: working_directory.to_string_lossy().to_string(),
                project_id,
                command,
                args,
            };
            // One limit for the whole launch. Nothing here sees the kernel exit, so
            // only the limit ends the wait for it.
            let mut timeout = cx.background_executor().timer(KERNEL_CONNECT_TIMEOUT);
            let (host_kernel, connection_file) = connect_unless_exited(
                HostKernel::start(proto_client, request, cx.background_executor().clone()),
                futures::future::pending(),
                &mut timeout,
            )
            .await?;
            let connection_info: serde_json::Value = serde_json::from_str(&connection_file)?;

            // Setup SSH Tunneling - allocate local ports
            let mut local_ports = Vec::new();
            for _ in 0..5 {
                let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
                let port = listener.local_addr()?.port();
                drop(listener);
                local_ports.push(port);
            }

            let remote_shell_port = connection_info["shell_port"]
                .as_u64()
                .context(mark("missing shell_port"))? as u16;
            let remote_iopub_port = connection_info["iopub_port"]
                .as_u64()
                .context(mark("missing iopub_port"))? as u16;
            let remote_stdin_port = connection_info["stdin_port"]
                .as_u64()
                .context(mark("missing stdin_port"))? as u16;
            let remote_control_port = connection_info["control_port"]
                .as_u64()
                .context(mark("missing control_port"))?
                as u16;
            let remote_hb_port = connection_info["hb_port"]
                .as_u64()
                .context(mark("missing hb_port"))? as u16;

            let forwards = vec![
                (local_ports[0], "127.0.0.1".to_string(), remote_shell_port),
                (local_ports[1], "127.0.0.1".to_string(), remote_iopub_port),
                (local_ports[2], "127.0.0.1".to_string(), remote_stdin_port),
                (local_ports[3], "127.0.0.1".to_string(), remote_control_port),
                (local_ports[4], "127.0.0.1".to_string(), remote_hb_port),
            ];

            let command_template = cx.update(|_window, cx| {
                remote_client.read(cx).build_forward_ports_command(forwards)
            })??;

            let mut command = util::command::new_command(&command_template.program);
            command.args(&command_template.args);
            command.envs(&command_template.env);
            let mut tunnel = Tunnel::open(command, ForwardsCarrier::for_this_system(), cx)?;

            let mut local_connection_info = connection_info.clone();
            local_connection_info["shell_port"] = serde_json::json!(local_ports[0]);
            local_connection_info["iopub_port"] = serde_json::json!(local_ports[1]);
            local_connection_info["stdin_port"] = serde_json::json!(local_ports[2]);
            local_connection_info["control_port"] = serde_json::json!(local_ports[3]);
            local_connection_info["hb_port"] = serde_json::json!(local_ports[4]);
            local_connection_info["ip"] = serde_json::json!("127.0.0.1");

            let connection_info: ConnectionInfo = serde_json::from_value(local_connection_info)?;
            let session_id = uuid::Uuid::new_v4().to_string();
            let sockets = tunnel
                .connect(
                    &connection_info,
                    &session_id,
                    timeout,
                    cx.background_executor(),
                )
                .await?;
            let kernel =
                Self::connected(tunnel, sockets, host_kernel, session, working_directory, cx)?;
            Ok(Box::new(kernel) as Box<dyn RunningKernel>)
        })
    }

    fn connected<S: KernelSession + 'static>(
        tunnel: Tunnel,
        sockets: KernelSockets,
        host_kernel: HostKernel,
        session: WeakEntity<S>,
        working_directory: PathBuf,
        cx: &mut AsyncWindowContext,
    ) -> Result<Self> {
        let (request_tx, stdin_tx, kernel_tasks) = start_kernel_tasks(session.clone(), sockets, cx);
        let exit = tunnel.exit;
        let tunnel_status_task = match tunnel.carrier {
            // Without its tunnel the kernel is out of reach, and its connections do not
            // say so.
            ForwardsCarrier::ForwardingProcess => {
                watch_process_exit(mark("the SSH tunnel to the kernel"), exit, session, cx)
            }
            // Waited for all the same: a process that has ended stays with the system
            // until somebody asks how it ended.
            ForwardsCarrier::SharedConnection => cx.spawn(async move |_| match exit.await {
                Ok(status) => log::info!(
                    "the process that handed a kernel's ports to the SSH connection ended ({status})"
                ),
                Err(error) => log::warn!(
                    "waiting for the process that handed a kernel's ports to the SSH connection: {error}"
                ),
            }),
        };
        // Ends with the process.
        tunnel.reading.detach();
        Ok(Self {
            request_tx,
            stdin_tx,
            execution_state: ExecutionState::Idle,
            kernel_info: None,
            working_directory,
            ssh_tunnel_process: tunnel
                .process
                .into_running()
                .context(mark("the SSH tunnel is gone"))?,
            _tunnel_status_task: Some(tunnel_status_task),
            _kernel_tasks: kernel_tasks,
            host_kernel,
        })
    }
}

impl SshRunningKernel {
    fn disconnect(&mut self) {
        self._tunnel_status_task.take();
        self.request_tx.close_channel();
        self.stdin_tx.close_channel();
        self.ssh_tunnel_process.kill().log_err();
    }
}

impl RunningKernel for SshRunningKernel {
    fn request_tx(&self) -> mpsc::Sender<JupyterMessage> {
        self.request_tx.clone()
    }

    fn stdin_tx(&self) -> mpsc::Sender<JupyterMessage> {
        self.stdin_tx.clone()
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
        self.kernel_info.as_ref()
    }

    fn set_kernel_info(&mut self, info: KernelInfoReply) {
        self.kernel_info = Some(info);
    }

    fn force_shutdown(&mut self, _cx: &mut App) -> Task<Result<()>> {
        self.disconnect();
        self.host_kernel.stop()
    }

    fn kill(&mut self) -> Task<()> {
        self.disconnect();
        self.host_kernel.stop_and_log()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use client::{AnyProtoClient, TypedEnvelope};
    use gpui::{TestAppContext, VisualTestContext};
    use jupyter_protocol::JupyterKernelspec;
    use project::FakeFs;
    use remote::RemoteClient;
    use settings::SettingsStore;

    use crate::kernels::test_support::Listener;
    #[cfg(unix)]
    use crate::kernels::test_support::{
        ThreadDispatcher, bind_kernel_sockets, connection_info, is_running, wait_until,
    };
    #[cfg(unix)]
    use futures::StreamExt as _;
    #[cfg(unix)]
    use std::{
        net::{TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    /// Answers the requests about kernels, and remembers them. It starts nothing.
    #[derive(Default)]
    struct FakeHost {
        started: Vec<String>,
        stopped: Vec<String>,
        hold_start: Option<futures::channel::oneshot::Receiver<()>>,
        hold_stop: Option<futures::channel::oneshot::Receiver<()>>,
    }

    impl FakeHost {
        async fn spawn_kernel(
            this: Entity<Self>,
            _: TypedEnvelope<proto::SpawnKernel>,
            mut cx: AsyncApp,
        ) -> Result<proto::SpawnKernelResponse> {
            if let Some(hold) = this.update(&mut cx, |this, _| this.hold_start.take()) {
                hold.await?;
            }
            this.update(&mut cx, |this, _| {
                this.started.push("kernel-1".to_string());
            });
            Ok(proto::SpawnKernelResponse {
                kernel_id: "kernel-1".to_string(),
                connection_file: serde_json::json!({
                    "shell_port": 1,
                    "iopub_port": 2,
                    "stdin_port": 3,
                    "control_port": 4,
                    "hb_port": 5,
                    "ip": "127.0.0.1",
                    "key": "key",
                    "transport": "tcp",
                    "signature_scheme": "hmac-sha256",
                })
                .to_string(),
            })
        }

        async fn kill_kernel(
            this: Entity<Self>,
            envelope: TypedEnvelope<proto::KillKernel>,
            mut cx: AsyncApp,
        ) -> Result<proto::Ack> {
            this.update(&mut cx, |this, _| {
                this.stopped.push(envelope.payload.kernel_id)
            });
            if let Some(hold) = this.update(&mut cx, |this, _| this.hold_stop.take()) {
                hold.await?;
            }
            Ok(proto::Ack {})
        }
    }

    /// A project whose files are on a host that answers as `FakeHost`. The mock
    /// connection's port forwarding names a program that does not exist, so every
    /// launch fails after the host has started its kernel.
    async fn project_on_a_host(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<FakeHost>) {
        for cx in [&mut *cx, &mut *server_cx] {
            cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        }
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let (options, session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let session: AnyProtoClient = session;
        let host = server_cx.new(|_| FakeHost::default());
        session.add_request_handler(
            host.downgrade(),
            |_, _: TypedEnvelope<proto::Ping>, _| async { Ok(proto::Ack {}) },
        );
        session.add_request_handler(host.downgrade(), FakeHost::spawn_kernel);
        session.add_request_handler(host.downgrade(), FakeHost::kill_kernel);
        drop(connect_guard);
        let remote_client = RemoteClient::connect_mock(options, cx).await;

        let fs = FakeFs::new(cx.executor());
        let local = Project::test(fs.clone(), [], cx).await;
        let project = cx.update(|cx| {
            let (client, node_runtime, user_store, languages) = {
                let local = local.read(cx);
                (
                    local.client(),
                    local.node_runtime().cloned().expect("a node runtime"),
                    local.user_store(),
                    local.languages().clone(),
                )
            };
            Project::remote(
                remote_client,
                client,
                node_runtime,
                user_store,
                languages,
                fs,
                false,
                cx,
            )
        });
        cx.run_until_parked();
        (project, host)
    }

    fn host_kernel(project: &Entity<Project>, cx: &mut VisualTestContext) -> HostKernel {
        HostKernel {
            client: project.read_with(cx, |project, cx| {
                let remote_client = project.remote_client().expect("a remote project");
                remote_client.read(cx).proto_client()
            }),
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            kernel_id: "kernel-1".to_string(),
            executor: cx.background_executor.clone(),
            stopped: false,
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_shutting_down_stops_the_kernel_on_its_host(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        // Stands in for the tunnel.
        let tunnel = util::command::new_command("/bin/sh")
            .args(["-c", "exec sleep 600"])
            .spawn()
            .expect("the stand-in starts");
        let tunnel_process_id = tunnel.id();
        let (request_tx, mut request_rx) = mpsc::channel(1);
        let mut kernel = SshRunningKernel {
            stdin_tx: request_tx.clone(),
            request_tx,
            execution_state: ExecutionState::Idle,
            kernel_info: None,
            working_directory: PathBuf::new(),
            ssh_tunnel_process: tunnel,
            _tunnel_status_task: None,
            _kernel_tasks: Task::ready(()),
            host_kernel: host_kernel(&project, cx),
        };
        let kept_request_tx = kernel.request_tx();

        let stopped = cx.update(|_, cx| kernel.force_shutdown(cx));
        assert!(
            kept_request_tx.is_closed(),
            "nothing more can be asked of it"
        );
        assert!(
            request_rx.next().now_or_never().flatten().is_none(),
            "nothing was"
        );
        drop(kernel);
        cx.run_until_parked();

        host.read_with(server_cx, |host, _| {
            assert_eq!(host.stopped, ["kernel-1"], "the host is told once");
        });
        assert!(
            stopped.now_or_never().is_some_and(|result| result.is_ok()),
            "the host's answer is reported"
        );
        assert!(
            wait_until(|| !is_running(tunnel_process_id)).await,
            "the tunnel is closed"
        );
    }

    fn launch(
        project: &Entity<Project>,
        session: &Entity<Listener>,
        cx: &mut VisualTestContext,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        let specification = SshRemoteKernelSpecification {
            name: "python3".to_string(),
            path: "/usr/bin/python3".into(),
            kernelspec: JupyterKernelspec {
                argv: vec!["/usr/bin/python3".to_string()],
                display_name: "python3".to_string(),
                language: "python".to_string(),
                interrupt_mode: None,
                metadata: None,
                env: None,
            },
        };
        cx.update(|window, cx| {
            SshRunningKernel::new(
                specification,
                PathBuf::new(),
                project.clone(),
                session.clone(),
                window,
                cx,
            )
        })
    }

    #[gpui::test]
    async fn test_a_failed_launch_stops_the_kernel_on_its_host(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());

        let launched = launch(&project, &session, cx).await;
        cx.run_until_parked();

        assert!(launched.is_err(), "there is no tunnel to connect through");
        host.read_with(server_cx, |host, _| {
            assert_eq!(host.started, ["kernel-1"]);
            assert_eq!(host.stopped, ["kernel-1"], "the host is told to stop it");
        });
    }

    #[gpui::test]
    async fn test_a_launch_cancelled_while_the_host_starts_the_kernel_stops_it(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        let (release, hold) = futures::channel::oneshot::channel();
        host.update(server_cx, |host, _| host.hold_start = Some(hold));
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());

        let launch = launch(&project, &session, cx);
        cx.run_until_parked();
        drop(launch);
        cx.run_until_parked();
        release.send(()).expect("the host is still starting it");
        cx.run_until_parked();

        host.read_with(server_cx, |host, _| {
            assert_eq!(host.started, ["kernel-1"]);
            assert_eq!(host.stopped, ["kernel-1"], "the host is told to stop it");
        });
    }

    #[gpui::test]
    async fn test_no_kernel_is_started_when_its_ports_cannot_be_forwarded(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        project.update(cx, |project, cx| {
            let remote_client = project.remote_client().expect("a remote project");
            remote_client.update(cx, |remote_client, cx| {
                remote_client.force_server_not_running(cx)
            });
        });
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());

        let launch = launch(&project, &session, cx);
        cx.run_until_parked();

        assert!(
            launch.now_or_never().is_some_and(|result| result.is_err()),
            "the launch fails without asking the host for a kernel"
        );
        host.read_with(server_cx, |host, _| assert!(host.started.is_empty()));
    }

    #[gpui::test]
    async fn test_a_host_that_never_starts_the_kernel_ends_the_launch(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        let (release, hold) = futures::channel::oneshot::channel();
        host.update(server_cx, |host, _| host.hold_start = Some(hold));
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());

        let mut launch = launch(&project, &session, cx);
        cx.run_until_parked();
        cx.executor().advance_clock(KERNEL_CONNECT_TIMEOUT);
        cx.run_until_parked();
        assert!(
            (&mut launch)
                .now_or_never()
                .is_some_and(|result| result.is_err()),
            "the launch is given up on"
        );

        release.send(()).expect("the host is still starting it");
        cx.run_until_parked();
        host.read_with(server_cx, |host, _| {
            assert_eq!(
                host.stopped,
                ["kernel-1"],
                "a kernel that comes late is stopped"
            );
        });
    }

    #[gpui::test]
    async fn test_a_host_that_never_stops_the_kernel_is_not_waited_for(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (project, host) = project_on_a_host(cx, server_cx).await;
        let (_release, hold) = futures::channel::oneshot::channel();
        host.update(server_cx, |host, _| host.hold_stop = Some(hold));
        let cx = cx.add_empty_window();
        let mut kernel = host_kernel(&project, cx);

        let stopped = kernel.stop();
        cx.run_until_parked();
        host.read_with(server_cx, |host, _| assert_eq!(host.stopped, ["kernel-1"]));
        cx.executor().advance_clock(KERNEL_STOP_TIMEOUT);
        cx.run_until_parked();

        assert!(
            stopped.now_or_never().is_some_and(|result| result.is_err()),
            "the silence is reported"
        );
    }

    /// `/bin/sh` stands in for `ssh`.
    #[cfg(unix)]
    fn shell_tunnel(script: &str, carrier: ForwardsCarrier, cx: &mut VisualTestContext) -> Tunnel {
        let mut command = util::command::new_command("/bin/sh");
        command.args(["-c", script]);
        let cx = cx.update(|window, cx| window.to_async(cx));
        Tunnel::open(command, carrier, &cx).expect("the stand-in starts")
    }

    #[cfg(unix)]
    fn ports(info: &ConnectionInfo) -> [u16; 5] {
        [
            info.stdin_port,
            info.control_port,
            info.hb_port,
            info.shell_port,
            info.iopub_port,
        ]
    }

    /// The local end of a tunnel, which accepts every connection, and closes it when
    /// nothing listens on the port behind it.
    #[cfg(unix)]
    #[derive(Default)]
    struct Forwarder {
        kernel_ports: parking_lot::Mutex<Option<[u16; 5]>>,
        refused: AtomicUsize,
    }

    #[cfg(unix)]
    impl Forwarder {
        fn listen(self: &Arc<Self>) -> ConnectionInfo {
            connection_info(std::array::from_fn(|index| {
                let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
                let port = listener.local_addr().expect("an address").port();
                let this = self.clone();
                std::thread::spawn(move || {
                    for client in listener.incoming() {
                        let kernel = this
                            .kernel_ports
                            .lock()
                            .map(|ports| TcpStream::connect(("127.0.0.1", ports[index])));
                        match (client, kernel) {
                            (Ok(client), Some(Ok(kernel))) => forward(client, kernel),
                            _ => {
                                this.refused.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                    }
                });
                port
            }))
        }
    }

    #[cfg(unix)]
    fn forward(client: TcpStream, kernel: TcpStream) {
        let pairs = [
            (client.try_clone(), kernel.try_clone()),
            (Ok(kernel), Ok(client)),
        ];
        for (from, to) in pairs {
            let (mut from, mut to) = (from.expect("a socket"), to.expect("a socket"));
            std::thread::spawn(move || {
                std::io::copy(&mut from, &mut to).ok();
                to.shutdown(std::net::Shutdown::Both).ok();
            });
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_kernel_that_is_slower_than_its_tunnel_is_waited_for(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        let mut tunnel = shell_tunnel("exec sleep 30", ForwardsCarrier::ForwardingProcess, cx);
        let forwarder = Arc::new(Forwarder::default());
        let forwarded = forwarder.listen();

        let mut connected = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let executor = cx.background_executor().clone();
                let timeout = executor.timer(KERNEL_CONNECT_TIMEOUT);
                tunnel
                    .connect(&forwarded, "session", timeout, &executor)
                    .await
            })
        });
        let mut result = None;
        let mut kernel = None;
        wait_until(|| {
            cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
            cx.run_until_parked();
            result = (&mut connected).now_or_never();
            result.is_some() || forwarder.refused.load(Ordering::SeqCst) >= 3
        })
        .await;
        if result.is_none() {
            let sockets = bind_kernel_sockets("session").await;
            *forwarder.kernel_ports.lock() = Some(ports(&sockets.0));
            kernel = Some(sockets);
            wait_until(|| {
                cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
                cx.run_until_parked();
                result = (&mut connected).now_or_never();
                result.is_some()
            })
            .await;
        }

        let result = result.expect("the wait ends");
        assert!(result.is_ok(), "{:?}", result.err());
        drop(kernel);
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_kernel_that_never_answers_through_its_tunnel_runs_out_of_time(
        cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        let mut tunnel = shell_tunnel("exec sleep 30", ForwardsCarrier::ForwardingProcess, cx);
        let forwarder = Arc::new(Forwarder::default());
        let forwarded = forwarder.listen();
        let (expire, expired) = futures::channel::oneshot::channel::<()>();

        let mut connected = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let timeout = async {
                    expired.await.ok();
                };
                tunnel
                    .connect(&forwarded, "session", timeout, cx.background_executor())
                    .await
            })
        });
        let mut result = None;
        wait_until(|| {
            cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
            cx.run_until_parked();
            result = (&mut connected).now_or_never();
            result.is_some() || forwarder.refused.load(Ordering::SeqCst) >= 3
        })
        .await;
        assert!(result.is_none(), "it is given up on too early");
        expire.send(()).expect("the wait goes on");
        cx.run_until_parked();

        let error = connected
            .now_or_never()
            .expect("the wait ends")
            .err()
            .expect("there is no kernel");
        let message = format!("{error:#}");
        assert!(message.contains("in time"), "{message}");
        assert!(message.contains("ipykernel"), "{message}");
    }

    /// What a stand-in for `ssh` does that ends at once: it says something first.
    #[cfg(unix)]
    fn refused_script(status: i32) -> String {
        format!(
            "[ -c /dev/stdin ] && echo 'no input' >&2; echo 'Permission denied' >&2; exit {status}"
        )
    }

    /// Whether the stand-in has said its last words, which come right before its end.
    #[cfg(unix)]
    fn has_said_its_last_words(output: &KernelOutputTail) -> bool {
        let lines = output.0.lock();
        lines.iter().any(|line| line.contains("Permission denied"))
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_tunnel_of_its_own_that_ends_says_why(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        for status in [0, 1, 255] {
            let mut tunnel = shell_tunnel(
                &refused_script(status),
                ForwardsCarrier::ForwardingProcess,
                cx,
            );
            // Nothing listens there: `ssh` ended before it could.
            let forwarded = connection_info([1; 5]);

            let mut connected = cx.update(|window, cx| {
                window.spawn(cx, async move |cx| {
                    let executor = cx.background_executor().clone();
                    tunnel
                        .connect(&forwarded, "session", futures::future::pending(), &executor)
                        .await
                })
            });
            let mut result = None;
            wait_until(|| {
                cx.run_until_parked();
                result = (&mut connected).now_or_never();
                result.is_some()
            })
            .await;

            let error = match result.expect("the wait for the tunnel ends") {
                Ok(_) => panic!("there is no kernel"),
                Err(error) => format!("{error:#}"),
            };
            assert!(error.contains(&format!("exit status: {status}")), "{error}");
            assert!(error.contains("Permission denied"), "{error}");
            assert!(error.contains("no input"), "{error}");
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_process_that_ends_after_handing_its_forwards_over_does_not_end_the_launch(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        let (project, _host) = project_on_a_host(cx, server_cx).await;
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        for status in [0, 1] {
            let session = cx.new(|_| Listener::default());
            let mut tunnel = shell_tunnel(
                &refused_script(status),
                ForwardsCarrier::SharedConnection,
                cx,
            );
            let output = tunnel.output.clone();
            // Stands in for the shared connection, which has the forwards by now.
            let forwarder = Arc::new(Forwarder::default());
            let forwarded = forwarder.listen();

            let mut connected = cx.update(|window, cx| {
                window.spawn(cx, async move |cx| {
                    let executor = cx.background_executor().clone();
                    let timeout = executor.timer(KERNEL_CONNECT_TIMEOUT);
                    let sockets = tunnel
                        .connect(&forwarded, "session", timeout, &executor)
                        .await;
                    (tunnel, sockets)
                })
            });
            let mut result = None;
            let mut refused_after_the_end = None;
            wait_until(|| {
                cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
                cx.run_until_parked();
                result = (&mut connected).now_or_never();
                let refused = forwarder.refused.load(Ordering::SeqCst);
                if refused_after_the_end.is_none() && has_said_its_last_words(&output) {
                    refused_after_the_end = Some(refused + 3);
                }
                result.is_some() || refused_after_the_end.is_some_and(|enough| refused >= enough)
            })
            .await;
            assert!(
                result.is_none(),
                "exit status {status}: the launch ended with the process"
            );

            let kernel = bind_kernel_sockets("session").await;
            *forwarder.kernel_ports.lock() = Some(ports(&kernel.0));
            wait_until(|| {
                cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
                cx.run_until_parked();
                result = (&mut connected).now_or_never();
                result.is_some()
            })
            .await;
            let (tunnel, sockets) = result.expect("the wait ends");
            let sockets = match sockets {
                Ok(sockets) => sockets,
                Err(error) => panic!("exit status {status}: {error:#}"),
            };

            let errors =
                errors_once_the_process_has_ended(tunnel, sockets, &project, &session, || {}, cx)
                    .await;
            assert!(errors.is_empty(), "exit status {status}: {errors:?}");
            drop(kernel);
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_the_last_words_of_a_process_that_ended_reach_the_time_limit(
        cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();
        let mut tunnel = shell_tunnel(&refused_script(255), ForwardsCarrier::SharedConnection, cx);
        let output = tunnel.output.clone();
        let forwarded = connection_info([1; 5]);
        let (expire, expired) = futures::channel::oneshot::channel::<()>();

        let mut connected = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let timeout = async {
                    expired.await.ok();
                };
                tunnel
                    .connect(&forwarded, "session", timeout, cx.background_executor())
                    .await
            })
        });
        let mut result = None;
        let mut turns_after_the_end = 0;
        wait_until(|| {
            cx.executor().advance_clock(TUNNEL_RETRY_INTERVAL);
            cx.run_until_parked();
            result = (&mut connected).now_or_never();
            if has_said_its_last_words(&output) {
                turns_after_the_end += 1;
            }
            result.is_some() || turns_after_the_end >= 5
        })
        .await;
        assert!(result.is_none(), "the launch ended with the process");
        expire.send(()).expect("the wait goes on");
        cx.run_until_parked();

        let error = connected
            .now_or_never()
            .expect("the wait ends")
            .err()
            .expect("there is no kernel");
        let message = format!("{error:#}");
        assert!(message.contains("in time"), "{message}");
        assert!(message.contains("Permission denied"), "{message}");
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_quitting_closes_the_tunnel_of_a_starting_kernel(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let app = cx.clone();
        let cx = cx.add_empty_window();
        let directory = tempfile::tempdir().expect("a temporary directory");
        let file = directory.path().join("process-id");
        // Held to the end, as quitting does not run what dropping it would.
        let _tunnel = shell_tunnel(
            &format!(
                // Longer than `wait_until` waits, so that its own end does not pass for
                // being closed.
                "echo $$ > '{0}.new'; mv '{0}.new' '{0}'; exec sleep 600",
                file.display()
            ),
            ForwardsCarrier::for_this_system(),
            cx,
        );
        assert!(wait_until(|| file.exists()).await, "the stand-in starts");
        let process_id = std::fs::read_to_string(&file)
            .expect("the file is there")
            .trim()
            .parse()
            .expect("a process id");

        app.quit();

        assert!(
            wait_until(|| !is_running(process_id)).await,
            "the tunnel is still open"
        );
    }

    /// Runs a kernel on `sockets`, lets `end_process` end the process of `tunnel`
    /// unless it has ended, and returns what the kernel's session was told once that
    /// end was dealt with.
    #[cfg(unix)]
    async fn errors_once_the_process_has_ended(
        tunnel: Tunnel,
        sockets: KernelSockets,
        project: &Entity<Project>,
        session: &Entity<Listener>,
        end_process: impl FnOnce(),
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        let host_kernel = host_kernel(project, cx);
        let weak_session = session.downgrade();
        let mut kernel = cx
            .update(|window, cx| {
                window.spawn(cx, async move |cx| {
                    SshRunningKernel::connected(
                        tunnel,
                        sockets,
                        host_kernel,
                        weak_session,
                        PathBuf::new(),
                        cx,
                    )
                })
            })
            .await
            .expect("the kernel runs");
        cx.run_until_parked();
        session.read_with(cx, |session, _| {
            assert!(session.errors.is_empty(), "{:?}", session.errors)
        });
        end_process();
        kernel
            ._tunnel_status_task
            .take()
            .expect("the process is waited for")
            .await;
        cx.run_until_parked();
        let errors = session.read_with(cx, |session, _| session.errors.clone());
        drop(kernel);
        errors
    }

    /// What the session of a running kernel is told when the process that asked for
    /// its forwards ends with `status`.
    #[cfg(unix)]
    async fn errors_when_the_process_ends_under_a_running_kernel(
        carrier: ForwardsCarrier,
        status: i32,
        project: &Entity<Project>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        let session = cx.new(|_| Listener::default());
        let directory = tempfile::tempdir().expect("a temporary directory");
        let file = directory.path().join("end");
        let tunnel = shell_tunnel(
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.05; done; exit {status}",
                file.display()
            ),
            carrier,
            cx,
        );
        let (connection_info, _iopub, _shell, _control, _stdin) =
            bind_kernel_sockets("session").await;
        let sockets = KernelSockets::connect(&connection_info, "session")
            .await
            .expect("the kernel answers");
        let end_process = || std::fs::write(&file, "").expect("the file is written");
        errors_once_the_process_has_ended(tunnel, sockets, project, &session, end_process, cx).await
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_tunnel_of_its_own_that_ends_under_a_running_kernel_is_reported(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        let (project, _host) = project_on_a_host(cx, server_cx).await;
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();

        for status in [0, 1, 255] {
            let errors = errors_when_the_process_ends_under_a_running_kernel(
                ForwardsCarrier::ForwardingProcess,
                status,
                &project,
                cx,
            )
            .await;

            assert_eq!(errors.len(), 1, "exit status {status}: {errors:?}");
            assert!(errors[0].contains("tunnel"), "{errors:?}");
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_process_that_ends_after_handing_its_forwards_over_leaves_the_kernel_running(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        let (project, _host) = project_on_a_host(cx, server_cx).await;
        cx.executor().allow_parking();
        let cx = cx.add_empty_window();

        for status in [0, 1] {
            let errors = errors_when_the_process_ends_under_a_running_kernel(
                ForwardsCarrier::SharedConnection,
                status,
                &project,
                cx,
            )
            .await;

            assert!(errors.is_empty(), "exit status {status}: {errors:?}");
        }
    }
}
