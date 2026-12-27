//! How each built-in agent's CLI runs one prompt and prints the answer, for
//! work that wants a reply rather than a session -- writing a commit message.
//!
//! The flags were read from each CLI's own `--help` (December 2026: Claude Code
//! 2.1, Codex 0.177, Copilot CLI, opencode, Antigravity `agy`) and the prompt
//! channels tried by hand. They change between releases; the tests below pin
//! what this editor sends, not what a CLI accepts.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashMap;
use futures::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _};
use gpui::BackgroundExecutor;
use i18n::{Message, mark, tr_message};
use parking_lot::Mutex;
use util::ResultExt as _;

/// How a CLI takes the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptInput {
    /// Written to the process's stdin, after `stdin_argument` if there is one
    /// (Codex reads stdin only when told to with `-`).
    Stdin {
        stdin_argument: Option<&'static str>,
    },
    /// Passed as one argument, after `flag` if there is one.
    Argument { flag: Option<&'static str> },
}

/// Where a CLI leaves the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintOutput {
    Stdout,
    /// Written to a file named by `flag`; stdout carries progress instead.
    File {
        flag: &'static str,
    },
}

/// One CLI's print mode.
///
/// `args` keep the CLI from acting on anything: no tools, a read-only sandbox,
/// or a planning mode, whichever the CLI has. That is the second guard. The
/// first is that the run's working directory is an empty temporary one, so a
/// CLI with no such flag (opencode) still has nothing of the user's to touch.
#[derive(Clone, Copy, Debug)]
pub struct PrintMode {
    pub args: &'static [&'static str],
    /// Whether `args` and `env` take away every tool that could read or send
    /// something outside the prompt: files elsewhere on the machine, the web,
    /// MCP servers. A diff can carry text written to talk the agent into
    /// copying a secret into the message, so where this is false the user is
    /// told to read the message before committing it.
    pub locked_down: bool,
    /// Set in the CLI's environment, for a guard it has no flag for.
    pub env: &'static [(&'static str, &'static str)],
    pub model_flag: &'static str,
    pub prompt: PromptInput,
    pub output: PrintOutput,
    /// How the CLI lists the models it takes.
    pub models: ModelListing,
}

/// A CLI command that prints the models the CLI takes, and how to read them.
///
/// The list comes from the installed CLI rather than from this editor, so it
/// follows the CLI's own updates and the user's account without a release here.
#[derive(Clone, Copy, Debug)]
pub struct ModelListing {
    pub args: &'static [&'static str],
    pub parse: fn(&str) -> Vec<String>,
}

/// The most of a listing's output read, in bytes. Codex's catalog is a few
/// hundred kilobytes of JSON.
const LISTING_LIMIT: usize = 4 * 1024 * 1024;

/// What to run: the arguments after the binary, and what to write to stdin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintInvocation {
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub output_file: Option<PathBuf>,
}

impl PrintMode {
    /// The invocation for `prompt`, with `model` when one is set.
    ///
    /// `output_file` is only used by a CLI that writes its answer to a file.
    /// A model that starts with `-` is refused: the CLI would read it as a
    /// flag of its own, one that could switch its guards off.
    pub fn invocation(
        &self,
        model: Option<&str>,
        prompt: &str,
        output_file: &Path,
    ) -> Result<PrintInvocation> {
        let mut args: Vec<String> = self.args.iter().map(|arg| arg.to_string()).collect();
        if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
            if model.starts_with('-') {
                bail!(tr_message!(
                    "the commit message model `{model}` is not a model name: it starts with `-`",
                    model
                ));
            }
            args.push(self.model_flag.to_string());
            args.push(model.to_string());
        }
        let output_file = match self.output {
            PrintOutput::Stdout => None,
            PrintOutput::File { flag } => {
                args.push(flag.to_string());
                args.push(output_file.to_string_lossy().into_owned());
                Some(output_file.to_path_buf())
            }
        };
        let stdin = match self.prompt {
            PromptInput::Stdin { stdin_argument } => {
                args.extend(stdin_argument.map(str::to_string));
                Some(prompt.to_string())
            }
            PromptInput::Argument { flag } => {
                args.extend(flag.map(str::to_string));
                args.push(prompt.to_string());
                None
            }
        };
        Ok(PrintInvocation {
            args,
            stdin,
            output_file,
        })
    }
}

/// How much of a failing CLI's stderr an error quotes: enough for "not logged
/// in" or a missing model, not a page of stack trace.
const STDERR_TAIL: usize = 600;

/// The most of stderr kept while a CLI runs: only its end is ever quoted, and
/// a CLI logging without end must not grow this process with it.
const STDERR_KEPT: usize = 64 * 1024;

/// The most of an answer accepted. A commit message is a few hundred bytes;
/// past this the CLI is printing something else, and the rest would only
/// travel to a remote client to be thrown away.
pub const ANSWER_LIMIT: usize = 64 * 1024;

