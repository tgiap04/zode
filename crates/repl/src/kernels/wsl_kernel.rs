use super::{
    ConnectionFile, KERNEL_CONNECT_TIMEOUT, KernelOutputTail, KernelSession, KernelSockets,
    KernelSpecification, RunningKernel, StartingProcess, WslKernelSpecification,
    build_python_exec_shell_script, connect_unless_exited, describe_json_error, read_output_lines,
    start_kernel_tasks, watch_kernel_exit,
};
use anyhow::{Context as _, Result};
use futures::{
    AsyncRead, FutureExt as _, TryFutureExt as _,
    channel::mpsc::{self},
};
use gpui::{App, BackgroundExecutor, Entity, EntityId, Task, Window};
use i18n::{mark, tr_message};
use jupyter_protocol::{
    ExecutionState, JupyterMessage, KernelInfoReply,
    connection_info::{ConnectionInfo, Transport},
};
use project::Fs;
use runtimelib::dirs;
use smol::net::TcpListener;
use std::{
    fmt::Debug,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use uuid::Uuid;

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

pub struct WslRunningKernel {
    pub process: util::command::Child,
    _connection_file: ConnectionFile,
    _process_status_task: Option<Task<()>>,
    _kernel_tasks: Task<()>,
    pub working_directory: PathBuf,
    pub request_tx: mpsc::Sender<JupyterMessage>,
    pub stdin_tx: mpsc::Sender<JupyterMessage>,
    pub execution_state: ExecutionState,
    pub kernel_info: Option<KernelInfoReply>,
}

impl Debug for WslRunningKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WslRunningKernel")
            .field("process", &self.process)
            .finish()
    }
}

fn quote_posix_shell_arguments(arguments: &[String]) -> Result<String> {
    let mut quoted_arguments = Vec::with_capacity(arguments.len());
    for argument in arguments {
        let quoted = shlex::try_quote(argument).map(|quoted| quoted.into_owned())?;
        quoted_arguments.push(quoted);
    }
    Ok(quoted_arguments.join(" "))
}

