use anyhow::{Context as _, Result};
use futures::{
    AsyncRead, FutureExt as _, StreamExt as _,
    channel::mpsc::{self},
};
use gpui::{App, AppContext as _, BackgroundExecutor, Entity, EntityId, Task, Window};
use i18n::{mark, tr_message};
use jupyter_protocol::{
    ExecutionState, JupyterKernelspec, JupyterMessage, KernelInfoReply,
    connection_info::{ConnectionInfo, Transport},
};
use project::Fs;
use runtimelib::dirs;
use smol::net::TcpListener;
use std::{
    env,
    fmt::Debug,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use uuid::Uuid;

use super::{
    ConnectionFile, KERNEL_CONNECT_TIMEOUT, KernelOutputTail, KernelSession, KernelSockets,
    RunningKernel, StartingProcess, connect_unless_exited, read_output_lines, start_kernel_tasks,
    watch_kernel_exit,
};

#[derive(Debug, Clone)]
pub struct LocalKernelSpecification {
    pub name: String,
    pub path: PathBuf,
    pub kernelspec: JupyterKernelspec,
}

impl PartialEq for LocalKernelSpecification {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.path == other.path
    }
}

impl Eq for LocalKernelSpecification {}

impl LocalKernelSpecification {
    #[must_use]
    fn command(&self, connection_path: &PathBuf) -> Result<std::process::Command> {
        let argv = &self.kernelspec.argv;

        anyhow::ensure!(
            !argv.is_empty(),
            tr_message!("Empty argv in kernelspec {name}", name = self.name)
        );
        anyhow::ensure!(
            argv.len() >= 2,
            tr_message!("Invalid argv in kernelspec {name}", name = self.name)
        );
        anyhow::ensure!(
            argv.iter().any(|arg| arg == "{connection_file}"),
            tr_message!(
                "Missing 'connection_file' in argv in kernelspec {name}",
                name = self.name
            )
        );

        let mut cmd = util::command::new_std_command(&argv[0]);

        for arg in &argv[1..] {
            if arg == "{connection_file}" {
                cmd.arg(connection_path);
            } else {
                cmd.arg(arg);
            }
        }

        if let Some(env) = &self.kernelspec.env {
            log::info!(
                "LocalKernelSpecification: applying env to command: {:?}",
                env.keys()
            );
            cmd.envs(env);
        } else {
            log::info!("LocalKernelSpecification: no env in kernelspec");
        }

        Ok(cmd)
    }
}

// Find a set of open ports. This creates a listener with port set to 0. The listener will be closed at the end when it goes out of scope.
// There's a race condition between closing the ports and usage by a kernel, but it's inherent to the Jupyter protocol.
async fn peek_ports(ip: IpAddr) -> Result<[u16; 5]> {
    let mut addr_zeroport: SocketAddr = SocketAddr::new(ip, 0);
    addr_zeroport.set_port(0);
    let mut ports: [u16; 5] = [0; 5];
    for i in 0..5 {
        let listener = TcpListener::bind(addr_zeroport).await?;
        let addr = listener.local_addr()?;
        ports[i] = addr.port();
    }
    Ok(ports)
}

/// Each pipe is read by a task of its own: on Unix a debug build wakes a task
/// without end that polls a pipe read again while it is pending.
fn log_kernel_output(
    stderr: Option<impl AsyncRead + Unpin + Send + 'static>,
    stdout: Option<impl AsyncRead + Unpin + Send + 'static>,
    tail: KernelOutputTail,
    executor: &BackgroundExecutor,
) -> Task<()> {
    let errors = executor.spawn(read_output_lines(stderr, {
        let tail = tail.clone();
        move |line| {
            log::error!("kernel: {line}");
            tail.push(line);
        }
    }));
    let printed = executor.spawn(read_output_lines(stdout, move |line| {
        log::info!("kernel: {line}");
        tail.push(line);
    }));
    executor.spawn(async move {
        futures::join!(errors, printed);
    })
}