/// How long the CLI's output is still read once the CLI itself has exited. A
/// process it started, such as a telemetry daemon, can hold the pipes open for
/// as long as it lives; its output is not the answer.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// The process groups of the runs going on now, so that quitting can end them:
/// a CLI in a group of its own gets no hang-up when the app or the remote
/// server goes, and would run on with nobody to read its answer.
static RUNNING_GROUPS: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// Kills every print run and model listing going on now. For quitting.
pub fn kill_running_print_runs() {
    let groups: Vec<u32> = RUNNING_GROUPS.lock().iter().copied().collect();
    for group in groups {
        kill_group(group);
    }
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn kill_group(group: u32) {
    #[cfg(unix)]
    if let Ok(group) = i32::try_from(group) {
        // SAFETY: `killpg` takes plain integers; a group that has already
        // gone answers ESRCH, which is the outcome wanted.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
}

/// Kills the run's whole process group when dropped: the CLI and whatever it
/// started. Several of these CLIs are wrappers (an npm shim, a node script)
/// around the process doing the work, and killing only the one spawned would
/// leave that running on after a Stop.
struct ProcessGroup(u32);

impl ProcessGroup {
    fn new(group: u32) -> Self {
        RUNNING_GROUPS.lock().insert(group);
        Self(group)
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        kill_group(self.0);
        RUNNING_GROUPS.lock().remove(&self.0);
    }
}

/// Kills every process in it when dropped: Windows has no process groups to
/// signal, so the CLI is put in a job object, which its children join too.
#[cfg(windows)]
pub struct JobObject(windows::Win32::Foundation::HANDLE);

// SAFETY: a job's handle belongs to the process, not to the thread that made it.
#[cfg(windows)]
unsafe impl Send for JobObject {}

#[cfg(windows)]
impl JobObject {
    pub fn holding(child: &impl std::os::windows::io::AsRawHandle) -> Result<Self> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: the handles passed are ones this function owns or borrows for
        // the call; the limits struct outlives the call that reads it.
        unsafe {
            let job = Self(CreateJobObjectW(None, windows::core::PCWSTR::null())?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                u32::try_from(std::mem::size_of_val(&limits))?,
            )?;
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))?;
            Ok(job)
        }
    }

    /// Lets what is still in it live on.
    pub fn release(self) -> Result<()> {
        use windows::Win32::System::JobObjects::{
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the handle is this struct's own, and the limits struct outlives
        // the call that reads it.
        unsafe {
            SetInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                u32::try_from(std::mem::size_of_val(&limits))?,
            )?;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own, closed once.
        unsafe {
            windows::Win32::Foundation::CloseHandle(self.0).log_err();
        }
    }
}

/// Whether `binary` is a Windows batch file, as npm installs CLIs. `cmd.exe`
/// cannot be handed a multi-line argument safely, so a prompt passed as one
/// would fail to start, or be cut off.
fn is_batch_file(binary: &Path) -> bool {
    binary
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

/// Runs `binary` with `invocation` in `working_directory` and returns its
/// answer, trimmed.
///
/// The process is killed if the returned future is dropped, which is how a
/// caller cancels or times it out.
pub async fn run_print(
    binary: &Path,
    invocation: PrintInvocation,
    environment: HashMap<String, String>,
    working_directory: &Path,
    executor: &BackgroundExecutor,
) -> Result<String> {
    if cfg!(windows) && invocation.stdin.is_none() && is_batch_file(binary) {
        bail!(tr_message!(
            "{binary} is installed as a batch file, which cannot be given a prompt this long; \
             choose another agent for commit messages",
            binary = binary.display()
        ));
    }
    let output = run_captured(
        binary,
        &invocation.args,
        environment,
        working_directory,
        invocation.stdin,
        ANSWER_LIMIT,
        mark("answer"),
        executor,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(tr_message!(
            "the agent CLI exited with {status}: {stderr}",
            status = output.status,
            stderr = stderr_tail(&stderr)
        ));
    }
    if let Some(written) = output.prompt_written {
        written.context(mark("could not send the prompt to the agent CLI"))?;
    }

    let answer = match &invocation.output_file {
        Some(file) => read_answer_file(file).await?,
        None => String::from_utf8_lossy(&output.stdout).into_owned(),
    };
    let answer = answer.trim();
    if answer.is_empty() {
        return Err(anyhow!(tr_message!(
            "the agent CLI printed no answer: {stderr}",
            stderr = stderr_tail(&stderr)
        )));
    }
    Ok(answer.to_string())
}

async fn read_answer_file(file: &Path) -> Result<String> {
    let reader = smol::fs::File::open(file)
        .await
        .context(mark("the agent CLI wrote no answer file"))?;
    let mut answer = Vec::new();
    let within_limit = read_up_to(reader, &mut answer, ANSWER_LIMIT)
        .await
        .context(mark("could not read the agent CLI's answer file"))?;
    if !within_limit {
        bail!(tr_message!(
            "the agent CLI's answer is too long: more than {answer_limit} KB",
            answer_limit = ANSWER_LIMIT / 1024
        ));
    }
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

/// What a finished CLI left: its exit status, its stdout, the end of its
/// stderr, and whether the prompt got through when it was given one.
struct CapturedOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    prompt_written: Option<Result<()>>,
}

/// Runs `binary` with `args`, writing `prompt` to its stdin, and keeps at most
/// `stdout_limit` bytes of its stdout: past that it is killed, and the run is
/// an error naming `output_name`.
///
/// Waiting for the pipes to close is not enough to know the CLI is done: a
/// process it left behind can hold them open. So its exit is waited on too,
/// and once it has exited the pipes get [`EXIT_GRACE`] to drain.
async fn run_captured(
    binary: &Path,
    args: &[impl AsRef<std::ffi::OsStr>],
    environment: HashMap<String, String>,
    working_directory: &Path,
    prompt: Option<String>,
    stdout_limit: usize,
    output_name: &str,
    executor: &BackgroundExecutor,
) -> Result<CapturedOutput> {
    let mut command = cli_command(binary);
    command
        .args(args)
        .envs(environment)
        .current_dir(working_directory)
        .stdin(if prompt.is_some() {
            util::command::Stdio::piped()
        } else {
            util::command::Stdio::null()
        })
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .with_context(|| tr_message!("could not start {binary}", binary = binary.display()))?;
    let _group = ProcessGroup::new(child.id());
    // Without the job only the CLI itself is killed, so a failure is logged
    // rather than refusing to run.
    #[cfg(windows)]
    let _job = JobObject::holding(&child)
        .context(mark("could not put the agent CLI in a job object"))
        .log_err();

    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .context(mark("the agent CLI has no stdout to read"))?;
    let stderr = child
        .stderr
        .take()
        .context(mark("the agent CLI has no stderr to read"))?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut prompt_written = None;
    let status = StableWaker::new(async {
        // Written while the output is read, not before: a CLI that starts
        // printing before it has read all of a long prompt would otherwise
        // fill its stdout pipe and stop, waiting on a reader that is still
        // writing.
        let write_prompt = async move {
            if let (Some(mut stdin), Some(prompt)) = (stdin, prompt) {
                stdin.write_all(prompt.as_bytes()).await?;
                stdin.close().await?;
            }
            anyhow::Ok(())
        }
        .fuse();
        let read_stdout = read_up_to(stdout, &mut stdout_bytes, stdout_limit).fuse();
        let read_stderr = read_tail(stderr, &mut stderr_bytes, STDERR_KEPT).fuse();
        let exited = child.status().fuse();
        let grace = futures::future::Fuse::terminated();
        futures::pin_mut!(write_prompt, read_stdout, read_stderr, exited, grace);

        let mut status = None;
        let mut stdout_done = false;
        let mut stderr_done = false;
        loop {
            futures::select! {
                written = write_prompt => prompt_written = Some(written),
                within_limit = read_stdout => {
                    if !within_limit.context(mark("could not read the agent CLI's output"))? {
                        bail!(
                            tr_message!("the agent CLI's {output_name} is too long: more than {stdout_limit} KB", output_name = Message::from(output_name), stdout_limit = stdout_limit / 1024));
                    }
                    stdout_done = true;
                }
                read = read_stderr => {
                    read.context(mark("could not read the agent CLI's stderr")).log_err();
                    stderr_done = true;
                }
                exit = exited => {
                    status = Some(exit.context(mark("the agent CLI did not finish"))?);
                    grace.set(executor.timer(EXIT_GRACE).fuse());
                }
                _ = grace => break,
                complete => break,
            }
            if status.is_some() && stdout_done && stderr_done {
                break;
            }
        }
        status.context(mark("the agent CLI did not finish"))
    })
    .await?;
    let keep_from = stderr_bytes.len().saturating_sub(STDERR_KEPT);
    stderr_bytes.drain(..keep_from);
    Ok(CapturedOutput {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        prompt_written,
    })
}

/// Polls `F` with one waker that never changes, which forwards to the waker of
/// the latest poll.
///
/// async-io wakes the waker it holds whenever a poll brings a different one.
/// GPUI's executors can hand a new waker to every poll, so the pipes and the
/// pidfd here would each wake the task as it polled them, and it would spin a
/// core for as long as the CLI ran.
struct StableWaker<F> {
    future: Pin<Box<F>>,
    forward: Arc<ForwardingWaker>,
    waker: std::task::Waker,
}

struct ForwardingWaker(Mutex<Option<std::task::Waker>>);

impl std::task::Wake for ForwardingWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Some(waker) = self.0.lock().as_ref() {
            waker.wake_by_ref();
        }
    }
}

