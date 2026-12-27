//! The process that owns the ptys.

use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event as TerminalEvent, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::Dimensions,
    sync::FairMutex,
    term::{Config, Term, TermMode},
    tty,
    vte::ansi::{Processor, StdSyncHandler},
};
use anyhow::{Context as _, Result, anyhow, ensure};
use net::{UnixListener, UnixStream};
use parking_lot::Mutex;

use crate::{
    lock_path,
    protocol::{
        Hosted, Kind, Launch, Reply, Request, Size, expect_json, read_frame, write_frame,
        write_json,
    },
    replay::{MAX_SIZES, Replay},
    socket_path,
};

/// How long a host with no agent and no caller stays. Long enough for a
/// restart of an agent, which ends one before it starts the next.
const IDLE_EXIT: Duration = Duration::from_secs(10);

/// More than anyone has tabs for; a caller stuck in a loop is stopped here
/// rather than by the machine.
const MAX_AGENTS: usize = 64;

/// Counted on their own, so that terminals never take an agent's place.
pub(crate) const MAX_TERMINALS: usize = 64;

/// Frames a tab may be behind by before the agent's writes wait for it.
const VIEWER_QUEUE: usize = 256;

// A replay is queued before anything takes from the queue.
const _: () = assert!(VIEWER_QUEUE > 2 * MAX_SIZES + 1);

const MAX_DIMENSION: u16 = 1000;

/// How long a tab that asks for an agent being ended waits for its end.
const ENDING_LIMIT: Duration = Duration::from_secs(5);

#[cfg(unix)]
const HANG_UP_GRACE: Duration = Duration::from_secs(2);

/// How long after that something may still be there to be killed: a shell shows
/// up in the foreground once the program it waited for is gone.
#[cfg(unix)]
const KILL_LIMIT: Duration = Duration::from_secs(10);

type Outgoing = (Kind, Vec<u8>);

/// Runs the host in `directory` until it has nothing left to do. Returns at
/// once when another one is already running there.
pub fn serve(directory: &Path) -> Result<()> {
    serve_until_idle_for(directory, IDLE_EXIT)
}

pub(crate) fn serve_until_idle_for(directory: &Path, idle_exit: Duration) -> Result<()> {
    create_private_directory(directory)?;
    // Held for the host's life. It is what tells a socket left by a host that
    // crashed, to be replaced, from one that is being served.
    let lock = std::fs::File::create(lock_path(directory))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let socket = socket_path(directory);
    match std::fs::remove_file(&socket) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let listener = UnixListener::bind(&socket).context("opening the agent host's socket")?;

    let host = Arc::new(Host::default());
    thread::Builder::new().name("accept".into()).spawn({
        let host = host.clone();
        move || host.accept(listener)
    })?;
    let mut idle_since = Instant::now();
    while idle_since.elapsed() < idle_exit {
        thread::sleep(idle_exit.min(Duration::from_millis(500)) / 2);
        host.tell_what_is_in_front();
        if host.busy() {
            idle_since = Instant::now();
        }
    }
    std::fs::remove_file(&socket).ok();
    Ok(())
}

/// Whoever reaches the socket can run programs as this user, so nobody else
/// may. On Windows the folder is in the user's profile, which others have no
/// access to.
fn create_private_directory(directory: &Path) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

const MAX_GIVEN_UP: usize = 256;

#[derive(Default)]
struct Host {
    agents: Mutex<HashMap<String, Arc<Agent>>>,
    /// Told to end before they had started: whoever asked for the start had
    /// given it up, and it must not go through behind their back. Locked after
    /// `agents`.
    given_up: Mutex<VecDeque<String>>,
    connections: AtomicUsize,
    next_viewer: AtomicUsize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Runs {
    Agent,
    Terminal,
}

/// An agent, or a terminal, which differs in who may show it and in what a tab
/// is told of it.
struct Agent {
    id: String,
    runs: Runs,
    launch: Launch,
    pid: u32,
    sender: EventLoopSender,
    output: Mutex<Output>,
    reaped: AtomicBool,
    ending: AtomicBool,
    note: Mutex<String>,
    term: Arc<FairMutex<Term<Listener>>>,
    listener: Listener,
    /// The pty's own end, which tells what is in the foreground. Closed once
    /// the child is gone.
    #[cfg(unix)]
    controller: Mutex<Option<std::fs::File>>,
    /// The foreground process group its tab was last told of; 0 for none.
    told_foreground: AtomicU32,
}

#[derive(Default)]
struct Output {
    replay: Replay,
    viewer: Option<(usize, SyncSender<Outgoing>)>,
}

struct Connected(Arc<Host>);

impl Drop for Connected {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Host {
    fn list(&self, runs: Runs) -> Reply {
        let agents = self.agents.lock();
        let listed = agents.values().filter(|agent| agent.runs == runs);
        Reply::List(listed.map(|agent| agent.describe()).collect())
    }