pub struct NativeRunningKernel {
    pub process: util::process::Child,
    _connection_file: ConnectionFile,
    _process_status_task: Option<Task<()>>,
    _kernel_tasks: Task<()>,
    pub working_directory: PathBuf,
    pub request_tx: mpsc::Sender<JupyterMessage>,
    pub stdin_tx: mpsc::Sender<JupyterMessage>,
    pub execution_state: ExecutionState,
    pub kernel_info: Option<KernelInfoReply>,
}

impl Debug for NativeRunningKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningKernel")
            .field("process", &*self.process)
            .finish()
    }
}

impl NativeRunningKernel {
    pub fn new<S: KernelSession + 'static>(
        kernel_specification: LocalKernelSpecification,
        entity_id: EntityId,
        working_directory: PathBuf,
        fs: Arc<dyn Fs>,
        session: Entity<S>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        // Weak from the start, so that a launch does not keep alive what asked for
        // the kernel. The launch itself ends when its task is dropped, which may be
        // later: a run that waits for the kernel holds on to it too.
        let session = session.downgrade();
        window.spawn(cx, async move |cx| {
            let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
            let ports = peek_ports(ip).await?;

            let connection_info = ConnectionInfo {
                transport: Transport::TCP,
                ip: ip.to_string(),
                stdin_port: ports[0],
                control_port: ports[1],
                hb_port: ports[2],
                shell_port: ports[3],
                iopub_port: ports[4],
                signature_scheme: "hmac-sha256".to_string(),
                key: uuid::Uuid::new_v4().to_string(),
                kernel_name: Some(format!("zed-{}", kernel_specification.name)),
            };

            let runtime_dir = dirs::runtime_dir();
            fs.create_dir(&runtime_dir)
                .await
                .with_context(|| format!("Failed to create jupyter runtime dir {runtime_dir:?}"))?;
            let connection_path = runtime_dir.join(format!("kernel-zed-{entity_id}.json"));
            let connection_file =
                ConnectionFile::write(connection_path, &connection_info, fs.as_ref()).await?;

            let mut cmd = kernel_specification.command(connection_file.path())?;
            cmd.current_dir(&working_directory);

            let mut process = util::process::Child::spawn(
                cmd,
                std::process::Stdio::piped(),
                std::process::Stdio::piped(),
                std::process::Stdio::piped(),
            )?;

            // Read from the start, so that a kernel that fails can say why.
            let output = KernelOutputTail::default();
            let output_task = log_kernel_output(
                process.stderr.take(),
                process.stdout.take(),
                output.clone(),
                cx.background_executor(),
            );
            // `status` closes the input it finds, so keep it out of the way until
            // the kernel is up.
            let input = process.stdin.take();
            // In a task of its own for the same reason as the pipes: it must
            // not be polled again each time something beside it wakes.
            let mut exit = cx.background_spawn(process.status()).boxed_local().fuse();
            // It has usually exited already when the launch failed.
            let process = StartingProcess::new(
                process,
                |process| {
                    process.kill().ok();
                },
                cx,
            );

            let session_id = Uuid::new_v4().to_string();
            let connect = KernelSockets::connect(&connection_info, &session_id);
            let timeout = cx.background_executor().timer(KERNEL_CONNECT_TIMEOUT);
            let sockets = connect_unless_exited(connect, &mut exit, timeout).await;
            let sockets = match sockets {
                Ok(sockets) => sockets,
                Err(error) => {
                    return Err(output
                        .explain_exit(error, output_task, cx.background_executor())
                        .await);
                }
            };
            output_task.detach();
            drop(input);

            let (request_tx, stdin_tx, kernel_tasks) =
                start_kernel_tasks(session.clone(), sockets, cx);

            let process_status_task = watch_kernel_exit(exit, session, cx);
            let process = process
                .into_running()
                .context(mark("the kernel process is gone"))?;

            anyhow::Ok(Box::new(Self {
                process,
                request_tx,
                stdin_tx,
                working_directory,
                _process_status_task: Some(process_status_task),
                _kernel_tasks: kernel_tasks,
                _connection_file: connection_file,
                execution_state: ExecutionState::Idle,
                kernel_info: None,
            }) as Box<dyn RunningKernel>)
        })
    }
}