impl WslRunningKernel {
    pub fn new<S: KernelSession + 'static>(
        kernel_specification: WslKernelSpecification,
        entity_id: EntityId,
        working_directory: PathBuf,
        fs: Arc<dyn Fs>,
        session: Entity<S>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Box<dyn RunningKernel>>> {
        let session = session.downgrade();
        window.spawn(cx, async move |cx| {
            // For WSL2, we need to get the WSL VM's IP address to connect to it
            // because WSL2 runs in a lightweight VM with its own network namespace.
            // The kernel will bind to 127.0.0.1 inside WSL, and we connect to localhost.
            // WSL2 localhost forwarding handles the rest.
            let bind_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

            // Use 127.0.0.1 and rely on WSL 2 localhost forwarding.
            // This avoids issues where the VM IP is unreachable or binding fails on Windows.
            let connect_ip = "127.0.0.1".to_string();

            let ports = peek_ports(bind_ip).await?;

            let connection_info = ConnectionInfo {
                transport: Transport::TCP,
                ip: bind_ip.to_string(),
                stdin_port: ports[0],
                control_port: ports[1],
                hb_port: ports[2],
                shell_port: ports[3],
                iopub_port: ports[4],
                signature_scheme: "hmac-sha256".to_string(),
                key: uuid::Uuid::new_v4().to_string(),
                kernel_name: Some(format!("zed-wsl-{}", kernel_specification.name)),
            };

            let runtime_dir = dirs::runtime_dir();
            fs.create_dir(&runtime_dir)
                .await
                .with_context(|| format!("Failed to create jupyter runtime dir {runtime_dir:?}"))?;
            let connection_path = runtime_dir.join(format!("kernel-zed-wsl-{entity_id}.json"));
            let connection_file =
                ConnectionFile::write(connection_path, &connection_info, fs.as_ref()).await?;

            // Convert connection_path to WSL path
            // yeah we can't assume this is available on WSL.
            // running `wsl -d <distro> wslpath -u <windows_path>`
            let mut wslpath_cmd = util::command::new_command("wsl");

            // On Windows, passing paths with backslashes to wsl.exe can sometimes cause
            // escaping issues or be misinterpreted. Converting to forward slashes is safer
            // and often accepted by wslpath.
            let connection_path_str = connection_file.path().to_string_lossy().replace('\\', "/");

            wslpath_cmd
                .arg("-d")
                .arg(&kernel_specification.distro)
                .arg("wslpath")
                .arg("-u")
                .arg(&connection_path_str);

            let output = wslpath_cmd.output().await?;
            if !output.status.success() {
                anyhow::bail!(tr_message!("Failed to convert path to WSL path: {output}", output = format_args!("{:?}", output)));
            }
            let wsl_connection_path = String::from_utf8_lossy(&output.stdout).trim().to_string();

            // Construct the kernel command
            // The kernel spec argv might have absolute paths valid INSIDE WSL.
            // We need to run inside WSL.
            // `wsl -d <distro> --exec <argv0> <argv1> ...`
            // But we need to replace {connection_file} with wsl_connection_path.

            anyhow::ensure!(!kernel_specification.kernelspec.argv.is_empty(), tr_message!("Empty argv in kernelspec {name}", name = kernel_specification.name));

            let working_directory_str = working_directory.to_string_lossy().replace('\\', "/");

            let wsl_working_directory = if working_directory_str.starts_with('/') {
                // If path starts with /, assume it is already a WSL path (e.g. /home/user)
                Some(working_directory_str)
            } else {
                let mut wslpath_wd_cmd = util::command::new_command("wsl");
                wslpath_wd_cmd
                    .arg("-d")
                    .arg(&kernel_specification.distro)
                    .arg("wslpath")
                    .arg("-u")
                    .arg(&working_directory_str);

                let wd_output = wslpath_wd_cmd.output().await;
                if let Ok(output) = wd_output {
                    if output.status.success() {
                        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            // If we couldn't convert the working directory or it's a temp directory,
            // and the kernel spec uses a relative path (like .venv/bin/python),
            // we need to handle this better. For now, let's use the converted path
            // if available, otherwise we'll rely on WSL's default home directory.

            let mut cmd = util::command::new_command("wsl");
            cmd.arg("-d").arg(&kernel_specification.distro);

            // Set CWD for the host process to a safe location to avoid "Directory name is invalid"
            // if the project root is a path not supported by Windows CWD (e.g. UNC path for some tools).
            cmd.current_dir(std::env::temp_dir());

            if let Some(wd) = wsl_working_directory.as_ref() {
                cmd.arg("--cd").arg(wd);
            }

            // Build the command to run inside WSL
            // We use bash -lc to run in a login shell for proper environment setup
            let mut kernel_args: Vec<String> = Vec::new();

            let resolved_argv: Vec<String> = kernel_specification
                .kernelspec
                .argv
                .iter()
                .map(|arg| {
                    if arg == "{connection_file}" {
                        wsl_connection_path.clone()
                    } else {
                        arg.clone()
                    }
                })
                .collect();

            let executable = resolved_argv.first().map(String::as_str);
            let needs_python_resolution = executable.map_or(false, |executable| {
                executable == "python" || executable == "python3" || !executable.starts_with('/')
            });

            let mut env_assignments: Vec<String> = Vec::new();
            if let Some(env) = &kernel_specification.kernelspec.env {
                env_assignments.reserve(env.len());
                for (key, value) in env {
                    let assignment = format!("{key}={value}");
                    let assignment = shlex::try_quote(&assignment)
                        .map(|quoted| quoted.into_owned())?;
                    env_assignments.push(assignment);
                }

                if !env_assignments.is_empty() {
                    kernel_args.push("env".to_string());
                    kernel_args.extend(env_assignments.iter().cloned());
                }
            }

            kernel_args.extend(resolved_argv.iter().cloned());

            let shell_command = if needs_python_resolution {
                let rest_args: Vec<String> = resolved_argv.iter().skip(1).cloned().collect();
                let arg_string = quote_posix_shell_arguments(&rest_args)?;
                let set_env_command = if env_assignments.is_empty() {
                    String::new()
                } else {
                    format!("export {}; ", env_assignments.join(" "))
                };

                let cd_command = if let Some(wd) = wsl_working_directory.as_ref() {
                    let quoted_wd = shlex::try_quote(wd)
                        .map(|quoted| quoted.into_owned())?;
                    format!("cd {quoted_wd} && ")
                } else {
                    String::new()
                };

                build_python_exec_shell_script(&arg_string, &cd_command, &set_env_command)
            } else {
                let args_string = quote_posix_shell_arguments(&resolved_argv)?;

                let cd_command = if let Some(wd) = wsl_working_directory.as_ref() {
                    let quoted_wd = shlex::try_quote(wd)
                        .map(|quoted| quoted.into_owned())?;
                    format!("cd {quoted_wd} && ")
                } else {
                    String::new()
                };

                let env_prefix_inline = if !env_assignments.is_empty() {
                    format!("env {} ", env_assignments.join(" "))
                } else {
                    String::new()
                };

                format!("{cd_command}exec {env_prefix_inline}{args_string}")
            };

            cmd.arg("bash")
                .arg("-l")
                .arg("-c")
                .arg(&shell_command);

            let process = cmd
                .stdout(util::command::Stdio::piped())
                .stderr(util::command::Stdio::piped())
                .stdin(util::command::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .context(mark("failed to start the kernel process"))?;
            let process = StartingProcess::new(process, |process| { process.kill().ok(); }, cx);

            let session_id = Uuid::new_v4().to_string();

            let mut client_connection_info = connection_info.clone();
            client_connection_info.ip = connect_ip.clone();

            // Give the kernel a moment to start and bind to ports.
            // WSL kernel startup can be slow, I am not sure if this is because of my testing environment
            // or inherent to WSL. We can improve this later with better readiness checks.
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let mut process = process
                .into_running()
                .context(mark("the kernel process is gone"))?;

            match process.try_status() {
                Ok(Some(status)) => {
                    return Err(early_exit_error(
                        status,
                        process.stderr.take(),
                        process.stdout.take(),
                        cx.background_executor(),
                    )
                    .await);
                }
                Ok(None) => {}
                Err(_) => {}
            }

            let stderr = process.stderr.take();
            let output = KernelOutputTail::default();
            cx.spawn({
                let output = output.clone();
                async move |_cx| {
                    read_output_lines(stderr, |line| {
                        log::warn!("wsl kernel stderr: {line}");
                        output.push(line);
                    })
                    .await
                }
            })
            .detach();

            // `status` closes the input it finds, so keep it out of the way until
            // the kernel is up.
            let input = process.stdin.take();
            let mut exit = Box::pin(process.status()).fuse();
            let stdout = process.stdout.take();
            let process = StartingProcess::new(process, |process| { process.kill().ok(); }, cx);
            let timeout = cx.background_executor().timer(KERNEL_CONNECT_TIMEOUT);
            let connect = KernelSockets::connect(&client_connection_info, &session_id)
                .map_err(|error| {
                    error.context(mark("Is `ipykernel` installed in the WSL environment? Try running `pip install ipykernel` inside your WSL distribution."))
                });
            let sockets = connect_unless_exited(connect, &mut exit, timeout)
                .await
                .map_err(|error| output.explain(error))?;
            drop(input);

            let (request_tx, stdin_tx, kernel_tasks) =
                start_kernel_tasks(session.clone(), sockets, cx);

            cx.spawn(async move |_cx| read_output_lines(stdout, drop).await)
                .detach();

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

/// Why a kernel that exited right after its start did so, with what it printed.
async fn early_exit_error(
    status: impl Debug,
    stderr: Option<impl AsyncRead + Unpin + Send + 'static>,
    stdout: Option<impl AsyncRead + Unpin + Send + 'static>,
    executor: &BackgroundExecutor,
) -> anyhow::Error {
    let tail = KernelOutputTail::default();
    // A task for each pipe, as for a native kernel.
    let errors = executor.spawn(read_output_lines(stderr, {
        let tail = tail.clone();
        move |line| {
            log::warn!("wsl kernel stderr: {line}");
            tail.push(line);
        }
    }));
    let printed = executor.spawn(read_output_lines(stdout, {
        let tail = tail.clone();
        move |line| tail.push(line)
    }));
    let error = anyhow::anyhow!(tr_message!(
        "WSL kernel process exited prematurely with status: {status}",
        status = format_args!("{:?}", status)
    ));
    let reading = async {
        futures::join!(errors, printed);
    };
    tail.explain_exit(error, reading, executor).await
}

impl WslRunningKernel {
    fn stop(&mut self) {
        self._process_status_task.take();
        self.request_tx.close_channel();
        self.process.kill().ok();
    }
}

impl RunningKernel for WslRunningKernel {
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

impl Drop for WslRunningKernel {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(serde::Deserialize)]
struct LocalKernelSpecsResponse {
    kernelspecs: std::collections::HashMap<String, LocalKernelSpec>,
}

#[derive(serde::Deserialize)]
struct LocalKernelSpec {
    spec: LocalKernelSpecContent,
}

#[derive(serde::Deserialize)]
struct LocalKernelSpecContent {
    argv: Vec<String>,
    display_name: String,
    language: String,
    interrupt_mode: Option<String>,
    env: Option<std::collections::HashMap<String, String>>,
    metadata: Option<std::collections::HashMap<String, serde_json::Value>>,
}

/// The kernels that `jupyter kernelspec list --json` printed in a distribution, or
/// what to log when that cannot be read. The text itself stays out of the log: a
/// kernel's `env` can hold tokens.
fn kernelspecs_from_json(distro: &str, json_str: &str) -> Result<Vec<KernelSpecification>, String> {
    // Use local permissive struct instead of strict KernelSpecsResponse from jupyter-protocol
    let specs_response =
        serde_json::from_str::<LocalKernelSpecsResponse>(json_str).map_err(|error| {
            format!(
                "wsl_kernel_specifications: the list of kernels cannot be read: {}",
                describe_json_error(&error)
            )
        })?;
    Ok(specs_response
        .kernelspecs
        .into_iter()
        .map(|(name, spec)| {
            KernelSpecification::WslRemote(WslKernelSpecification {
                name,
                kernelspec: jupyter_protocol::JupyterKernelspec {
                    argv: spec.spec.argv,
                    display_name: spec.spec.display_name,
                    language: spec.spec.language,
                    interrupt_mode: spec.spec.interrupt_mode,
                    env: spec.spec.env,
                    metadata: spec.spec.metadata,
                },
                distro: distro.to_string(),
            })
        })
        .collect())
}

pub async fn wsl_kernel_specifications(
    background_executor: BackgroundExecutor,
) -> Result<Vec<KernelSpecification>> {
    let output = util::command::new_command("wsl")
        .arg("-l")
        .arg("-q")
        .output()
        .await;

    if output.is_err() {
        return Ok(Vec::new());
    }

    let output = output.unwrap();
    if !output.status.success() {
        return Ok(Vec::new());
    }

    // wsl output is often UTF-16LE, but -l -q might be simpler or just ASCII compatible if not using weird charsets.
    // However, on Windows, wsl often outputs UTF-16LE.
    // We can try to detect or use from_utf16 if valid, or just use String::from_utf8_lossy and see.
    // Actually, `smol::process` on Windows might receive bytes that are UTF-16LE if wsl writes that.
    // But typically terminal output for wsl is UTF-16.
    // Let's try to parse as UTF-16LE if it looks like it (BOM or just 00 bytes).

    let stdout = output.stdout;
    let distros_str = if stdout.len() >= 2 && stdout[1] == 0 {
        // likely UTF-16LE
        let u16s: Vec<u16> = stdout
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(&stdout).to_string()
    };

    let distros: Vec<String> = distros_str
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();

    let tasks = distros.into_iter().map(|distro| {
        background_executor.spawn(async move {
            let output = util::command::new_command("wsl")
                .arg("-d")
                .arg(&distro)
                .arg("bash")
                .arg("-l")
                .arg("-c")
                .arg("jupyter kernelspec list --json")
                .output()
                .await;

            if let Ok(output) = output {
                if output.status.success() {
                    let json_str = String::from_utf8_lossy(&output.stdout);
                    match kernelspecs_from_json(&distro, &json_str) {
                        Ok(specifications) => return specifications,
                        Err(description) => log::error!("{description}"),
                    }
                } else {
                    log::error!("wsl_kernel_specifications command failed");
                }
            } else if let Err(e) = output {
                log::error!("wsl_kernel_specifications command execution failed: {}", e);
            }

            Vec::new()
        })
    });

    let specs: Vec<_> = futures::future::join_all(tasks)
        .await
        .into_iter()
        .flatten()
        .collect();

    Ok(specs)
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui::TestAppContext;
    use std::{pin::Pin, task::Poll, time::Duration};

    #[test]
    fn test_kernelspecs_that_cannot_be_read_are_not_logged() {
        let kernelspecs = r#"{"kernelspecs": {"python3": {"spec": {
            "argv": ["python3", "-m", "ipykernel_launcher", "-f", "{connection_file}"],
            "display_name": "Python 3",
            "language": "python",
            "env": {"API_TOKEN": "the user's secret"}
        }}}}"#;

        let specifications =
            kernelspecs_from_json("Ubuntu", kernelspecs).expect("the kernels are read");
        assert_eq!(specifications.len(), 1);
        assert_eq!(specifications[0].name(), "Python 3");

        // What a login shell prints before the command's own output.
        let description = kernelspecs_from_json("Ubuntu", &format!("Welcome!\n{kernelspecs}"))
            .expect_err("a greeting is not JSON");
        assert!(!description.contains("secret"), "{description}");
        assert!(!description.contains("Welcome"), "{description}");
        assert!(description.contains("line 1 column 1"), "{description}");
    }

    /// The output of a process that has ended while a child of it keeps the pipe
    /// open: what is there arrives, and nothing ends it.
    struct HeldOpen(futures::io::Cursor<Vec<u8>>);

    impl AsyncRead for HeldOpen {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut std::task::Context<'_>,
            buffer: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            match Pin::new(&mut self.0).poll_read(context, buffer) {
                Poll::Ready(Ok(0)) => Poll::Pending,
                read => read,
            }
        }
    }

    fn held_open(output: impl Into<Vec<u8>>) -> Option<HeldOpen> {
        Some(HeldOpen(futures::io::Cursor::new(output.into())))
    }

    #[gpui::test]
    async fn test_an_early_exit_is_reported_while_the_output_is_held_open(cx: &mut TestAppContext) {
        let executor = cx.executor();
        let report = cx.update(|cx| {
            cx.spawn(async move |cx| {
                let executor = cx.background_executor().clone();
                let error = early_exit_error(
                    "exit status: 3",
                    held_open("no module named ipykernel\n"),
                    held_open("a greeting\n"),
                    &executor,
                )
                .await;
                format!("{error:#}")
            })
        });
        cx.run_until_parked();
        executor.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();

        let report = report.now_or_never().expect("the launch is still waiting");
        assert!(report.contains("exit status: 3"), "{report}");
        assert!(report.contains("no module named ipykernel"), "{report}");
        assert!(report.contains("a greeting"), "{report}");
    }

    #[gpui::test]
    async fn test_an_early_exit_reports_only_the_last_of_the_output(cx: &mut TestAppContext) {
        let printed: String = (0..1000).map(|line| format!("line {line};\n")).collect();
        let endless_line = [b"\xff".as_slice(), &vec![b'x'; 1024 * 1024]].concat();

        let many_lines = early_exit_error(
            "status",
            Some(futures::io::Cursor::new(printed.into_bytes())),
            None::<futures::io::Empty>,
            &cx.executor(),
        )
        .await;
        let one_line = early_exit_error(
            "status",
            None::<futures::io::Empty>,
            Some(futures::io::Cursor::new(endless_line)),
            &cx.executor(),
        )
        .await;
        let silent = early_exit_error(
            "status",
            None::<futures::io::Empty>,
            None::<futures::io::Empty>,
            &cx.executor(),
        )
        .await;

        let many_lines = format!("{many_lines:#}");
        assert!(many_lines.contains("line 999;"), "{many_lines}");
        assert!(!many_lines.contains("line 0;"), "{}", many_lines.len());
        let one_line = format!("{one_line:#}");
        assert!(one_line.len() < 512 * 1024, "{}", one_line.len());
        assert!(one_line.ends_with('x'));
        assert_eq!(
            format!("{silent:#}"),
            "WSL kernel process exited prematurely with status: \"status\""
        );
    }
}