    fn find(&self, id: &str, runs: Runs) -> Option<Arc<Agent>> {
        let agents = self.agents.lock();
        agents.get(id).filter(|agent| agent.runs == runs).cloned()
    }

    /// A program that starts prints nothing by that alone, so its terminal has
    /// to be looked at.
    fn tell_what_is_in_front(&self) {
        let terminals: Vec<_> = {
            let agents = self.agents.lock();
            let terminals = agents.values().filter(|agent| agent.runs == Runs::Terminal);
            terminals.cloned().collect()
        };
        for terminal in terminals {
            terminal.tell_what_is_in_front();
        }
    }

    fn busy(&self) -> bool {
        self.connections.load(Ordering::SeqCst) > 0 || !self.agents.lock().is_empty()
    }

    fn accept(self: Arc<Self>, listener: UnixListener) {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    self.connections.fetch_add(1, Ordering::SeqCst);
                    let connected = Connected(self.clone());
                    let spawned =
                        thread::Builder::new()
                            .name("connection".into())
                            .spawn(move || {
                                if let Err(error) = connected.0.serve(stream) {
                                    log::warn!("agent host connection: {error:#}");
                                }
                            });
                    if let Err(error) = spawned {
                        log::error!("could not serve a connection: {error}");
                    }
                }
                Err(error) => {
                    log::warn!("accepting a connection: {error}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    fn serve(self: &Arc<Self>, stream: UnixStream) -> Result<()> {
        let (mut reader, mut writer) = split(stream)?;
        let agent = match expect_json(&mut reader, Kind::Request)? {
            Request::List => {
                return write_json(&mut writer, Kind::Reply, &self.list(Runs::Agent));
            }
            Request::ListTerminals => {
                return write_json(&mut writer, Kind::Reply, &self.list(Runs::Terminal));
            }
            Request::Kill { id } => {
                let agent = {
                    let agents = self.agents.lock();
                    let agent = agents.get(&id).cloned();
                    if agent.is_none() {
                        let mut given_up = self.given_up.lock();
                        given_up.push_back(id);
                        if given_up.len() > MAX_GIVEN_UP {
                            given_up.pop_front();
                        }
                    }
                    agent
                };
                let reply = match agent {
                    Some(agent) => {
                        agent.output.lock().viewer = None;
                        agent.kill();
                        Reply::Done
                    }
                    None => Reply::Unknown,
                };
                return write_json(&mut writer, Kind::Reply, &reply);
            }
            Request::Record { id, bytes } => {
                let reply = match self.find(&id, Runs::Terminal) {
                    Some(terminal) => {
                        terminal.record(&bytes);
                        Reply::Done
                    }
                    None => Reply::Unknown,
                };
                return write_json(&mut writer, Kind::Reply, &reply);
            }
            Request::SetNote { id, note } => {
                let agent = self.agents.lock().get(&id).cloned();
                let reply = match agent {
                    Some(agent) => {
                        *agent.note.lock() = note;
                        Reply::Done
                    }
                    None => Reply::Unknown,
                };
                return write_json(&mut writer, Kind::Reply, &reply);
            }
            Request::Start { id, launch } => match self.start(id, launch, Runs::Agent) {
                Ok(agent) => agent,
                Err(error) => {
                    let reply = Reply::Failed(format!("{error:#}"));
                    return write_json(&mut writer, Kind::Reply, &reply);
                }
            },
            Request::StartTerminal { id, launch } => match self.start(id, launch, Runs::Terminal) {
                Ok(terminal) => terminal,
                Err(error) => {
                    let reply = Reply::Failed(format!("{error:#}"));
                    return write_json(&mut writer, Kind::Reply, &reply);
                }
            },
            Request::AttachTerminal { id } => {
                let running = self
                    .find(&id, Runs::Terminal)
                    .filter(|terminal| !terminal.ending.load(Ordering::SeqCst));
                let Some(terminal) = running else {
                    return write_json(&mut writer, Kind::Reply, &Reply::Unknown);
                };
                terminal
            }
            Request::Attach { id, size } => {
                let Some(agent) = self.find(&id, Runs::Agent) else {
                    return write_json(&mut writer, Kind::Reply, &Reply::Unknown);
                };
                if agent.ending.load(Ordering::SeqCst) {
                    // Nothing to come back to, once it is gone.
                    let reply = if agent.ends_within(ENDING_LIMIT) {
                        Reply::Unknown
                    } else {
                        Reply::Failed("the agent was stopped and has not ended yet".into())
                    };
                    return write_json(&mut writer, Kind::Reply, &reply);
                }
                agent.output.lock().viewer = None;
                agent.redraw_at(size);
                agent
            }
        };

        let (outgoing, frames) = sync_channel(VIEWER_QUEUE);
        let viewer = self.next_viewer.fetch_add(1, Ordering::SeqCst);
        if !agent.show_to(viewer, outgoing)? {
            return write_json(&mut writer, Kind::Reply, &Reply::InUse);
        }
        let shown = self.show(&agent, frames, &mut reader, writer);
        agent.let_go_of(viewer);
        shown
    }

    /// Talks to the tab `agent` is shown to until that goes away.
    fn show(
        &self,
        agent: &Arc<Agent>,
        frames: Receiver<Outgoing>,
        reader: &mut impl std::io::Read,
        mut writer: impl std::io::Write + Send + 'static,
    ) -> Result<()> {
        write_json(&mut writer, Kind::Reply, &Reply::Attached(agent.describe()))?;
        thread::Builder::new()
            .name("viewer".into())
            .spawn(move || forward(frames, writer))?;
        // One that ended just before this had nobody to report it to.
        if agent.reaped.load(Ordering::SeqCst) {
            agent.report_exit();
        }
        if agent.runs == Runs::Terminal {
            agent.redraw_if_cut();
        }
        self.read_commands(agent, reader)
    }

    fn read_commands(&self, agent: &Arc<Agent>, reader: &mut impl std::io::Read) -> Result<()> {
        while let Some((kind, payload)) = read_frame(reader)? {
            match kind {
                // The event loop takes an empty write for a mistake.
                Kind::Input if payload.is_empty() => {}
                Kind::Input => agent.send(Msg::Input(Cow::Owned(payload))),
                Kind::Resize => agent.resize(serde_json::from_slice(&payload)?),
                Kind::Kill => agent.kill(),
                Kind::Detach => break,
                other => return Err(anyhow!("unexpected {other:?}")),
            }
        }
        Ok(())
    }

    fn start(self: &Arc<Self>, id: String, launch: Launch, runs: Runs) -> Result<Arc<Agent>> {
        // Held throughout, so that two starts of one id cannot both succeed.
        let mut agents = self.agents.lock();
        ensure!(!agents.contains_key(&id), "that agent is already running");
        ensure!(
            !self.given_up.lock().contains(&id),
            "that agent was stopped before it started"
        );
        let running = agents.values().filter(|agent| agent.runs == runs).count();
        match runs {
            Runs::Agent => ensure!(running < MAX_AGENTS, "too many agents are running"),
            Runs::Terminal => ensure!(running < MAX_TERMINALS, "too many terminals are running"),
        }

        let options = tty::Options {
            shell: (!launch.program.is_empty())
                .then(|| tty::Shell::new(launch.program.clone(), launch.args.clone())),
            working_directory: launch.working_directory.clone(),
            drain_on_exit: true,
            env: launch.env.clone().into_iter().collect(),
            #[cfg(windows)]
            escape_args: launch.escape_args,
        };
        let pty = tty::new(&options, window_size(launch.size), 0).context("starting the agent")?;
        #[cfg(unix)]
        let pid = pty.child().id();
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map_or(0, u32::from);

        #[cfg(unix)]
        let controller = pty
            .file()
            .try_clone()
            .inspect_err(|error| log::warn!("no foreground process will be known: {error}"))
            .ok();

        let listener = Listener::default();
        let term = Arc::new(FairMutex::new(Term::new(
            Config {
                scrolling_history: 0,
                ..Config::default()
            },
            &Screen(launch.size),
            listener.clone(),
        )));
        let mut event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)
            .context("starting the agent's event loop")?;
        event_loop.set_output_tap(Some(Box::new({
            let listener = listener.clone();
            move |bytes| {
                if let Some(agent) = listener.agent() {
                    agent.wrote(bytes);
                }
            }
        })));
        let note = Mutex::new(launch.note.clone());
        let mut output = Output::default();
        output.replay.resized(launch.size);
        let agent = Arc::new(Agent {
            id: id.clone(),
            runs,
            launch,
            pid,
            sender: event_loop.channel(),
            output: Mutex::new(output),
            reaped: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            note,
            term,
            listener: listener.clone(),
            #[cfg(unix)]
            controller: Mutex::new(controller),
            told_foreground: AtomicU32::new(0),
        });
        listener.0.agent.set(Arc::downgrade(&agent)).ok();
        let event_loop = event_loop.spawn();
        agents.insert(id, agent.clone());
        drop(agents);

        thread::Builder::new().name("watcher".into()).spawn({
            let host = self.clone();
            let agent = agent.clone();
            move || {
                // Joining drops the pty, which waits for the child.
                if event_loop.join().is_err() {
                    log::error!("the event loop of agent {} panicked", agent.id);
                }
                agent.reaped.store(true, Ordering::SeqCst);
                #[cfg(unix)]
                agent.controller.lock().take();
                host.agents.lock().remove(&agent.id);
                agent.report_exit();
            }
        })?;
        Ok(agent)
    }
}

impl Agent {
    fn describe(&self) -> Hosted {
        Hosted {
            id: self.id.clone(),
            label: self.launch.label.clone(),
            working_directory: self.launch.working_directory.clone(),
            pid: self.pid,
            attached: self.output.lock().viewer.is_some(),
            ending: self.ending.load(Ordering::SeqCst),
            note: self.note.lock().clone(),
            foreground: self.foreground(),
        }
    }