impl NativeRunningKernel {
    fn stop(&mut self) {
        self._process_status_task.take();
        self.request_tx.close_channel();
        self.stdin_tx.close_channel();
        self.process.kill().ok();
    }
}

impl RunningKernel for NativeRunningKernel {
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

    fn force_shutdown(&mut self, _cx: &mut App) -> Task<anyhow::Result<()>> {
        self.stop();
        Task::ready(Ok(()))
    }

    fn kill(&mut self) -> Task<()> {
        self.stop();
        Task::ready(())
    }
}

impl Drop for NativeRunningKernel {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn read_kernelspec_at(
    // Path should be a directory to a jupyter kernelspec, as in
    // /usr/local/share/jupyter/kernels/python3
    kernel_dir: PathBuf,
    fs: &dyn Fs,
) -> Result<LocalKernelSpecification> {
    let path = kernel_dir;
    let kernel_name = if let Some(kernel_name) = path.file_name() {
        kernel_name.to_string_lossy().into_owned()
    } else {
        anyhow::bail!(tr_message!(
            "Invalid kernelspec directory: {path}",
            path = format_args!("{:?}", path)
        ));
    };

    if !fs.is_dir(path.as_path()).await {
        anyhow::bail!(tr_message!(
            "Not a directory: {path}",
            path = format_args!("{:?}", path)
        ));
    }

    let expected_kernel_json = path.join("kernel.json");
    let spec = fs.load(expected_kernel_json.as_path()).await?;
    let spec = serde_json::from_str::<JupyterKernelspec>(&spec)?;

    Ok(LocalKernelSpecification {
        name: kernel_name,
        path,
        kernelspec: spec,
    })
}

/// Read a directory of kernelspec directories
async fn read_kernels_dir(path: PathBuf, fs: &dyn Fs) -> Result<Vec<LocalKernelSpecification>> {
    let mut kernelspec_dirs = fs.read_dir(&path).await?;

    let mut valid_kernelspecs = Vec::new();
    while let Some(path) = kernelspec_dirs.next().await {
        match path {
            Ok(path) => {
                if fs.is_dir(path.as_path()).await
                    && let Ok(kernelspec) = read_kernelspec_at(path, fs).await
                {
                    valid_kernelspecs.push(kernelspec);
                }
            }
            Err(err) => log::warn!("Error reading kernelspec directory: {err:?}"),
        }
    }

    Ok(valid_kernelspecs)
}

pub async fn local_kernel_specifications(fs: Arc<dyn Fs>) -> Result<Vec<LocalKernelSpecification>> {
    let mut data_dirs = dirs::data_dirs();

    // Pick up any kernels from conda or conda environment
    if let Ok(conda_prefix) = env::var("CONDA_PREFIX") {
        let conda_prefix = PathBuf::from(conda_prefix);
        let conda_data_dir = conda_prefix.join("share").join("jupyter");
        data_dirs.push(conda_data_dir);
    }

    // Search for kernels inside the base python environment
    let command = util::command::new_command("python")
        .arg("-c")
        .arg("import sys; print(sys.prefix)")
        .output()
        .await;

    if let Ok(command) = command
        && command.status.success()
    {
        let python_prefix = String::from_utf8(command.stdout);
        if let Ok(python_prefix) = python_prefix {
            let python_prefix = PathBuf::from(python_prefix.trim());
            let python_data_dir = python_prefix.join("share").join("jupyter");
            data_dirs.push(python_data_dir);
        }
    }

    let kernel_dirs = data_dirs
        .iter()
        .map(|dir| dir.join("kernels"))
        .map(|path| read_kernels_dir(path, fs.as_ref()))
        .collect::<Vec<_>>();

    let kernel_dirs = futures::future::join_all(kernel_dirs).await;
    let kernel_dirs = kernel_dirs
        .into_iter()
        .filter_map(Result::ok)
        .flatten()
        .collect::<Vec<_>>();

    Ok(kernel_dirs)
}

#[cfg(test)]
mod test {
    use super::*;
    use std::path::PathBuf;

