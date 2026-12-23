//! Finding a browser on the machine and running it with its debugging pipe.

use std::ffi::OsString;
use std::io::{PipeReader, PipeWriter, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context as _;
use anyhow::Result;
#[cfg(not(unix))]
use anyhow::bail;
use futures::channel::oneshot;
#[cfg(unix)]
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(unix)]
use crate::connection::lock;

pub struct Launch {
    pub program: PathBuf,
    pub data_directory: PathBuf,
    pub extra_arguments: Vec<String>,
}

/// The configured browser if there is one, whether or not it works: its own
/// failure to start says more than falling back to another one would.
pub fn find_browser(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(configured) = configured.filter(|path| !path.as_os_str().is_empty()) {
        // A bare name is looked for where programs are.
        if configured.components().count() == 1
            && let Ok(found) = which::which(configured)
        {
            return Some(found);
        }
        return Some(configured.to_path_buf());
    }
    let search_path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let folders = [
        "/opt/google/chrome",
        "/opt/microsoft/msedge",
        "/opt/brave.com/brave",
        "/opt/vivaldi",
        "/usr/lib/chromium",
        "/usr/lib/chromium-browser",
        "/snap/bin",
    ]
    .map(PathBuf::from);
    find_in(&search_path, &folders)
}

/// Looks for Chrome, Edge, Brave, Vivaldi and Chromium in that order, and takes
/// a snap only when there is nothing else.
fn find_in(search_path: &[PathBuf], folders: &[PathBuf]) -> Option<PathBuf> {
    const NAMES: &[&str] = &[
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "microsoft-edge",
        "microsoft-edge-stable",
        "msedge",
        "brave-browser",
        "brave",
        "vivaldi",
        "vivaldi-stable",
        "chromium",
        "chromium-browser",
    ];
    let mut snap = None;
    for name in NAMES {
        for folder in search_path.iter().chain(folders) {
            let candidate = folder.join(name);
            if !is_program(&candidate) {
                continue;
            }
            if snap_name(&candidate).is_none() {
                return Some(candidate);
            }
            snap.get_or_insert(candidate);
        }
    }
    snap
}

fn is_program(path: &Path) -> bool {
    let Ok(information) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        information.is_file() && information.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        information.is_file()
    }
}

