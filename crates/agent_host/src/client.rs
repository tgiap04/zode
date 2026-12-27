//! Zode's side of the socket.

use std::{
    io::ErrorKind,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use net::UnixStream;
use smol::channel::{Receiver, Sender, bounded, unbounded};

use crate::{
    HOST_ARGUMENT,
    host::split,
    protocol::{
        Hosted, Kind, Launch, Reply, Request, Size, expect_json, read_frame, write_frame,
        write_json,
    },
    socket_path,
};

/// How long a new host may take to open its socket. A cold start of the app's
/// binary on a busy machine is seconds, not milliseconds.
const HOST_START_LIMIT: Duration = Duration::from_secs(15);

/// How long the host may take to answer. A start waits for the program to be
/// loaded, and everything asked meanwhile waits for the start.
const ANSWER_LIMIT: Duration = Duration::from_secs(60);

/// Chunks of output that may wait to be drawn before the agent is held back.
const OUTPUT_QUEUE: usize = 64;

const INPUT_PART_BYTES: usize = 1024 * 1024;

/// What comes from an agent.
#[derive(Debug, PartialEq, Eq)]
pub enum FromHost {
    /// Output from before this tab was there, which must be drawn without
    /// answering the questions in it: they have been answered.
    Replay(Vec<u8>),
    Output(Vec<u8>),
    /// The agent's process ended, with its code when it has one.
    Exited(Option<i32>),
    /// Another process group of a terminal came to the foreground.
    Foreground(u32),
}

#[derive(Debug)]
pub enum ToHost {
    Input(Vec<u8>),
    Resize(Size),
    Kill,
}

/// A connection to one running agent.
pub struct Attached {
    pub agent: Hosted,
    /// Closes when the agent has ended or another tab has taken it over.
    pub output: Receiver<FromHost>,
    /// Dropping it lets go of the agent, which goes on running.
    pub commands: Sender<ToHost>,
}

/// What was on a terminal before a tab attached to it. It is to be drawn in
/// order before anything else, and without answering the questions in it.
#[derive(Debug, PartialEq, Eq)]
pub enum Replayed {
    /// What follows was wrapped for a screen of this size.
    Size(Size),
    Output(Vec<u8>),
}

pub struct AttachedTerminal {
    pub attached: Attached,
    pub replay: Vec<Replayed>,
}

pub enum FoundTerminal {
    /// It is shown here from now on.
    Attached(AttachedTerminal),
    /// Another tab, of this Zode or of another, shows it.
    InUse,
    /// It has ended, or never was.
    Ended,
}

/// Starts an agent under the host in `directory`, which `program` is run to
/// start when there is none.
pub fn start(directory: &Path, program: &Path, id: String, launch: Launch) -> Result<Attached> {
    let request = Request::Start { id, launch };
    match start_with(directory, program, &request)? {
        Answer::Attached { attached, .. } => Ok(attached),
        Answer::Unknown | Answer::InUse => bail!("the agent host did not know what to start"),
    }
}

/// Starts a terminal under the host in `directory`. Fails when that is of an
/// earlier Zode, which runs agents alone, so that the caller can run the
/// terminal itself.
pub fn start_terminal(
    directory: &Path,
    program: &Path,
    id: String,
    launch: Launch,
) -> Result<AttachedTerminal> {
    let request = Request::StartTerminal { id, launch };
    let answer = start_with(directory, program, &request).or_else(|error| {
        if !error.is::<Refused>() && matches!(list_terminals(directory), Ok(None)) {
            bail!("agents still run in a process that an earlier Zode started");
        }
        Err(error)
    })?;
    match answer {
        Answer::Attached { attached, replay } => Ok(AttachedTerminal { attached, replay }),
        Answer::Unknown | Answer::InUse => bail!("the agent host did not know what to start"),
    }
}

fn start_with(directory: &Path, program: &Path, request: &Request) -> Result<Answer> {
    let stream = connect_or_start(directory, program)?;
    match attach_with(stream, request) {
        // The host was on its way out. Its successor is asked once.
        Err(error) if !error.is::<Refused>() => {
            log::info!("asking the agent host again: {error:#}");
            attach_with(connect_or_start(directory, program)?, request)
        }
        answer => answer,
    }
}

/// Connects to an agent the host is running; `None` when it runs no such one,
/// or there is no host.
pub fn attach(directory: &Path, id: String, size: Size) -> Result<Option<Attached>> {
    let Some(stream) = connect(directory)? else {
        return Ok(None);
    };
    match attach_with(stream, &Request::Attach { id, size })? {
        Answer::Attached { attached, .. } => Ok(Some(attached)),
        Answer::Unknown => Ok(None),
        Answer::InUse => bail!("the agent is shown elsewhere"),
    }
}

/// Connects to a terminal the host is running, unless some tab shows it.
pub fn attach_terminal(directory: &Path, id: String) -> Result<FoundTerminal> {
    let Some(stream) = connect(directory)? else {
        return Ok(FoundTerminal::Ended);
    };
    Ok(
        match attach_with(stream, &Request::AttachTerminal { id })? {
            Answer::Attached { attached, replay } => {
                FoundTerminal::Attached(AttachedTerminal { attached, replay })
            }
            Answer::Unknown => FoundTerminal::Ended,
            Answer::InUse => FoundTerminal::InUse,
        },
    )
}

/// Every terminal the host is running; `None` when the host is of an earlier
/// Zode, which runs agents alone.
pub fn list_terminals(directory: &Path) -> Result<Option<Vec<Hosted>>> {
    match ask(directory, Request::ListTerminals, ANSWER_LIMIT) {
        Ok(None) => Ok(Some(Vec::new())),
        Ok(Some(Reply::List(terminals))) => Ok(Some(terminals)),
        Ok(Some(other)) => bail!("the agent host answered {other:?}"),
        Err(error) if error.is::<Refused>() => Err(error),
        // It closes the connection on what it does not know. One that answers
        // what it has always known is well.
        Err(error) => match list(directory) {
            Ok(_) => Ok(None),
            Err(_) => Err(error),
        },
    }
}

/// Every agent the host is running.
pub fn list(directory: &Path) -> Result<Vec<Hosted>> {
    match ask(directory, Request::List, ANSWER_LIMIT)? {
        None => Ok(Vec::new()),
        Some(Reply::List(agents)) => Ok(agents),
        Some(other) => bail!("the agent host answered {other:?}"),
    }
}

/// Ends an agent whether or not a tab shows it. One that has ended is not an
/// error.
pub fn kill(directory: &Path, id: String) -> Result<()> {
    match ask(directory, Request::Kill { id }, ANSWER_LIMIT)? {
        None | Some(Reply::Done | Reply::Unknown) => Ok(()),
        Some(other) => bail!("the agent host answered {other:?}"),
    }
}

/// Has `bytes` replayed to whoever attaches to the terminal later, as if its
/// program had written them, without the program getting them. One that has
/// ended is not an error; a host of an earlier Zode cannot, and is one.
pub fn record(directory: &Path, id: String, bytes: Vec<u8>) -> Result<()> {
    match ask(directory, Request::Record { id, bytes }, ANSWER_LIMIT)? {
        None | Some(Reply::Done | Reply::Unknown) => Ok(()),
        Some(other) => bail!("the agent host answered {other:?}"),
    }
}

/// Replaces what the caller keeps with an agent. One that has ended is not an
/// error.
pub fn set_note(directory: &Path, id: String, note: String) -> Result<()> {
    match ask(directory, Request::SetNote { id, note }, ANSWER_LIMIT)? {
        None | Some(Reply::Done | Reply::Unknown) => Ok(()),
        Some(other) => bail!("the agent host answered {other:?}"),
    }
}

/// `None` only when there is certainly no host: taking any other failure for
/// that would have an agent it runs started a second time.
fn connect(directory: &Path) -> Result<Option<UnixStream>> {
    let socket = socket_path(directory);
    match UnixStream::connect(&socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error)
            if error.kind() == ErrorKind::ConnectionRefused
                || std::fs::symlink_metadata(&socket)
                    .is_err_and(|missing| missing.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("reaching the agent host"),
    }
}

pub(crate) fn ask(directory: &Path, request: Request, limit: Duration) -> Result<Option<Reply>> {
    let Some(stream) = connect(directory)? else {
        return Ok(None);
    };
    within(limit, move || {
        let (mut reader, mut writer) = split(stream)?;
        write_json(&mut writer, Kind::Request, &request)?;
        Ok(Some(expect_json(&mut reader, Kind::Reply)?))
    })
}

/// Gives `exchange` up after `limit`. On a thread of its own, since these
/// sockets have no timeouts on Windows.
fn within<T: Send + 'static>(
    limit: Duration,
    exchange: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (done, answer) = std::sync::mpsc::channel();
    thread::Builder::new()
        .name("agent host request".into())
        .spawn(move || done.send(exchange()).ok())?;
    // Asking once more would only wait once more.
    answer
        .recv_timeout(limit)
        .map_err(|_| Refused("the agent host does not answer".to_string()))?
}