impl<F: Future> StableWaker<F> {
    fn new(future: F) -> Self {
        let forward = Arc::new(ForwardingWaker(Mutex::new(None)));
        Self {
            future: Box::pin(future),
            waker: std::task::Waker::from(forward.clone()),
            forward,
        }
    }
}

impl<F: Future> Future for StableWaker<F> {
    type Output = F::Output;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<F::Output> {
        {
            let mut current = self.forward.0.lock();
            if !current
                .as_ref()
                .is_some_and(|waker| waker.will_wake(cx.waker()))
            {
                *current = Some(cx.waker().clone());
            }
        }
        let waker = self.waker.clone();
        self.future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
    }
}

impl<F> Unpin for StableWaker<F> {}

/// Reads `reader` to its end into `buffer`, unless it gives more than `limit`
/// bytes, where it stops. False when it stopped.
async fn read_up_to(
    reader: impl AsyncRead + Unpin,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<bool> {
    let past_limit = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(past_limit).read_to_end(buffer).await?;
    Ok(buffer.len() <= limit)
}

/// Reads `reader` to its end, keeping about the last `limit` bytes in `tail`.
async fn read_tail(
    mut reader: impl AsyncRead + Unpin,
    tail: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<()> {
    let mut chunk = [0; 8 * 1024];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        tail.extend_from_slice(&chunk[..read]);
        // Dropped in batches, so a long stream costs a copy per `limit` bytes
        // rather than one per read.
        if tail.len() > limit * 2 {
            tail.drain(..tail.len() - limit);
        }
    }
}

/// A command for `binary` in its own process group, so killing the group takes
/// the CLI's children with it.
#[cfg(target_os = "macos")]
fn cli_command(binary: &Path) -> util::command::Command {
    // The app's own `Command` on macOS, where waiting on a child through smol
    // can miss its exit; smol's elsewhere, which is what the app's is there.
    let mut command = util::command::new_command(binary);
    command.own_process_group();
    command
}

#[cfg(not(target_os = "macos"))]
fn cli_command(binary: &Path) -> smol::process::Command {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut command = util::command::new_std_command(binary);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(target_os = "linux")]
    end_with_this_process(&mut command);
    smol::process::Command::from(command)
}