/// The name of the snap `program` runs, if it runs one.
fn snap_name(program: &Path) -> Option<String> {
    let parts: Vec<&str> = program.iter().filter_map(|part| part.to_str()).collect();
    if let Some(at) = parts.iter().position(|part| *part == "snap") {
        let next = parts.get(at + 1)?;
        let name = if *next == "bin" {
            parts.get(at + 2)?
        } else {
            next
        };
        return name.split('.').next().map(str::to_string);
    }
    // Ubuntu's `chromium-browser` is a script that runs the snap.
    let mut start = Vec::new();
    std::fs::File::open(program)
        .ok()?
        .take(4096)
        .read_to_end(&mut start)
        .ok()?;
    let script = String::from_utf8_lossy(start.strip_prefix(b"#!")?);
    let (_, after) = script.split_once("/snap/bin/")?;
    let name: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// A snap sees only its own part of the home folder, so its data goes there.
pub fn data_directory_for(program: &Path, wanted: &Path) -> PathBuf {
    directory_under(program, wanted, util::paths::home_dir())
}

fn directory_under(program: &Path, wanted: &Path, home: &Path) -> PathBuf {
    let Some(name) = snap_name(program) else {
        return wanted.to_path_buf();
    };
    directory_of_snap(&name, wanted, home)
}

/// Every place [`data_directory_for`] could have answered for a snap that has
/// run here, installed or not.
pub fn data_directories_of_snaps(wanted: &Path) -> std::io::Result<Vec<PathBuf>> {
    directories_of_snaps(wanted, util::paths::home_dir())
}

fn directories_of_snaps(wanted: &Path, home: &Path) -> std::io::Result<Vec<PathBuf>> {
    let snaps = match std::fs::read_dir(home.join("snap")) {
        Ok(snaps) => snaps,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut directories = Vec::new();
    for snap in snaps {
        let snap = snap?;
        // A file manager leaves files of its own there.
        if !snap.path().is_dir() {
            continue;
        }
        let name = snap.file_name();
        let directory = directory_of_snap(&name.to_string_lossy(), wanted, home);
        if directory != wanted {
            directories.push(directory);
        }
    }
    Ok(directories)
}

fn directory_of_snap(name: &str, wanted: &Path, home: &Path) -> PathBuf {
    let own = home.join("snap").join(name).join("common");
    if wanted.starts_with(&own) {
        return wanted.to_path_buf();
    }
    let rest: PathBuf = wanted
        .strip_prefix(home)
        .unwrap_or(wanted)
        .components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect();
    own.join(rest)
}

fn arguments(launch: &Launch, user_agent: Option<&str>) -> Vec<OsString> {
    let mut data_directory = OsString::from("--user-data-dir=");
    data_directory.push(&launch.data_directory);
    let mut arguments: Vec<OsString> = [
        "--headless=new",
        "--remote-debugging-pipe",
        "--enable-unsafe-extension-debugging",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-startup-window",
    ]
    .map(OsString::from)
    .into();
    arguments.push(data_directory);
    if let Some(user_agent) = user_agent {
        arguments.push(format!("--user-agent={user_agent}").into());
    }
    arguments.extend(launch.extra_arguments.iter().map(OsString::from));
    arguments
}

/// The browser's own user agent without the word that says it has no window,
/// which sites turn away. `None` when there is nothing to change.
pub(crate) fn headed_user_agent(user_agent: &str) -> Option<String> {
    user_agent.contains("Headless").then(|| {
        user_agent
            .replace("HeadlessChrome", "Chrome")
            .replace("Headless", "")
    })
}

pub(crate) enum Supervise {
    Started,
    Stop,
}

pub(crate) struct Process {
    pub(crate) control: mpsc::Sender<Supervise>,
    /// Answers when the process has ended, with how it ended and the last it
    /// wrote.
    pub(crate) ended: oneshot::Receiver<String>,
}

#[cfg(not(unix))]
pub(crate) fn start(
    launch: &Launch,
    user_agent: Option<&str>,
    start_limit: Duration,
) -> Result<(PipeReader, PipeWriter, Process)> {
    bail!(
        "{} can't be run here: a browser is driven over file descriptors only Unix has \
         ({} arguments, {}s to start)",
        launch.program.display(),
        arguments(launch, user_agent).len(),
        start_limit.as_secs()
    )
}

/// Runs the browser with its commands on descriptor 3 and its answers on 4.
#[cfg(unix)]
pub(crate) fn start(
    launch: &Launch,
    user_agent: Option<&str>,
    start_limit: Duration,
) -> Result<(PipeReader, PipeWriter, Process)> {
    let (commands_reader, commands_writer) = std::io::pipe().context("couldn't make a pipe")?;
    let (answers_reader, answers_writer) = std::io::pipe().context("couldn't make a pipe")?;
    let mut command = util::command::new_std_command(&launch.program);
    command.args(arguments(launch, user_agent));
    let (control, orders) = mpsc::channel();
    let (spawned, spawning) = mpsc::channel();
    let (report, ended) = oneshot::channel();
    // The death signal follows the thread that started the process, so that
    // thread lives as long as the browser does.
    std::thread::Builder::new()
        .name("headless-browser".into())
        .spawn(move || {
            let child = spawn(command, commands_reader, answers_writer);
            let (mut child, errors) = match child {
                Ok(child) => child,
                Err(error) => {
                    spawned.send(Err(error)).ok();
                    return;
                }
            };
            spawned.send(Ok(())).ok();
            report
                .send(supervise(&mut child, errors, orders, start_limit))
                .ok();
        })
        .context("couldn't start a thread")?;
    spawning
        .recv()
        .context("the browser's thread ended")?
        .with_context(|| format!("couldn't run {}", launch.program.display()))?;
    Ok((answers_reader, commands_writer, Process { control, ended }))
}

/// The last the browser wrote to its standard error.
#[cfg(unix)]
struct Errors {
    last: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

// Already on a thread of its own, and `smol`'s command cannot keep the
// parent-death signal tied to it.
#[allow(clippy::disallowed_methods)]
#[cfg(unix)]
fn spawn(
    mut command: std::process::Command,
    commands: PipeReader,
    answers: PipeWriter,
) -> Result<(std::process::Child, Errors)> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;

    let (commands_descriptor, answers_descriptor) = (commands.as_raw_fd(), answers.as_raw_fd());
    #[cfg(target_os = "linux")]
    let parent = std::process::id();
    // SAFETY: between fork and exec only async-signal-safe calls are made
    // (fcntl, dup2, prctl, getppid), on descriptors `commands` and `answers`
    // keep open until after the spawn. They are moved above 3 and 4 first, so
    // that neither `dup2` can close the other, and `dup2` leaves the new ones
    // open across exec.
    unsafe {
        command.pre_exec(move || {
            let check = |result: libc::c_int| match result {
                -1 => Err(std::io::Error::last_os_error()),
                result => Ok(result),
            };
            let commands = check(libc::fcntl(commands_descriptor, libc::F_DUPFD_CLOEXEC, 10))?;
            let answers = check(libc::fcntl(answers_descriptor, libc::F_DUPFD_CLOEXEC, 10))?;
            check(libc::dup2(commands, 3))?;
            check(libc::dup2(answers, 4))?;
            #[cfg(target_os = "linux")]
            {
                check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM))?;
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::other("the editor has already ended"));
                }
            }
            Ok(())
        });
    }
    // A group of its own, so that a start that fails can end all of it.
    command.process_group(0);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let last = Arc::new(Mutex::new(Vec::new()));
    let (finished, done) = mpsc::channel();
    if let Some(mut errors) = child.stderr.take() {
        let last = last.clone();
        std::thread::Builder::new()
            .name("headless-browser-errors".into())
            .spawn(move || {
                const KEPT: usize = 4096;
                let mut chunk = [0; 1024];
                loop {
                    let read = match errors.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    let mut last = lock(&last);
                    last.extend_from_slice(chunk.get(..read).unwrap_or_default());
                    let excess = last.len().saturating_sub(KEPT);
                    last.drain(..excess);
                }
                finished.send(()).ok();
            })?;
    }
    Ok((child, Errors { last, done }))
}