    use crate::kernels::MAX_OUTPUT_LINE_LENGTH;

    use gpui::TestAppContext;
    use project::FakeFs;
    use serde_json::json;

    /// What a kernel that printed `output` is explained with.
    async fn explained_with(output: &[u8], cx: &mut TestAppContext) -> String {
        let tail = KernelOutputTail::default();
        let stderr = futures::io::Cursor::new(output.to_vec());
        let stdout = None::<futures::io::Cursor<Vec<u8>>>;
        log_kernel_output(Some(stderr), stdout, tail.clone(), &cx.executor()).await;
        tail.explain(anyhow::anyhow!("error")).to_string()
    }

    #[gpui::test]
    async fn test_output_is_read_to_its_end(cx: &mut TestAppContext) {
        assert_eq!(
            explained_with(b"first\r\nnot \xff text\n\nlast", cx).await,
            "error\nfirst\nnot \u{fffd} text\n\nlast"
        );
    }

    #[gpui::test]
    async fn test_a_line_that_never_ends_is_split(cx: &mut TestAppContext) {
        let mut output = vec![b'x'; 2 * MAX_OUTPUT_LINE_LENGTH];
        output.push(b'y');

        let explained = explained_with(&output, cx).await;

        let lengths = explained.lines().skip(1).map(str::len).collect::<Vec<_>>();
        assert_eq!(lengths, [MAX_OUTPUT_LINE_LENGTH, MAX_OUTPUT_LINE_LENGTH, 1]);
    }

    #[gpui::test]
    async fn test_get_kernelspecs(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/jupyter",
            json!({
                ".zode": {
                    "settings.json": r#"{ "tab_size": 8 }"#,
                    "tasks.json": r#"[{
                        "label": "cargo check",
                        "command": "cargo",
                        "args": ["check", "--all"]
                    },]"#,
                },
                "kernels": {
                    "python": {
                        "kernel.json": r#"{
                            "display_name": "Python 3",
                            "language": "python",
                            "argv": ["python3", "-m", "ipykernel_launcher", "-f", "{connection_file}"],
                            "env": {}
                        }"#
                    },
                    "deno": {
                        "kernel.json": r#"{
                            "display_name": "Deno",
                            "language": "typescript",
                            "argv": ["deno", "run", "--unstable", "--allow-net", "--allow-read", "https://deno.land/std/http/file_server.ts", "{connection_file}"],
                            "env": {}
                        }"#
                    }
                },
            }),
        )
        .await;

        let mut kernels = read_kernels_dir(PathBuf::from("/jupyter/kernels"), fs.as_ref())
            .await
            .unwrap();

        kernels.sort_by(|a, b| a.name.cmp(&b.name));

        assert_eq!(
            kernels.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
            vec!["deno", "python"]
        );
    }
}