/// Has Linux kill the CLI when this process dies, however it dies: a group of
/// its own gets no hang-up from the terminal or SSH session this process had,
/// and a `SIGKILL` here runs no quit handler. Linux sends the signal when the
/// thread that started the CLI ends; that is the foreground thread, which
/// lives as long as the process.
#[cfg(target_os = "linux")]
fn end_with_this_process(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    let parent = std::process::id();
    // SAFETY: the closure runs between fork and exec and makes only
    // async-signal-safe calls, allocating nothing.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // The parent may have died before the request was made, and the
            // CLI been handed to init already.
            if u32::try_from(libc::getppid()).ok() != Some(parent) {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// Runs `binary` with `listing`'s arguments and reads the models it prints.
///
/// Killed if the returned future is dropped, like [`run_print`].
pub async fn list_models(
    binary: &Path,
    listing: ModelListing,
    environment: HashMap<String, String>,
    working_directory: &Path,
    executor: &BackgroundExecutor,
) -> Result<Vec<String>> {
    let output = run_captured(
        binary,
        listing.args,
        environment,
        working_directory,
        None,
        LISTING_LIMIT,
        mark("model list"),
        executor,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(tr_message!(
            "the agent CLI exited with {status}: {stderr}",
            status = output.status,
            stderr = stderr_tail(&stderr)
        ));
    }
    let models = dedup_models((listing.parse)(&String::from_utf8_lossy(&output.stdout)));
    if models.is_empty() {
        bail!(tr_message!(
            "the agent CLI listed no models: {stderr}",
            stderr = stderr_tail(&stderr)
        ));
    }
    Ok(models)
}

/// Drops blanks and repeats, keeping the CLI's order.
fn dedup_models(models: Vec<String>) -> Vec<String> {
    let mut seen = collections::HashSet::default();
    models
        .into_iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty() && seen.insert(model.clone()))
        .collect()
}

/// Claude Code has no listing command; its `--help` names the aliases that
/// always mean the newest model of a family, which never go out of date.
/// `haiku` is one the help text does not happen to mention.
fn parse_claude_help(help: &str) -> Vec<String> {
    let mut models = Vec::new();
    let mut in_model_option = false;
    for line in help.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("--model ") {
            in_model_option = true;
        } else if in_model_option && trimmed.starts_with('-') {
            break;
        }
        if in_model_option {
            models.extend(
                line.split('\'')
                    .skip(1)
                    .step_by(2)
                    .filter(|word| is_model_name(word))
                    .map(str::to_string),
            );
        }
    }
    for alias in ["haiku", "sonnet", "opus"] {
        if !models.iter().any(|model| model == alias) {
            models.push(alias.to_string());
        }
    }
    models
}

/// Codex's model catalog, as JSON: the models its own picker lists, in its
/// order. Hidden ones are retired or internal.
fn parse_codex_catalog(catalog: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Catalog {
        models: Vec<Model>,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        slug: String,
        #[serde(default)]
        visibility: Option<String>,
        #[serde(default)]
        priority: Option<i64>,
    }
    let Ok(catalog) = serde_json::from_str::<Catalog>(catalog) else {
        return Vec::new();
    };
    let mut models: Vec<Model> = catalog
        .models
        .into_iter()
        .filter(|model| model.visibility.as_deref() != Some("hide"))
        .collect();
    models.sort_by_key(|model| model.priority.unwrap_or(i64::MAX));
    models.into_iter().map(|model| model.slug).collect()
}

/// Copilot's `help config` documents its `model` key with one quoted name per
/// line under it.
fn parse_copilot_config_help(help: &str) -> Vec<String> {
    let mut models = Vec::new();
    let mut in_model_key = false;
    for line in help.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("`model`:") {
            in_model_key = true;
            continue;
        }
        if !in_model_key {
            continue;
        }
        match trimmed
            .strip_prefix("- \"")
            .and_then(|rest| rest.strip_suffix('"'))
        {
            Some(model) => models.push(model.to_string()),
            None if trimmed.is_empty() && models.is_empty() => {}
            None => break,
        }
    }
    models
}

/// One model per line, the way `opencode models` and `agy models` print them.
/// Lines that are not a single name, such as a "Fetching…" banner, are skipped.
fn parse_model_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| is_model_name(line))
        .map(str::to_string)
        .collect()
}

fn is_model_name(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .any(|character| character.is_ascii_alphanumeric())
        && word
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_./:@[]".contains(character))
}

fn stderr_tail(stderr: &str) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        return "(nothing on stderr)".to_string();
    }
    match stderr.char_indices().rev().nth(STDERR_TAIL) {
        Some((start, _)) => format!("…{}", &stderr[start..]),
        None => stderr.to_string(),
    }
}

pub(crate) const CLAUDE_CODE_PRINT_MODE: PrintMode = PrintMode {
    // `--tools ""` takes every built-in tool away; `--no-session-persistence`
    // keeps the run out of `~/.claude/projects`, and so out of Agent History.
    // `--strict-mcp-config` with no `--mcp-config` loads no MCP server either.
    args: &[
        "-p",
        "--tools",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--output-format",
        "text",
    ],
    locked_down: true,
    env: &[],
    model_flag: "--model",
    prompt: PromptInput::Stdin {
        stdin_argument: None,
    },
    output: PrintOutput::Stdout,
    models: ModelListing {
        args: &["--help"],
        parse: parse_claude_help,
    },
};

pub(crate) const CODEX_PRINT_MODE: PrintMode = PrintMode {
    // The working directory is not a repository, which `exec` refuses
    // without `--skip-git-repo-check`. `--ephemeral` keeps the run, and the
    // diff in it, out of `~/.codex/sessions`.
    //
    // A read-only sandbox still lets the shell read any file, `~/.aws`
    // included, so the shell is switched off, and with it the tools that
    // reach outside: MCP servers, apps (connectors), plugins, web search and
    // the browser. Codex refuses a feature name it does not know, so only
    // ones its 0.177 `features list` shows are named.
    args: &[
        "exec",
        "--sandbox",
        "read-only",
        "--disable",
        "shell_tool",
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "browser_use",
        "--disable",
        "computer_use",
        "-c",
        "mcp_servers={}",
        "-c",
        "web_search=\"disabled\"",
        "--skip-git-repo-check",
        "--ephemeral",
    ],
    locked_down: true,
    env: &[],
    model_flag: "-m",
    prompt: PromptInput::Stdin {
        stdin_argument: Some("-"),
    },
    output: PrintOutput::File { flag: "-o" },
    models: ModelListing {
        args: &["debug", "models"],
        parse: parse_codex_catalog,
    },
};