/// Waits until told to stop, or until a start takes too long, then ends the
/// browser and says how it went.
#[cfg(unix)]
fn supervise(
    child: &mut std::process::Child,
    errors: Errors,
    orders: mpsc::Receiver<Supervise>,
    start_limit: Duration,
) -> String {
    let mut late = false;
    let mut started = false;
    let grace = match orders.recv_timeout(start_limit) {
        Ok(Supervise::Started) => {
            started = true;
            // Anything after this, or every sender gone, means stop.
            while matches!(orders.recv(), Ok(Supervise::Started)) {}
            Duration::from_secs(5)
        }
        Ok(Supervise::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => Duration::from_secs(2),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            late = true;
            Duration::ZERO
        }
    };
    let deadline = Instant::now() + grace;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.to_string(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            result => {
                if let Err(error) = result {
                    log::warn!("headless browser: {error}");
                }
                if let Err(error) = child.kill() {
                    log::warn!("headless browser: couldn't end it: {error}");
                }
                break match child.wait() {
                    Ok(status) => status.to_string(),
                    Err(error) => error.to_string(),
                };
            }
        }
    };
    if !started {
        end_group(child.id());
    }
    // A helper the browser left behind may hold its error stream open.
    errors.done.recv_timeout(Duration::from_secs(1)).ok();
    let last = String::from_utf8_lossy(&lock(&errors.last)).into_owned();
    let status = if late {
        format!("no answer in {} seconds", start_limit.as_secs())
    } else {
        status
    };
    format!("{status}\n{}", last.trim())
}