    #[cfg(unix)]
    fn foreground(&self) -> Option<u32> {
        use std::os::fd::AsRawFd as _;
        let controller = self.controller.lock();
        // SAFETY: the descriptor is open for as long as the lock is held.
        let group = unsafe { libc::tcgetpgrp(controller.as_ref()?.as_raw_fd()) };
        u32::try_from(group).ok().filter(|group| *group > 0)
    }

    #[cfg(windows)]
    fn foreground(&self) -> Option<u32> {
        None
    }

    fn tell_what_is_in_front(&self) {
        let Some((_, viewer)) = self.output.lock().viewer.clone() else {
            return;
        };
        let Some(foreground) = self.foreground() else {
            return;
        };
        if self.told_foreground.load(Ordering::SeqCst) == foreground {
            return;
        }
        // A tab that is behind is told the next time round.
        if let Ok(pid) = serde_json::to_vec(&foreground)
            && viewer.try_send((Kind::Foreground, pid)).is_ok()
        {
            self.told_foreground.store(foreground, Ordering::SeqCst);
        }
    }

    fn send(&self, message: Msg) {
        if self.sender.send(message).is_err() {
            log::debug!("agent {} has already ended", self.id);
        }
    }

    fn wrote(&self, bytes: &[u8]) {
        let viewer = {
            let mut output = self.output.lock();
            output.replay.push(bytes);
            output.viewer.clone()
        };
        let Some((id, viewer)) = viewer else {
            return;
        };
        // Outside the lock, and only for as long as it is the one shown the
        // output. This waits for a tab that is behind while the event loop
        // holds the emulator, which whoever takes the tab's place, or ends the
        // agent, needs: letting go of the viewer is what gets it back.
        let mut frame = (Kind::Output, bytes.to_vec());
        while let Err(TrySendError::Full(unsent)) = viewer.try_send(frame) {
            frame = unsent;
            thread::sleep(Duration::from_millis(2));
            if !self.is_shown_to(id) {
                return;
            }
        }
    }