pub(crate) const COPILOT_PRINT_MODE: PrintMode = PrintMode {
    // `-s` prints the answer alone, without the usage footer. Writing, the
    // shell and every URL are denied, which no allow rule in the user's
    // config overrides, and the built-in GitHub MCP server is not started.
    // Reading stays limited to the empty working directory. Not locked down:
    // MCP servers the user configured still load, and no flag takes them all
    // away without naming each.
    args: &[
        "-s",
        "--no-custom-instructions",
        "--disable-builtin-mcps",
        "--deny-tool=write",
        "--deny-tool=shell",
        "--deny-tool=url",
    ],
    locked_down: false,
    env: &[],
    model_flag: "--model",
    prompt: PromptInput::Argument { flag: Some("-p") },
    output: PrintOutput::Stdout,
    models: ModelListing {
        args: &["help", "config"],
        parse: parse_copilot_config_help,
    },
};

pub(crate) const OPENCODE_PRINT_MODE: PrintMode = PrintMode {
    // No flag takes opencode's tools away, so a configuration denying every
    // permission does, MCP tools included, and `--pure` keeps its plugins
    // from loading. Its banner goes to stderr.
    args: &["run", "--pure"],
    locked_down: true,
    env: &[("OPENCODE_CONFIG_CONTENT", r#"{"permission":{"*":"deny"}}"#)],
    model_flag: "-m",
    prompt: PromptInput::Argument { flag: None },
    output: PrintOutput::Stdout,
    models: ModelListing {
        args: &["models"],
        parse: parse_model_lines,
    },
};

pub(crate) const DROID_PRINT_MODE: PrintMode = PrintMode {
    // `droid exec` with no autonomy flag is read-only (0.137): it can read and
    // run read-only commands but not edit. That is not every tool taken away.
    // `--` before the prompt keeps a diff that starts with `-` from being read
    // as a flag; 0.137.1 takes it.
    args: &["exec", "--output-format", "text"],
    locked_down: false,
    env: &[],
    model_flag: "-m",
    prompt: PromptInput::Argument { flag: Some("--") },
    output: PrintOutput::Stdout,
    // `droid` 0.137 has no command that lists its models.
    models: ModelListing {
        args: &[],
        parse: no_models,
    },
};

pub(crate) const PI_PRINT_MODE: PrintMode = PrintMode {
    // `--no-tools` drops built-in and extension tools and `--no-mcp` the MCP
    // ones; the rest keeps the user's extensions, skills and context files
    // out of a one-off answer. `--` before the prompt keeps a diff that
    // starts with `-` from being read as a flag.
    args: &[
        "-p",
        "--no-tools",
        "--no-mcp",
        "--no-session",
        "--no-extensions",
        "--no-skills",
        "--no-context-files",
    ],
    locked_down: true,
    env: &[],
    model_flag: "--model",
    prompt: PromptInput::Argument { flag: Some("--") },
    output: PrintOutput::Stdout,
    models: ModelListing {
        args: &["--list-models", "--offline"],
        parse: parse_pi_models,
    },
};

fn no_models(_output: &str) -> Vec<String> {
    Vec::new()
}

/// `pi --list-models` prints a table, `provider  model  context ...`, under a
/// header row; `--model` takes `provider/model`.
fn parse_pi_models(output: &str) -> Vec<String> {
    output
        .lines()
        .skip_while(|line| !line.trim_start().starts_with("provider"))
        .skip(1)
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            Some(format!("{}/{}", columns.next()?, columns.next()?))
        })
        .collect()
}