/// A wrapper script leaves its browser running, and hung, when only it is
/// ended.
#[cfg(unix)]
fn end_group(leader: u32) {
    let Ok(group) = libc::pid_t::try_from(leader) else {
        return;
    };
    // SAFETY: a system call on two numbers. `spawn` gave the browser this group,
    // which holds only what it started, and its number is not given to another
    // while any of those is left.
    if unsafe { libc::killpg(group, libc::SIGKILL) } == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            log::warn!("headless browser: couldn't end what it started: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> Launch {
        Launch {
            program: PathBuf::from("/usr/bin/chromium"),
            data_directory: PathBuf::from("/tmp/profile"),
            extra_arguments: vec!["--lang=vi".into()],
        }
    }

    #[test]
    fn the_data_of_every_snap_that_ran_is_found() -> Result<()> {
        let home = tempfile::tempdir()?;
        let wanted = home.path().join(".local/share/zode/browser");
        assert!(directories_of_snaps(&wanted, home.path())?.is_empty());
        std::fs::create_dir_all(home.path().join("snap/chromium/common"))?;
        std::fs::write(home.path().join("snap/.directory"), "a file manager's")?;
        let program = Path::new("/snap/bin/chromium");
        assert_eq!(
            directories_of_snaps(&wanted, home.path())?,
            [directory_under(program, &wanted, home.path())]
        );
        Ok(())
    }

    #[test]
    fn a_snap_folder_that_is_a_file_holds_no_snaps() -> Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::write(home.path().join("snap"), "")?;
        let wanted = home.path().join(".local/share/zode/browser");
        assert!(directories_of_snaps(&wanted, home.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn the_browser_is_started_headless_on_a_pipe_and_keeps_its_sandbox() {
        let arguments: Vec<String> = arguments(&launch(), None)
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        for wanted in [
            "--headless=new",
            "--remote-debugging-pipe",
            "--enable-unsafe-extension-debugging",
            "--user-data-dir=/tmp/profile",
            "--no-startup-window",
            "--lang=vi",
        ] {
            assert!(
                arguments.iter().any(|a| a == wanted),
                "{wanted}: {arguments:?}"
            );
        }
        assert!(!arguments.iter().any(|a| a.contains("no-sandbox")));
        assert!(
            !arguments
                .iter()
                .any(|a| a.starts_with("--remote-debugging-port"))
        );
        assert!(!arguments.iter().any(|a| a.starts_with("--user-agent")));
    }

    #[test]
    fn a_given_user_agent_is_passed_on() {
        let arguments = arguments(&launch(), Some("Agent/1"));
        assert!(arguments.contains(&OsString::from("--user-agent=Agent/1")));
    }

    #[test]
    fn the_user_agent_never_says_headless() {
        let headless = "Mozilla/5.0 (X11) Chrome/1 HeadlessChrome/151.0.0.0 Safari/537.36";
        assert_eq!(
            headed_user_agent(headless).as_deref(),
            Some("Mozilla/5.0 (X11) Chrome/1 Chrome/151.0.0.0 Safari/537.36")
        );
        assert_eq!(
            headed_user_agent("A HeadlessEdg/1.0").as_deref(),
            Some("A Edg/1.0")
        );
        assert_eq!(headed_user_agent("Mozilla/5.0 Chrome/151.0.0.0"), None);
    }

    fn program(folder: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(folder).expect("a folder");
        let file = folder.join(name);
        std::fs::write(&file, "#!/bin/sh\n").expect("a file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                .expect("permissions");
        }
        file
    }

    #[test]
    fn chrome_comes_before_chromium_and_a_snap_comes_last() {
        let temporary = tempfile::tempdir().expect("a folder");
        let snap = temporary.path().join("snap/bin");
        let system = temporary.path().join("system");
        let other = temporary.path().join("other");
        program(&snap, "google-chrome");
        let folders = [snap.clone()];
        let search = [system.clone(), other.clone()];
        assert_eq!(find_in(&search, &folders), Some(snap.join("google-chrome")));
        let chromium = program(&system, "chromium");
        assert_eq!(find_in(&search, &folders), Some(chromium));
        let brave = program(&other, "brave-browser");
        assert_eq!(find_in(&search, &folders), Some(brave));
        let chrome = program(&other, "google-chrome-stable");
        assert_eq!(find_in(&search, &folders), Some(chrome));
        assert_eq!(find_in(&[], &[]), None);
    }

    #[test]
    fn a_configured_path_is_taken_as_it_is() {
        let path = Path::new("/opt/somewhere/browser");
        assert_eq!(find_browser(Some(path)), Some(path.to_path_buf()));
    }

    #[test]
    fn a_snap_keeps_its_data_in_its_own_folder() {
        let home = Path::new("/home/someone");
        let wanted = Path::new("/home/someone/.local/share/zode/browser/one");
        assert_eq!(
            directory_under(Path::new("/snap/bin/chromium"), wanted, home),
            Path::new("/home/someone/snap/chromium/common/.local/share/zode/browser/one")
        );
        assert_eq!(
            directory_under(
                Path::new("/snap/brave/current/opt/brave.com/brave/brave"),
                Path::new("/data/profile"),
                home
            ),
            Path::new("/home/someone/snap/brave/common/data/profile")
        );
        assert_eq!(
            directory_under(Path::new("/usr/bin/google-chrome"), wanted, home),
            wanted
        );
        let inside = Path::new("/home/someone/snap/chromium/common/profile");
        assert_eq!(
            directory_under(Path::new("/snap/bin/chromium"), inside, home),
            inside
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_browser_that_does_not_start_leaves_its_last_words() {
        let temporary = tempfile::tempdir().expect("a folder");
        let broken = program(temporary.path(), "broken");
        std::fs::write(&broken, "#!/bin/sh\necho no display here >&2\nexit 3\n").expect("a file");
        let silent = program(temporary.path(), "silent");
        std::fs::write(&silent, "#!/bin/sh\nexec sleep 30\n").expect("a file");
        // The pipe of one that ends closes, and `Browser::launch` then stops it;
        // one that only stays silent is left to the time limit.
        for (program, limit, stopped, expected) in [
            (broken, Duration::from_secs(60), true, "no display here"),
            (
                silent,
                Duration::from_millis(100),
                false,
                "no answer in 0 seconds",
            ),
        ] {
            let launch = Launch {
                program,
                data_directory: temporary.path().join("data"),
                extra_arguments: Vec::new(),
            };
            let (_reader, _writer, process) = start(&launch, None, limit).expect("run");
            if stopped {
                process.control.send(Supervise::Stop).expect("supervised");
            }
            let ended = crate::connection::tests::wait(process.ended).expect("a report");
            assert!(ended.contains(expected), "{ended}");
        }
    }

    #[test]
    fn a_script_that_runs_a_snap_counts_as_one() {
        let temporary = tempfile::tempdir().expect("a folder");
        let script = temporary.path().join("chromium-browser");
        std::fs::write(&script, "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n").expect("a file");
        assert_eq!(
            directory_under(&script, Path::new("/data"), Path::new("/home/someone")),
            Path::new("/home/someone/snap/chromium/common/data")
        );
    }
}