    /// What a tab did to its own emulator, done to this one and to what is
    /// replayed. The emulator's lock keeps it between two pieces of output.
    fn record(&self, bytes: &[u8]) {
        let mut term = self.term.lock();
        Processor::<StdSyncHandler>::new().advance(&mut *term, bytes);
        self.output.lock().replay.push(bytes);
    }

    fn is_shown_to(&self, id: usize) -> bool {
        self.output
            .lock()
            .viewer
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
    }

    /// Makes `viewer` the one that is shown the output, all that is kept of it
    /// first. The tab an agent was shown to is disconnected; a terminal is not
    /// taken from its tab, and this is then false.
    fn show_to(&self, id: usize, viewer: SyncSender<Outgoing>) -> Result<bool> {
        let mut output = self.output.lock();
        match self.runs {
            Runs::Agent => viewer.send((Kind::Replay, output.replay.snapshot()))?,
            Runs::Terminal if output.viewer.is_some() => return Ok(false),
            Runs::Terminal => {
                for (size, bytes) in output.replay.snapshot_by_size() {
                    viewer.send((Kind::Resize, serde_json::to_vec(&size)?))?;
                    // An empty piece is what ends a replay.
                    if !bytes.is_empty() {
                        viewer.send((Kind::Replay, bytes))?;
                    }
                }
                viewer.send((Kind::Replay, Vec::new()))?;
                self.told_foreground.store(0, Ordering::SeqCst);
            }
        }
        output.viewer = Some((id, viewer));
        Ok(true)
    }