pub(crate) const ANTIGRAVITY_PRINT_MODE: PrintMode = PrintMode {
    // `-p` takes the prompt as its value, so it has to come last: put before
    // `--mode` it swallows `--mode` as the prompt. Plan mode keeps it from
    // editing and `--sandbox` restricts its terminal, but neither is a list
    // of tools taken away: it can still read files and use its MCP servers,
    // and `agy` 1.5 has no flag that stops that.
    args: &[
        "--mode",
        "plan",
        "--sandbox",
        "--disable-slash-commands",
        "--output-format",
        "text",
    ],
    locked_down: false,
    env: &[],
    model_flag: "--model",
    prompt: PromptInput::Argument { flag: Some("-p") },
    output: PrintOutput::Stdout,
    models: ModelListing {
        args: &["models"],
        parse: parse_model_lines,
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_models_are_read_off_its_table_as_provider_slash_model() {
        let output = "provider      model          context  max-out\n\
                      openai-codex  gpt-6-sol      272K     128K\n\
                      anthropic     claude-sonnet  200K     64K\n";
        assert_eq!(
            parse_pi_models(output),
            ["openai-codex/gpt-6-sol", "anthropic/claude-sonnet"]
        );
        assert!(parse_pi_models("No models available\n").is_empty());
    }

    #[test]
    fn a_pi_prompt_that_looks_like_a_flag_stays_a_prompt() {
        let invocation = PI_PRINT_MODE
            .invocation(None, "--no-tools=false", Path::new("/unused"))
            .unwrap();
        let separator = invocation.args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(invocation.args[separator + 1], "--no-tools=false");
        assert_eq!(separator + 2, invocation.args.len());
    }

    #[test]
    fn droid_takes_the_prompt_after_a_separator_so_a_flag_stays_a_prompt() {
        assert_eq!(
            DROID_PRINT_MODE
                .invocation(Some("glm-4.6"), "--help", Path::new("/unused"))
                .expect("a valid invocation"),
            PrintInvocation {
                args: args(&[
                    "exec",
                    "--output-format",
                    "text",
                    "-m",
                    "glm-4.6",
                    "--",
                    "--help",
                ]),
                stdin: None,
                output_file: None,
            }
        );
    }

    struct CountingWaker(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn the_wrapped_future_sees_one_waker_and_wakes_the_latest() {
        let seen = Arc::new(Mutex::new(Vec::<std::task::Waker>::new()));
        let mut future = StableWaker::new({
            let seen = seen.clone();
            futures::future::poll_fn(move |cx| {
                seen.lock().push(cx.waker().clone());
                std::task::Poll::<()>::Pending
            })
        });
        let first = Arc::new(CountingWaker(Default::default()));
        let second = Arc::new(CountingWaker(Default::default()));
        for outer in [&first, &second] {
            let waker = std::task::Waker::from(outer.clone());
            assert!(
                Pin::new(&mut future)
                    .poll(&mut std::task::Context::from_waker(&waker))
                    .is_pending()
            );
        }

        let seen = seen.lock();
        assert_eq!(seen.len(), 2);
        assert!(
            seen[0].will_wake(&seen[1]),
            "a new outer waker must not reach the I/O sources"
        );
        seen[1].wake_by_ref();
        assert_eq!(first.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(second.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    fn invocation(mode: &PrintMode, model: Option<&str>) -> PrintInvocation {
        mode.invocation(model, "PROMPT", Path::new("/tmp/answer.txt"))
            .expect("a valid invocation")
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn claude_reads_the_prompt_from_stdin_with_no_tools_and_no_saved_session() {
        assert_eq!(
            invocation(&CLAUDE_CODE_PRINT_MODE, Some("haiku")),
            PrintInvocation {
                args: args(&[
                    "-p",
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--no-session-persistence",
                    "--output-format",
                    "text",
                    "--model",
                    "haiku",
                ]),
                stdin: Some("PROMPT".into()),
                output_file: None,
            }
        );
    }

    #[test]
    fn codex_runs_without_shell_mcp_or_web_and_writes_its_answer_to_a_file() {
        assert_eq!(
            invocation(&CODEX_PRINT_MODE, Some("gpt-5-mini")),
            PrintInvocation {
                args: args(&[
                    "exec",
                    "--sandbox",
                    "read-only",
                    "--disable",
                    "shell_tool",
                    "--disable",
                    "apps",
                    "--disable",
                    "plugins",
                    "--disable",
                    "browser_use",
                    "--disable",
                    "computer_use",
                    "-c",
                    "mcp_servers={}",
                    "-c",
                    "web_search=\"disabled\"",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "-m",
                    "gpt-5-mini",
                    "-o",
                    "/tmp/answer.txt",
                    "-",
                ]),
                stdin: Some("PROMPT".into()),
                output_file: Some(PathBuf::from("/tmp/answer.txt")),
            }
        );
    }

    #[test]
    fn copilot_denies_writing_the_shell_urls_and_its_builtin_mcp_server() {
        assert_eq!(
            invocation(&COPILOT_PRINT_MODE, None),
            PrintInvocation {
                args: args(&[
                    "-s",
                    "--no-custom-instructions",
                    "--disable-builtin-mcps",
                    "--deny-tool=write",
                    "--deny-tool=shell",
                    "--deny-tool=url",
                    "-p",
                    "PROMPT"
                ]),
                stdin: None,
                output_file: None,
            }
        );
    }

    #[test]
    fn opencode_takes_the_prompt_as_its_message() {
        assert_eq!(
            invocation(&OPENCODE_PRINT_MODE, Some("anthropic/claude-haiku")),
            PrintInvocation {
                args: args(&["run", "--pure", "-m", "anthropic/claude-haiku", "PROMPT"]),
                stdin: None,
                output_file: None,
            }
        );
        assert_eq!(
            OPENCODE_PRINT_MODE.env,
            [("OPENCODE_CONFIG_CONTENT", r#"{"permission":{"*":"deny"}}"#)],
            "every tool denied, since opencode has no flag for it"
        );
    }

    #[test]
    fn antigravity_puts_the_prompt_flag_last_in_a_sandboxed_plan_mode() {
        assert_eq!(
            invocation(&ANTIGRAVITY_PRINT_MODE, None),
            PrintInvocation {
                args: args(&[
                    "--mode",
                    "plan",
                    "--sandbox",
                    "--disable-slash-commands",
                    "--output-format",
                    "text",
                    "-p",
                    "PROMPT"
                ]),
                stdin: None,
                output_file: None,
            }
        );
    }

    #[test]
    fn only_the_clis_whose_every_reaching_tool_is_off_count_as_locked_down() {
        let locked: Vec<bool> = [
            CLAUDE_CODE_PRINT_MODE,
            CODEX_PRINT_MODE,
            COPILOT_PRINT_MODE,
            OPENCODE_PRINT_MODE,
            ANTIGRAVITY_PRINT_MODE,
        ]
        .iter()
        .map(|mode| mode.locked_down)
        .collect();
        assert_eq!(locked, [true, true, false, true, false]);
    }

    #[test]
    fn a_model_that_looks_like_a_flag_is_refused() {
        for model in ["--dangerously-skip-permissions", "  -c", "-"] {
            let error = CLAUDE_CODE_PRINT_MODE
                .invocation(Some(model), "PROMPT", Path::new("unused"))
                .expect_err("a flag is not a model");
            assert!(
                format!("{error:#}").contains("starts with `-`"),
                "{error:#}"
            );
        }
        assert!(
            CLAUDE_CODE_PRINT_MODE
                .invocation(Some(" claude-opus-4-1 "), "PROMPT", Path::new("unused"))
                .is_ok()
        );
    }

    /// A stand-in CLI: a shell script that does what `body` says.
    #[cfg(unix)]
    fn fake_cli(directory: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = directory.join("fake-agent");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn stdin_invocation(prompt: &str) -> PrintInvocation {
        invocation_with(&CLAUDE_CODE_PRINT_MODE, prompt, Path::new("unused"))
    }

    #[cfg(unix)]
    fn invocation_with(mode: &PrintMode, prompt: &str, output_file: &Path) -> PrintInvocation {
        mode.invocation(None, prompt, output_file)
            .expect("a valid invocation")
    }

    /// Runs `cli` as a print run with real processes, under the test's
    /// executor.
    #[cfg(unix)]
    async fn print(
        cx: &gpui::TestAppContext,
        cli: &Path,
        invocation: PrintInvocation,
        directory: &Path,
    ) -> Result<String> {
        cx.executor().allow_parking();
        run_print(
            cli,
            invocation,
            HashMap::default(),
            directory,
            &cx.executor(),
        )
        .await
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_print_run_gets_the_prompt_in_the_directory_it_is_given(
        cx: &mut gpui::TestAppContext,
    ) {
        let bin = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cli = fake_cli(bin.path(), "printf 'cwd=%s\\n' \"$PWD\"; cat");
        let answer = print(cx, &cli, stdin_invocation("Write a message"), work.path())
            .await
            .unwrap();
        let cwd = std::fs::canonicalize(work.path()).unwrap();
        assert_eq!(answer, format!("cwd={}\nWrite a message", cwd.display()));
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_failing_cli_is_reported_with_its_stderr(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(bin.path(), "echo 'Please run /login' >&2; exit 3");
        let error = print(cx, &cli, stdin_invocation("x"), bin.path())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("Please run /login"),
            "{error:#}"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_cli_that_prints_nothing_is_an_error(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(bin.path(), "cat >/dev/null; echo 'quota exceeded' >&2");
        let error = print(cx, &cli, stdin_invocation("x"), bin.path())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("quota exceeded"), "{error:#}");
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn only_the_end_of_a_long_stderr_is_kept(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            bin.path(),
            "cat >/dev/null; head -c 1000000 /dev/zero | tr '\\0' e >&2; echo ' not logged in' >&2; exit 1",
        );
        let error = print(cx, &cli, stdin_invocation("x"), bin.path())
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.ends_with("not logged in"), "{message}");
        assert!(message.len() < 2 * STDERR_TAIL, "{}", message.len());
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn an_answer_written_to_a_file_is_read_from_it(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        // Codex's shape: `-o <file> -`, progress on stdout, answer in the file.
        let cli = fake_cli(
            bin.path(),
            "while [ \"$1\" != \"-o\" ]; do shift; done; cat > \"$2\"; echo progress",
        );
        let invocation =
            invocation_with(&CODEX_PRINT_MODE, "Fix it", &bin.path().join("answer.txt"));
        let answer = print(cx, &cli, invocation, bin.path()).await.unwrap();
        assert_eq!(answer, "Fix it");
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn an_answer_past_the_limit_is_refused(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            bin.path(),
            "cat >/dev/null; head -c 200000 /dev/zero | tr '\\0' x",
        );
        let error = print(cx, &cli, stdin_invocation("x"), bin.path())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("answer is too long"),
            "{error:#}"
        );
    }

    /// A CLI printing without end is stopped once past the limit, rather than
    /// read until it is timed out.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_cli_printing_without_end_is_stopped_at_the_limit(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(bin.path(), "cat >/dev/null; yes");
        let error = print(cx, &cli, stdin_invocation("x"), bin.path())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("answer is too long"),
            "{error:#}"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn an_answer_file_past_the_limit_is_refused(cx: &mut gpui::TestAppContext) {
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            bin.path(),
            "while [ \"$1\" != \"-o\" ]; do shift; done; cat >/dev/null; \
             head -c 200000 /dev/zero | tr '\\0' x > \"$2\"",
        );
        let invocation = invocation_with(&CODEX_PRINT_MODE, "x", &bin.path().join("answer.txt"));
        let error = print(cx, &cli, invocation, bin.path()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("answer is too long"),
            "{error:#}"
        );
    }

    /// A process the CLI leaves behind holding its stdout, as a telemetry
    /// daemon would, does not keep the answer waiting for it.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_process_left_holding_stdout_does_not_hold_up_the_answer(
        cx: &mut gpui::TestAppContext,
    ) {
        let bin = tempfile::tempdir().unwrap();
        let pid_file = bin.path().join("pid");
        let cli = fake_cli(
            bin.path(),
            &format!(
                "cat >/dev/null; echo done; sleep 300 & echo $! > '{}'",
                pid_file.display()
            ),
        );
        cx.executor().allow_parking();
        let run =
            cx.executor().spawn({
                let executor = cx.executor();
                let invocation = stdin_invocation("x");
                let directory = bin.path().to_path_buf();
                async move {
                    run_print(&cli, invocation, HashMap::default(), &directory, &executor).await
                }
            });
        let mut run = std::pin::pin!(run);
        let mut answer: Option<Result<String>> = None;
        for _ in 0..500 {
            cx.executor().advance_clock(EXIT_GRACE);
            while cx.executor().tick() {}
            if let std::task::Poll::Ready(result) = futures::poll!(run.as_mut()) {
                answer = Some(result);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let answer = answer.expect("the answer came while the left-behind process lived");
        assert_eq!(answer.unwrap(), "done");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            wait_until_gone(pid.trim()),
            "the left-behind process outlived the run"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn dropping_a_print_run_kills_the_cli(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let bin = tempfile::tempdir().unwrap();
        let pid_file = bin.path().join("pid");
        let cli = fake_cli(
            bin.path(),
            // A wrapper, as an npm shim is: the process doing the work is a
            // child of the one spawned.
            &format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
        );
        let executor = cx.executor();
        let mut run = Box::pin(run_print(
            &cli,
            stdin_invocation("x"),
            HashMap::default(),
            bin.path(),
            &executor,
        ));
        // One poll starts the process; it then runs on its own.
        assert!(futures::poll!(run.as_mut()).is_pending());
        for _ in 0..500 {
            if pid_file.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim().to_string();
        assert!(
            !RUNNING_GROUPS.lock().is_empty(),
            "a running CLI's group is known, to kill on quit"
        );
        drop(run);

        assert!(
            wait_until_gone(&pid),
            "the CLI's child (pid {pid}) outlived the dropped run"
        );
    }

    #[cfg(unix)]
    fn wait_until_gone(pid: &str) -> bool {
        for _ in 0..200 {
            if !is_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[cfg(unix)]
    #[allow(
        clippy::disallowed_methods,
        reason = "a test waiting on `kill -0`, which returns at once"
    )]
    fn is_alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn a_blank_model_is_no_model() {
        assert_eq!(
            invocation(&CLAUDE_CODE_PRINT_MODE, Some("  ")),
            invocation(&CLAUDE_CODE_PRINT_MODE, None)
        );
    }

    fn strings(items: &[&str]) -> Vec<String> {
        args(items)
    }

    #[test]
    fn claude_offers_the_aliases_its_help_names_and_haiku() {
        let help = "  --fallback-model <model>   Models to fall back to when 'busy'\n\
                    \x20 --model <model>                       Model for the current session. Use an\n\
                    \x20                                       alias for the latest model (e.g.\n\
                    \x20                                       'fable', 'opus', or 'sonnet') or a\n\
                    \x20                                       model's full name.\n\
                    \x20 -n, --name <name>                     Set a display 'name'\n";
        assert_eq!(
            parse_claude_help(help),
            strings(&["fable", "opus", "sonnet", "haiku"])
        );
        assert_eq!(
            parse_claude_help(""),
            strings(&["haiku", "sonnet", "opus"]),
            "a help text that moved still leaves the aliases every version takes"
        );
    }

    #[test]
    fn codex_lists_its_visible_models_in_its_own_order() {
        let catalog = r#"{"models": [
            {"slug": "gpt-reserve", "visibility": "hide", "priority": 1},
            {"slug": "gpt-6-luna", "visibility": "list", "priority": 4},
            {"slug": "gpt-6-sol", "visibility": "list", "priority": 2},
            {"slug": "gpt-new", "priority": 9}
        ]}"#;
        assert_eq!(
            parse_codex_catalog(catalog),
            strings(&["gpt-6-sol", "gpt-6-luna", "gpt-new"])
        );
        assert!(parse_codex_catalog("not json").is_empty());
    }

    #[test]
    fn copilot_lists_the_names_under_its_model_key() {
        let help = "  `logLevel`: log level for CLI; defaults to \"default\".\n\
                    \n\
                    \x20 `model`: AI model to use for Copilot CLI; can be changed with /model.\n\
                    \x20   - \"claude-sonnet-5\"\n\
                    \x20   - \"gpt-5.6-luna\"\n\
                    \n\
                    \x20 `mouse`: whether to enable mouse support\n\
                    \x20   - \"on\"\n";
        assert_eq!(
            parse_copilot_config_help(help),
            strings(&["claude-sonnet-5", "gpt-5.6-luna"])
        );
        assert!(parse_copilot_config_help("no such key").is_empty());
    }

    #[test]
    fn one_model_per_line_skips_banners_and_blanks() {
        let output = "Fetching available models...\n\nopencode/big-pickle\n  proxypal/gpt-5.1-codex  \nAvailable models:\n";
        assert_eq!(
            parse_model_lines(output),
            strings(&["opencode/big-pickle", "proxypal/gpt-5.1-codex"])
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_listing_runs_the_cli_and_drops_repeats(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let bin = tempfile::tempdir().unwrap();
        let cli = fake_cli(bin.path(), "echo \"$@\"; echo b; echo a; echo b");
        let listing = ModelListing {
            args: &["models", "--all"],
            parse: parse_model_lines,
        };
        let models = list_models(
            &cli,
            listing,
            HashMap::default(),
            bin.path(),
            &cx.executor(),
        )
        .await
        .unwrap();
        assert_eq!(
            models,
            strings(&["b", "a"]),
            "`models --all` is not one name"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_listing_that_fails_finds_nothing_or_never_ends_is_an_error(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let executor = cx.executor();
        let bin = tempfile::tempdir().unwrap();
        let listing = ModelListing {
            args: &[],
            parse: parse_model_lines,
        };
        let failing = fake_cli(bin.path(), "echo 'not eligible' >&2; exit 1");
        let error = list_models(&failing, listing, HashMap::default(), bin.path(), &executor)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("not eligible"), "{error:#}");

        let empty = fake_cli(
            bin.path(),
            "echo 'Fetching models...'; echo 'login first' >&2",
        );
        let error = list_models(&empty, listing, HashMap::default(), bin.path(), &executor)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("login first"), "{error:#}");

        let endless = fake_cli(bin.path(), "yes model");
        let error = list_models(&endless, listing, HashMap::default(), bin.path(), &executor)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("model list is too long"),
            "{error:#}"
        );
    }
}