/// The host was there and said no, which asking again will not change.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

enum Answer {
    Attached {
        attached: Attached,
        /// Empty for an agent, whose replay comes with its output.
        replay: Vec<Replayed>,
    },
    Unknown,
    InUse,
}

/// A terminal's replay ends with an empty piece.
fn read_replay(reader: &mut impl std::io::Read) -> Result<Vec<Replayed>> {
    let mut replay = Vec::new();
    loop {
        match read_frame(reader)?.context("the connection was closed")? {
            (Kind::Resize, size) => replay.push(Replayed::Size(serde_json::from_slice(&size)?)),
            (Kind::Replay, bytes) if bytes.is_empty() => return Ok(replay),
            (Kind::Replay, bytes) => replay.push(Replayed::Output(bytes)),
            (other, _) => bail!("unexpected {other:?} in a replay"),
        }
    }
}

fn attach_with(stream: UnixStream, request: &Request) -> Result<Answer> {
    let request = request.clone();
    let (reply, replay, mut reader, mut writer) = within(ANSWER_LIMIT, move || {
        let is_terminal = matches!(
            request,
            Request::StartTerminal { .. } | Request::AttachTerminal { .. }
        );
        let (mut reader, mut writer) = split(stream)?;
        write_json(&mut writer, Kind::Request, &request)?;
        let reply = expect_json(&mut reader, Kind::Reply)?;
        let replay = if is_terminal && matches!(reply, Reply::Attached(_)) {
            read_replay(&mut reader)?
        } else {
            Vec::new()
        };
        Ok((reply, replay, reader, writer))
    })?;
    let agent = match reply {
        Reply::Attached(agent) => agent,
        Reply::Unknown => return Ok(Answer::Unknown),
        Reply::InUse => return Ok(Answer::InUse),
        Reply::Failed(reason) => return Err(Refused(reason).into()),
        other => bail!("the agent host answered {other:?}"),
    };

    let (output_tx, output) = bounded(OUTPUT_QUEUE);
    let (commands, commands_rx) = unbounded();
    thread::Builder::new()
        .name("agent output".into())
        .spawn(move || read_output(&mut reader, &output_tx))?;
    thread::Builder::new()
        .name("agent input".into())
        .spawn(move || {
            if let Err(error) = write_commands(&mut writer, &commands_rx) {
                log::debug!("the agent host went away: {error:#}");
            }
        })?;
    Ok(Answer::Attached {
        attached: Attached {
            agent,
            output,
            commands,
        },
        replay,
    })
}