    fn let_go_of(&self, viewer: usize) {
        let mut output = self.output.lock();
        if output
            .viewer
            .as_ref()
            .is_some_and(|(current, _)| *current == viewer)
        {
            output.viewer = None;
        }
    }

    /// Has a full-screen program draw itself anew when the beginning of what it
    /// drew is gone. A shell at its prompt would only repeat that.
    fn redraw_if_cut(&self) {
        let (is_cut, size) = {
            let output = self.output.lock();
            (output.replay.is_cut(), output.replay.size())
        };
        if let Some(size) = size
            && is_cut
            && self.term.lock().mode().contains(TermMode::ALT_SCREEN)
        {
            self.redraw_at(size);
        }
    }

    fn report_exit(&self) {
        let code = self.listener.0.status.lock().and_then(exit_code);
        let viewer = self.output.lock().viewer.take();
        if let Some((_, viewer)) = viewer
            && let Ok(code) = serde_json::to_vec(&code)
        {
            viewer.send((Kind::Exited, code)).ok();
        }
    }

    fn resize(&self, size: Size) {
        self.term.lock().resize(Screen(size));
        self.output.lock().replay.resized(size);
        self.send(Msg::Resize(window_size(size)));
    }

    /// Resizes by way of another size: a program told the size it already has
    /// draws nothing, and the replay was drawn for whatever size came before.
    fn redraw_at(&self, size: Size) {
        self.resize(Size {
            rows: size.rows.saturating_add(1),
            ..size
        });
        thread::sleep(Duration::from_millis(50));
        self.resize(size);
    }