/// These start `/bin/sh` in place of a kernel: no Python and no Jupyter.
#[cfg(all(test, unix))]
// Real processes end in real time, which the test executor's clock does not follow.
#[allow(clippy::disallowed_methods)]
mod start_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;
    use std::time::Duration;

    use gpui::{TestAppContext, VisualTestContext};
    use project::FakeFs;

    use crate::kernels::test_support::{Listener, ThreadDispatcher, is_running, wait_until};

    fn shell_kernel(script: String) -> LocalKernelSpecification {
        LocalKernelSpecification {
            name: "shell".to_string(),
            path: PathBuf::from("/bin/sh"),
            kernelspec: JupyterKernelspec {
                argv: vec![
                    "/bin/sh".to_string(),
                    "-c".to_string(),
                    script,
                    "{connection_file}".to_string(),
                ],
                display_name: "shell".to_string(),
                language: "python".to_string(),
                interrupt_mode: None,
                metadata: None,
                env: None,
            },
        }
    }

    /// The id that a `shell_kernel` script writes to `file` when it starts.
    async fn started_process_id(file: &std::path::Path, cx: &VisualTestContext) -> u32 {
        let read = || std::fs::read_to_string(file).ok()?.trim().parse().ok();
        cx.run_until_parked();
        assert!(wait_until(|| read().is_some()).await, "the process starts");
        read().expect("a process id")
    }

    #[gpui::test]
    async fn test_a_kernel_that_exits_while_starting_says_why(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let fs = FakeFs::new(cx.executor());
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());

        let launch = cx.update(|window, cx| {
            NativeRunningKernel::new(
                shell_kernel("echo no module named ipykernel >&2; exit 3".to_string()),
                session.entity_id(),
                std::env::temp_dir(),
                fs,
                session.clone(),
                window,
                cx,
            )
        });
        let mut launch = launch.fuse();
        let deadline = async {
            smol::Timer::after(Duration::from_secs(20)).await;
        }
        .fuse();
        futures::pin_mut!(deadline);
        let result = futures::select_biased! {
            result = launch => result,
            _ = deadline => panic!("the kernel is still starting"),
        };

        let error = match result {
            Ok(_) => panic!("a kernel that exited is not running"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("exited before it was ready"), "{error}");
        assert!(error.contains("no module named ipykernel"), "{error}");
    }

    #[gpui::test]
    async fn test_a_cancelled_launch_leaves_nothing_behind(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let fs = FakeFs::new(cx.executor());
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let directory = tempfile::tempdir().expect("a temporary directory");
        let process_id_file = directory.path().join("process-id");

        let launch = cx.update(|window, cx| {
            NativeRunningKernel::new(
                shell_kernel(format!(
                    "echo $$ > '{}'; exec sleep 600",
                    process_id_file.display()
                )),
                session.entity_id(),
                std::env::temp_dir(),
                fs,
                session.clone(),
                window,
                cx,
            )
        });
        let process_id = started_process_id(&process_id_file, cx).await;

        let weak_session = session.downgrade();
        drop(session);
        cx.update(|_, _| {});
        assert!(
            weak_session.upgrade().is_none(),
            "a starting kernel does not keep its session alive"
        );

        drop(launch);
        cx.run_until_parked();
        assert!(
            wait_until(|| !is_running(process_id)).await,
            "the process is killed"
        );
    }

    #[gpui::test]
    async fn test_quitting_stops_a_starting_kernel(cx: &mut TestAppContext) {
        async_dispatcher::set_dispatcher(ThreadDispatcher);
        cx.executor().allow_parking();
        let fs = FakeFs::new(cx.executor());
        // Quitting frees the window's context, so it has to go through the other one.
        let app = cx.clone();
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let directory = tempfile::tempdir().expect("a temporary directory");
        let process_id_file = directory.path().join("process-id");
        // Held to the end, as quitting does not run what dropping it would.
        let _launch = cx.update(|window, cx| {
            NativeRunningKernel::new(
                shell_kernel(format!(
                    "echo $$ > '{}'; exec sleep 600",
                    process_id_file.display()
                )),
                session.entity_id(),
                std::env::temp_dir(),
                fs,
                session.clone(),
                window,
                cx,
            )
        });
        let process_id = started_process_id(&process_id_file, cx).await;
        // A launch that spins keeps `run_until_parked` from returning until the
        // stand-in has ended by itself, and then there is nothing left to kill.
        assert!(is_running(process_id), "the stand-in is still starting");

        app.quit();

        assert!(
            wait_until(|| !is_running(process_id)).await,
            "the process is killed"
        );
    }

    #[gpui::test]
    async fn test_a_kernel_that_exits_cleanly_is_reported(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let session = cx.new(|_| Listener::default());
        let weak_session = session.downgrade();

        cx.update(|window, cx| {
            window.spawn(cx, async move |cx| {
                let exit = futures::future::ready(Ok(ExitStatus::from_raw(0)));
                watch_kernel_exit(exit, weak_session, cx).await;
            })
        })
        .await;

        session.read_with(cx, |session, _| assert_eq!(session.errors.len(), 1));
    }
}