fn read_output(reader: &mut impl std::io::Read, output: &Sender<FromHost>) {
    loop {
        let event = match read_frame(reader) {
            Ok(Some((Kind::Replay, bytes))) => FromHost::Replay(bytes),
            Ok(Some((Kind::Output, bytes))) => FromHost::Output(bytes),
            Ok(Some((Kind::Exited, code))) => {
                FromHost::Exited(serde_json::from_slice(&code).unwrap_or_default())
            }
            Ok(Some((Kind::Foreground, pid))) => match serde_json::from_slice(&pid) {
                Ok(pid) => FromHost::Foreground(pid),
                Err(error) => {
                    log::warn!("a foreground process that is none: {error}");
                    continue;
                }
            },
            Ok(Some((Kind::Detach, _)) | None) => return,
            Ok(Some((kind, _))) => {
                log::warn!("unexpected {kind:?} from the agent host");
                return;
            }
            Err(error) => {
                log::debug!("the agent host went away: {error:#}");
                return;
            }
        };
        if output.send_blocking(event).is_err() {
            return;
        }
    }
}

fn write_commands(writer: &mut impl std::io::Write, commands: &Receiver<ToHost>) -> Result<()> {
    while let Ok(command) = commands.recv_blocking() {
        match command {
            // A paste may be larger than any one frame.
            ToHost::Input(bytes) => {
                for part in bytes.chunks(INPUT_PART_BYTES) {
                    write_frame(writer, Kind::Input, part)?;
                }
            }
            ToHost::Resize(size) => write_json(writer, Kind::Resize, &size)?,
            ToHost::Kill => write_frame(writer, Kind::Kill, &[])?,
        }
    }
    write_frame(writer, Kind::Detach, &[])
}