    fn ends_within(&self, limit: Duration) -> bool {
        let started = Instant::now();
        while !self.reaped.load(Ordering::SeqCst) {
            if started.elapsed() > limit {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn kill(self: &Arc<Self>) {
        self.ending.store(true, Ordering::SeqCst);
        // Ending the loop drops the pty, which hangs up what runs in it.
        self.send(Msg::Shutdown);
        #[cfg(unix)]
        self.kill_if_it_lingers();
    }

    /// Hangs up what is in the foreground too, which a shell may leave behind,
    /// and kills what does not go. A program the user sent away from the
    /// terminal, as with `nohup`, is left alone like anywhere else.
    #[cfg(unix)]
    fn kill_if_it_lingers(self: &Arc<Self>) {
        let agent = self.clone();
        let spawned = thread::Builder::new().name("killer".into()).spawn(move || {
            let started = Instant::now();
            let mut groups = std::collections::BTreeSet::new();
            while started.elapsed() < HANG_UP_GRACE {
                if let Some(group) = agent.foreground()
                    && groups.insert(group)
                {
                    agent.signal_group(group, libc::SIGHUP);
                }
                agent.discard_output();
                let is_reaped = agent.reaped.load(Ordering::SeqCst);
                if is_reaped && !groups.iter().any(|group| agent.owns_group(*group)) {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
            while started.elapsed() < HANG_UP_GRACE + KILL_LIMIT {
                groups.extend(agent.foreground());
                if !agent.reaped.load(Ordering::SeqCst) {
                    groups.insert(agent.pid);
                }
                groups.retain(|group| agent.owns_group(*group));
                for group in &groups {
                    agent.signal_group(*group, libc::SIGKILL);
                }
                agent.discard_output();
                if groups.is_empty() && agent.reaped.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
            log::warn!("agent {} could not be ended", agent.id);
        });
        if let Err(error) = spawned {
            log::warn!("could not watch agent {} end: {error}", self.id);
        }
    }

    /// Reads what nothing reads any more. A process that ends, even one that was
    /// killed, first waits for its terminal to have taken what it wrote.
    #[cfg(unix)]
    fn discard_output(&self) {
        use std::io::Read as _;
        const AT_ONCE: usize = 256;
        let controller = self.controller.lock();
        let Some(mut controller) = controller.as_ref() else {
            return;
        };
        let mut unread = [0u8; 4096];
        for _ in 0..AT_ONCE {
            // It does not block, and fails once the other end is closed.
            if !matches!(controller.read(&mut unread), Ok(1..)) {
                return;
            }
        }
    }

    /// Whether `group` is of the pty's session, which its child leads. The
    /// number of a group that has gone may by now be a stranger's.
    #[cfg(unix)]
    fn owns_group(&self, group: u32) -> bool {
        let (Ok(group), Ok(session)) = (i32::try_from(group), i32::try_from(self.pid)) else {
            return false;
        };
        // SAFETY: it only reads what session a process is in.
        group > 1 && unsafe { libc::getsid(group) } == session
    }

    #[cfg(unix)]
    fn signal_group(&self, group: u32, signal: i32) {
        if self.owns_group(group)
            && let Ok(group) = i32::try_from(group)
        {
            // SAFETY: the group was just seen to be this pty's.
            unsafe { libc::killpg(group, signal) };
        }
    }
}

/// Hears what the emulator behind the event loop has to say.
#[derive(Clone, Default)]
struct Listener(Arc<ListenerState>);

#[derive(Default)]
struct ListenerState {
    agent: OnceLock<Weak<Agent>>,
    status: Mutex<Option<i32>>,
}

impl Listener {
    fn agent(&self) -> Option<Arc<Agent>> {
        self.0.agent.get()?.upgrade()
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: TerminalEvent) {
        match event {
            TerminalEvent::ChildExit(status) => *self.0.status.lock() = Some(status),
            // A program that asks its terminal something waits for the answer.
            // The tab's emulator gives it; with no tab, this one has to.
            TerminalEvent::PtyWrite(answer) => {
                if let Some(agent) = self.agent()
                    && agent.output.lock().viewer.is_none()
                {
                    agent.send(Msg::Input(Cow::Owned(answer.into_bytes())));
                }
            }
            _ => {}
        }
    }
}

struct Screen(Size);

impl Dimensions for Screen {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        usize::from(self.0.rows.clamp(1, MAX_DIMENSION))
    }

    fn columns(&self) -> usize {
        usize::from(self.0.columns.clamp(2, MAX_DIMENSION))
    }
}

fn window_size(size: Size) -> WindowSize {
    WindowSize {
        num_cols: size.columns.clamp(2, MAX_DIMENSION),
        num_lines: size.rows.clamp(1, MAX_DIMENSION),
        cell_width: 1,
        cell_height: 1,
    }
}

fn exit_code(raw_status: i32) -> Option<i32> {
    #[cfg(unix)]
    {
        <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(raw_status)
            .code()
    }
    #[cfg(windows)]
    {
        Some(raw_status)
    }
}

/// Writes an agent's output to its tab until either is gone.
fn forward(frames: Receiver<Outgoing>, mut writer: impl std::io::Write) {
    for (kind, payload) in frames {
        if let Err(error) = write_frame(&mut writer, kind, &payload) {
            log::debug!("a tab went away: {error:#}");
            return;
        }
    }
    // The other half of the socket is still being read, so it does not close
    // here, and the tab has to be told.
    write_frame(&mut writer, Kind::Detach, &[]).ok();
}

#[cfg(windows)]
pub(crate) fn split(stream: UnixStream) -> Result<(net::OwnedReadHalf, net::OwnedWriteHalf)> {
    Ok(stream.into_split())
}

#[cfg(unix)]
pub(crate) fn split(stream: UnixStream) -> Result<(UnixStream, UnixStream)> {
    Ok((stream.try_clone()?, stream))
}