fn connect_or_start(directory: &Path, program: &Path) -> Result<UnixStream> {
    let socket = socket_path(directory);
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    spawn_host(directory, program)?;
    let started = Instant::now();
    loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => return Ok(stream),
            Err(error) if started.elapsed() > HOST_START_LIMIT => {
                return Err(error).context("the agent host did not start");
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Whether a variable is about the machine or the user, which a process needs to
/// run at all, and not about how this app was started.
fn is_of_the_system(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "ALLUSERSPROFILE",
        "APPDATA",
        "COMSPEC",
        "HOME",
        "HOMEDRIVE",
        "HOMEPATH",
        "LANG",
        "LD_LIBRARY_PATH",
        "LOCALAPPDATA",
        "LOGNAME",
        "NUMBER_OF_PROCESSORS",
        "OS",
        "PATH",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PUBLIC",
        "SHELL",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USER",
        "USERNAME",
        "USERPROFILE",
        "WINDIR",
        "XDG_RUNTIME_DIR",
    ];
    NAMES.iter().any(|known| known.eq_ignore_ascii_case(name))
}

/// Starts the host as a process that has nothing of this one's: no console, no
/// session, no standard streams that would close with it.
#[allow(clippy::disallowed_methods, reason = "called off the main thread")]
fn spawn_host(directory: &Path, program: &Path) -> Result<()> {
    let mut command = Command::new(program);
    // It outlives this app and its settings. Each agent is sent the environment
    // of the app that starts it, and is to get nothing of an earlier one's.
    command
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(is_of_the_system)));
    command
        .arg(HOST_ARGUMENT)
        .arg(directory)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Not the project's folder, which the host would keep from being deleted.
    if let Some(home) = std::env::home_dir() {
        command.current_dir(home);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().context("starting the agent host")?;
    // Collected when it ends, so that it is not left a zombie.
    thread::Builder::new()
        .name("agent host".into())
        .spawn(move || child.wait())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_started_without_what_this_app_was_given() {
        assert!(is_of_the_system("Path") && is_of_the_system("SystemRoot"));
        for other in ["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR", "ZODE_TERM", ""] {
            assert!(!is_of_the_system(other), "{other}");
        }
    }

    #[test]
    fn a_host_that_does_not_answer_is_given_up_on() {
        let directory = tempfile::tempdir().unwrap();
        let listener = net::UnixListener::bind(socket_path(directory.path())).unwrap();
        let asked = Instant::now();
        let error = ask(directory.path(), Request::List, Duration::from_millis(200)).unwrap_err();
        assert!(error.is::<Refused>(), "{error:#}");
        assert!(asked.elapsed() < Duration::from_secs(5));
        drop(listener);
    }
}
