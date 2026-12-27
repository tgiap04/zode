//! The TCP ports this user's processes are listening on, and which checkout
//! each belongs to by the directory its process runs in -- what a dev server
//! started in a worktree looks like from outside.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::Pid;

/// How long a scan waits on `lsof` before giving up on it. It stats every
/// open file of the user's, and one on a hung network mount blocks it.
#[cfg(any(unix, test))]
const LSOF_DEADLINE: Duration = Duration::from_secs(10);

/// What tells a process apart from a later one given the same pid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub name: String,
    /// Seconds since the Unix epoch.
    pub start_time: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListeningPort {
    pub port: u16,
    pub pid: Pid,
    pub process_name: String,
    /// The process as the scan saw it; `None` until `ports_by_checkout` has
    /// matched it to a running process.
    pub identity: Option<ProcessIdentity>,
}

impl ListeningPort {
    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }
}

/// A running process as the scan reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessDetails {
    pub directory: Option<PathBuf>,
    pub identity: ProcessIdentity,
}

/// Every listening TCP port of the current user's processes, one entry per
/// (process, port) however many addresses it binds.
///
/// Through `lsof`, which macOS and most Linux desktops ship; without it there
/// is nothing to list rather than an error to show on every scan. Blocks for
/// as long as `lsof` runs, and fails once it has run for `LSOF_DEADLINE`.
#[cfg(unix)]
pub fn listening_ports() -> anyhow::Result<Vec<ListeningPort>> {
    match lsof("lsof") {
        Ok(ports) => Ok(ports),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            log::debug!("listing ports: lsof is not installed");
            Ok(Vec::new())
        }
        Err(error) => Err(anyhow::anyhow!("listing ports: lsof failed: {error}")),
    }
}

#[cfg(not(unix))]
pub fn listening_ports() -> anyhow::Result<Vec<ListeningPort>> {
    Ok(Vec::new())
}

/// The standard output of `command`, or a `TimedOut` error once it has run
/// for `deadline`, with the child killed rather than left to hold a thread.
/// Blocking, like `listening_ports`, which is the reason it may use
/// `std::process` directly.
#[cfg(unix)]
#[allow(clippy::disallowed_methods)]
fn output_within(
    mut command: std::process::Command,
    deadline: Duration,
) -> std::io::Result<Vec<u8>> {
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let Some(stdout) = child.stdout.take() else {
        return Err(std::io::Error::other("the child has no standard output"));
    };
    match read_within(stdout, deadline) {
        Ok(output) => {
            child.wait()?;
            Ok(output)
        }
        Err(error) => {
            child.kill().ok();
            child.wait()?;
            Err(error)
        }
    }
}

/// Everything `reader` yields until its end, or a `TimedOut` error once
/// `deadline` has passed. Reads on a thread of its own: a child that fills
/// its pipe blocks until someone drains it, and would then look hung to a
/// wait that only polls.
#[cfg_attr(not(unix), allow(dead_code))]
fn read_within(
    mut reader: impl std::io::Read + Send + 'static,
    deadline: Duration,
) -> std::io::Result<Vec<u8>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let read = reader.read_to_end(&mut output).map(|_| output);
        sender.send(read).ok();
    });
    receiver.recv_timeout(deadline).unwrap_or_else(|_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("gave up after {} s", deadline.as_secs_f32()),
        ))
    })
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Reads `lsof -F pcn`: a `p<pid>` line opens a process, `c<name>` names it,
/// and each `n<address>:<port>` is one listening socket of it.
pub fn parse_lsof(output: &str) -> Vec<ListeningPort> {
    let mut ports = Vec::new();
    let mut seen = HashSet::new();
    let mut pid = None;
    let mut name = String::new();
    for line in output.lines() {
        let Some((field, value)) = line.split_at_checked(1) else {
            continue;
        };
        match field {
            "p" => {
                pid = value.parse::<Pid>().ok();
                name.clear();
            }
            "c" => name = value.to_string(),
            "n" => {
                let Some(pid) = pid else { continue };
                let Some(port) = value
                    .rsplit_once(':')
                    .and_then(|(_, port)| port.parse::<u16>().ok())
                else {
                    continue;
                };
                if seen.insert((pid, port)) {
                    ports.push(ListeningPort {
                        port,
                        pid,
                        process_name: name.clone(),
                        identity: None,
                    });
                }
            }
            _ => {}
        }
    }
    ports.sort_by_key(|port| (port.port, port.pid));
    ports
}

/// A listening socket as `/proc/net/tcp` describes it: the process that holds
/// it is found by its inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListeningSocket {
    pub port: u16,
    pub user: u32,
    pub inode: u64,
}

const MAX_SOCKETS: usize = 4096;

pub fn parse_proc_net_tcp(contents: &str) -> Vec<ListeningSocket> {
    contents
        .lines()
        .filter_map(parse_socket_line)
        .take(MAX_SOCKETS)
        .collect()
}

/// A line of the table is `slot local remote state queues timer retransmits
/// user timeout inode ...`, addresses as `hex:PORT`. State `0A` is listening.
fn parse_socket_line(line: &str) -> Option<ListeningSocket> {
    let mut fields = line.split_ascii_whitespace();
    let local = fields.nth(1)?;
    if fields.nth(1)? != "0A" {
        return None;
    }
    let user = fields.nth(3)?.parse().ok()?;
    let inode = fields.nth(1)?.parse().ok()?;
    let port = u16::from_str_radix(local.rsplit_once(':')?.1, 16).ok()?;
    (port != 0).then_some(ListeningSocket { port, user, inode })
}

/// The listening TCP ports of `user`'s processes, as `proc_root` (`/proc`)
/// describes them. A port whose holder cannot be read has pid 0 and no name.
/// Blocking; fails once the walk of the processes has taken `deadline`.
#[cfg(unix)]
pub fn proc_listening_ports(
    proc_root: &std::path::Path,
    user: u32,
    deadline: Duration,
) -> anyhow::Result<Vec<ListeningPort>> {
    use std::io::Read as _;

    const MAX_TABLE_BYTES: u64 = 8 * 1024 * 1024;
    let read_table = |name: &str| -> std::io::Result<String> {
        let mut contents = String::new();
        std::fs::File::open(proc_root.join("net").join(name))?
            .take(MAX_TABLE_BYTES)
            .read_to_string(&mut contents)?;
        Ok(contents)
    };
    let mut sockets = parse_proc_net_tcp(
        &read_table("tcp").map_err(|error| anyhow::anyhow!("reading net/tcp: {error}"))?,
    );
    // A kernel without IPv6 has no `tcp6`.
    match read_table("tcp6") {
        Ok(contents) => sockets.extend(parse_proc_net_tcp(&contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => anyhow::bail!("reading net/tcp6: {error}"),
    }
    sockets.retain(|socket| socket.user == user);

    let mut unheld: HashMap<u64, u16> = sockets
        .iter()
        .map(|socket| (socket.inode, socket.port))
        .collect();
    let mut ports = Vec::new();
    let mut held = HashSet::new();
    let started = std::time::Instant::now();
    for entry in std::fs::read_dir(proc_root)? {
        if unheld.is_empty() {
            break;
        }
        anyhow::ensure!(
            started.elapsed() < deadline,
            "reading the processes took more than {} s",
            deadline.as_secs_f32()
        );
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<Pid>().ok())
        else {
            continue;
        };
        // Another user's, or gone since it was listed: neither can be read.
        let Ok(descriptors) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let mut name = None;
        for descriptor in descriptors.flatten() {
            let Some(port) = std::fs::read_link(descriptor.path())
                .ok()
                .and_then(|target| socket_inode(&target))
                .and_then(|inode| unheld.remove(&inode))
            else {
                continue;
            };
            let name = name.get_or_insert_with(|| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .map(|name| name.trim_end().to_string())
                    .unwrap_or_default()
            });
            if held.insert((port, pid)) {
                ports.push(ListeningPort {
                    port,
                    pid,
                    process_name: name.clone(),
                    identity: None,
                });
            }
        }
    }
    let held_ports: HashSet<u16> = ports.iter().map(|port| port.port).collect();
    let mut unnamed: Vec<u16> = unheld
        .into_values()
        .filter(|port| !held_ports.contains(port))
        .collect();
    unnamed.sort_unstable();
    unnamed.dedup();
    ports.extend(unnamed.into_iter().map(|port| ListeningPort {
        port,
        pid: 0,
        process_name: String::new(),
        identity: None,
    }));
    ports.sort_by_key(|port| (port.port, port.pid));
    Ok(ports)
}

/// The inode in the `socket:[inode]` a socket's descriptor links to.
#[cfg(unix)]
fn socket_inode(target: &std::path::Path) -> Option<u64> {
    target
        .to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// The listening ports of the user this process runs as, for another machine
/// to be told of: from `/proc` on Linux and `lsof` on macOS. Unlike
/// `listening_ports`, a machine where neither works is an error that says so.
/// Blocking.
#[cfg(target_os = "linux")]
pub fn own_listening_ports() -> anyhow::Result<Vec<ListeningPort>> {
    let user = unsafe { libc_getuid() };
    proc_listening_ports(std::path::Path::new("/proc"), user, LSOF_DEADLINE)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn own_listening_ports() -> anyhow::Result<Vec<ListeningPort>> {
    // A server started over SSH often has no `/usr/sbin` on its `PATH`.
    for program in ["lsof", "/usr/sbin/lsof"] {
        match lsof(program) {
            Ok(ports) => return Ok(ports),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => anyhow::bail!("lsof failed: {error}"),
        }
    }
    anyhow::bail!("lsof is not installed")
}

#[cfg(not(unix))]
pub fn own_listening_ports() -> anyhow::Result<Vec<ListeningPort>> {
    anyhow::bail!("listing ports is not supported on a Windows machine")
}

#[cfg(unix)]
fn lsof(program: &str) -> std::io::Result<Vec<ListeningPort>> {
    let user = unsafe { libc_getuid() };
    // Blocking by design: callers run this on a background thread. An async
    // child would be driven by smol's reactor thread, outside the executor
    // the caller (and GPUI's test scheduler) runs on.
    #[allow(clippy::disallowed_methods)]
    let mut command = std::process::Command::new(program);
    // `-a` because lsof ORs its selections otherwise: every file of the
    // user's, plus every listening socket of anyone's.
    command
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-F", "pcn", "-u"])
        .arg(user.to_string());
    // lsof exits 1 when nothing matched, with the same empty listing.
    let stdout = output_within(command, LSOF_DEADLINE)?;
    Ok(parse_lsof(&String::from_utf8_lossy(&stdout)))
}

/// The working directory and identity of each process in `pids` that is
/// still running.
pub fn process_details(pids: &[Pid]) -> HashMap<Pid, ProcessDetails> {
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pids: Vec<SysPid> = pids.iter().map(|pid| SysPid::from_u32(*pid)).collect();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    pids.iter()
        .filter_map(|pid| {
            let process = system.process(*pid)?;
            Some((
                pid.as_u32(),
                ProcessDetails {
                    directory: process.cwd().map(|cwd| cwd.to_path_buf()),
                    identity: identity_of(process),
                },
            ))
        })
        .collect()
}

fn identity_of(process: &sysinfo::Process) -> ProcessIdentity {
    ProcessIdentity {
        name: process.name().to_string_lossy().into_owned(),
        start_time: process.start_time(),
    }
}

/// The processes in `pids` started as one of `programs`, matched by the
/// file name of the program without its extension.
pub fn processes_running(pids: &[Pid], programs: &[&str]) -> HashSet<Pid> {
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pids: Vec<SysPid> = pids.iter().map(|pid| SysPid::from_u32(*pid)).collect();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    pids.iter()
        .filter(|pid| {
            system
                .process(**pid)
                .is_some_and(|process| runs_one_of(process.cmd(), programs))
        })
        .map(|pid| pid.as_u32())
        .collect()
}

/// Whether `argv` starts one of `programs`: by its first word, or by its
/// second when the first is a script runtime. The process name is no help:
/// Claude Code's is its version number.
fn runs_one_of(argv: &[std::ffi::OsString], programs: &[&str]) -> bool {
    const RUNTIMES: &[&str] = &["node", "bun", "deno"];
    let Some(first) = argv.first() else {
        return false;
    };
    if is_one_of(first, programs) {
        return true;
    }
    RUNTIMES.contains(&program_names(first).0.as_str())
        && argv
            .get(1)
            .is_some_and(|second| is_one_of(second, programs))
}

fn is_one_of(word: &std::ffi::OsString, programs: &[&str]) -> bool {
    let (stem, installed_as) = program_names(word);
    programs.contains(&stem.as_str())
        || installed_as.is_some_and(|name| programs.contains(&name.as_str()))
}

/// The program `word` runs: the stem of its file name and, when that file is
/// named for a version (`~/.local/share/claude/versions/2.1.353`), the
/// directory two levels up that the versions are kept in.
fn program_names(word: &std::ffi::OsString) -> (String, Option<String>) {
    let word = word.to_string_lossy();
    // Split by hand rather than with `Path`: a Windows path is not split on
    // `\` on Unix, and the scan reads whatever argv a process reports.
    let mut parts = word.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or_default();
    let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
    let is_version = name.starts_with(|character: char| character.is_ascii_digit())
        && name
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.');
    let installed_as = if is_version {
        parts.nth(1).map(str::to_string)
    } else {
        None
    };
    (stem.to_string(), installed_as)
}

/// Files each port under the checkout its process runs in. A process inside
/// a worktree nested in another checkout goes to the innermost one; a process
/// outside every checkout is left out, and so is every process in `skip`.
///
/// One chip per port and checkout: a server that forks workers onto its
/// socket lists the port under each of them, and the lowest pid, the one
/// that forked the rest, stands for them all.
///
/// Touches the disk to resolve each checkout's symlinks, as the process
/// directories the OS reports already are.
pub fn ports_by_checkout(
    ports: Vec<ListeningPort>,
    processes: &HashMap<Pid, ProcessDetails>,
    checkouts: &[PathBuf],
    skip: &HashSet<Pid>,
) -> HashMap<PathBuf, Vec<ListeningPort>> {
    let resolved: Vec<(PathBuf, &PathBuf)> = checkouts
        .iter()
        .map(|checkout| {
            let resolved = std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.clone());
            (resolved, checkout)
        })
        .collect();
    let mut by_checkout: HashMap<PathBuf, Vec<ListeningPort>> = HashMap::new();
    let mut filed = HashSet::new();
    let mut ports = ports;
    ports.sort_by_key(|port| (port.port, port.pid));
    for mut port in ports {
        if skip.contains(&port.pid) {
            continue;
        }
        let Some(process) = processes.get(&port.pid) else {
            continue;
        };
        let Some(directory) = process.directory.as_ref() else {
            continue;
        };
        let innermost = resolved
            .iter()
            .filter(|(resolved, _)| directory.starts_with(resolved))
            .max_by_key(|(resolved, _)| resolved.components().count());
        let Some((_, checkout)) = innermost else {
            continue;
        };
        if !filed.insert(((*checkout).clone(), port.port)) {
            continue;
        }
        port.identity = Some(process.identity.clone());
        by_checkout
            .entry((*checkout).clone())
            .or_default()
            .push(port);
    }
    by_checkout
}

/// Asks the process behind `port` to stop (SIGTERM on Unix), the way closing
/// its terminal would -- only if it is still the process the scan saw. A pid
/// is reused once its process exits, and the reader confirmed stopping that
/// one, not whatever runs under its number now.
pub fn stop_process(port: &ListeningPort) -> anyhow::Result<()> {
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, Signal, System};
    anyhow::ensure!(port.pid > 1, "refusing to stop process {}", port.pid);
    let pid = SysPid::from_u32(port.pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let process = system.process(pid);
    check_identity(port, process.map(identity_of))?;
    let process =
        process.ok_or_else(|| anyhow::anyhow!("process {} is no longer running", port.pid))?;
    let sent = process
        .kill_with(Signal::Term)
        .unwrap_or_else(|| process.kill());
    anyhow::ensure!(sent, "could not stop process {}", port.pid);
    Ok(())
}

/// Whether `live`, what runs under `port.pid` now, is the process the scan
/// recorded for `port`.
fn check_identity(port: &ListeningPort, live: Option<ProcessIdentity>) -> anyhow::Result<()> {
    let Some(scanned) = port.identity.as_ref() else {
        anyhow::bail!(
            "process {} was never matched to a running process; scan again",
            port.pid
        );
    };
    match live {
        None => anyhow::bail!("process {} is no longer running", port.pid),
        Some(live) if live != *scanned => anyhow::bail!(
            "{} (pid {}) is no longer running; pid {} now belongs to {}",
            scanned.name,
            port.pid,
            port.pid,
            live.name
        ),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const LSOF: &str = "p501\ncnode\nf23\nn*:3000\nf24\nn[::1]:3000\np777\ncvite\nf9\nn127.0.0.1:5173\np888\ncpython3\nf4\nnlocalhost:http-alt\n";

    fn identity(name: &str, start_time: u64) -> ProcessIdentity {
        ProcessIdentity {
            name: name.into(),
            start_time,
        }
    }

    /// Each process at `directory`, as the scan would read it.
    fn processes(directories: &[(Pid, &str)]) -> HashMap<Pid, ProcessDetails> {
        directories
            .iter()
            .map(|(pid, directory)| {
                (
                    *pid,
                    ProcessDetails {
                        directory: Some(PathBuf::from(directory)),
                        identity: identity("node", 1_000 + u64::from(*pid)),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn each_process_port_is_listed_once_whatever_it_binds() {
        assert_eq!(
            parse_lsof(LSOF),
            [
                ListeningPort {
                    port: 3000,
                    pid: 501,
                    process_name: "node".into(),
                    identity: None,
                },
                ListeningPort {
                    port: 5173,
                    pid: 777,
                    process_name: "vite".into(),
                    identity: None,
                },
            ],
            "a port lsof printed by service name is not a number and is skipped"
        );
    }

    #[test]
    fn empty_or_garbled_output_lists_nothing() {
        assert!(parse_lsof("").is_empty());
        assert!(
            parse_lsof("n*:3000\n\nx\n").is_empty(),
            "a socket with no process"
        );
    }

    #[test]
    fn a_port_goes_to_the_innermost_checkout_its_process_runs_in() {
        let ports = parse_lsof(LSOF);
        let processes = processes(&[(501, "/repo/web"), (777, "/repo/.worktrees/feature/app")]);
        let checkouts = [
            PathBuf::from("/repo"),
            PathBuf::from("/repo/.worktrees/feature"),
            PathBuf::from("/repo-other"),
        ];
        let by_checkout = ports_by_checkout(ports, &processes, &checkouts, &HashSet::new());
        assert_eq!(by_checkout[Path::new("/repo")][0].port, 3000);
        assert_eq!(
            by_checkout[Path::new("/repo/.worktrees/feature")][0].port,
            5173
        );
        assert!(!by_checkout.contains_key(Path::new("/repo-other")));
    }

    #[test]
    fn a_filed_port_carries_the_identity_the_scan_saw() {
        let by_checkout = ports_by_checkout(
            parse_lsof("p501\ncnode\nn*:3000\n"),
            &processes(&[(501, "/repo")]),
            &[PathBuf::from("/repo")],
            &HashSet::new(),
        );
        assert_eq!(
            by_checkout[Path::new("/repo")][0].identity,
            Some(identity("node", 1_501))
        );
    }

    #[test]
    fn a_process_outside_every_checkout_or_with_no_directory_is_left_out() {
        let ports = parse_lsof(LSOF);
        let mut processes = processes(&[(501, "/elsewhere"), (777, "/repo")]);
        if let Some(process) = processes.get_mut(&777) {
            process.directory = None;
        }
        let by_checkout = ports_by_checkout(
            ports,
            &processes,
            &[PathBuf::from("/repo")],
            &HashSet::new(),
        );
        assert!(by_checkout.is_empty());
    }

    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_inside() {
        let ports = parse_lsof("p1\ncnode\nn*:4000\n");
        assert!(
            ports_by_checkout(
                ports,
                &processes(&[(1, "/repo-two")]),
                &[PathBuf::from("/repo")],
                &HashSet::new()
            )
            .is_empty()
        );
    }

    /// A server that forks workers onto its socket (node's cluster, gunicorn)
    /// has lsof list the port under every worker.
    #[test]
    fn workers_sharing_a_port_show_as_one_chip_for_the_parent() {
        let ports =
            parse_lsof("p900\ncnode\nn*:3000\np901\ncnode\nn*:3000\np902\ncnode\nn*:3000\n");
        let by_checkout = ports_by_checkout(
            ports,
            &processes(&[(900, "/repo"), (901, "/repo"), (902, "/repo/src")]),
            &[PathBuf::from("/repo")],
            &HashSet::new(),
        );
        let chips: Vec<_> = by_checkout[Path::new("/repo")]
            .iter()
            .map(|port| (port.port, port.pid))
            .collect();
        assert_eq!(chips, [(3000, 900)]);
    }

    /// The OS reports a process's directory with symlinks resolved (macOS's
    /// `/tmp` is `/private/tmp`), while a checkout is listed as it was opened.
    /// Windows lets only an elevated process, or one in Developer Mode, make a
    /// symlink. A junction needs neither and resolves the same way.
    #[cfg(windows)]
    #[allow(
        clippy::disallowed_methods,
        reason = "a synchronous test with no executor for the command to block"
    )]
    fn link_directory(real: &std::path::Path, link: &std::path::Path) {
        if std::os::windows::fs::symlink_dir(real, link).is_ok() {
            return;
        }
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(real)
            .output()
            .expect("run mklink");
        assert!(
            made.status.success(),
            "link to the checkout's parent: {made:?}"
        );
    }

    #[test]
    fn a_checkout_opened_through_a_symlink_still_finds_its_processes() {
        let root = std::env::temp_dir().join(format!(
            "listening-ports-symlink-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let real = root.join("real");
        let checkout = real.join("repo");
        let link = root.join("link");
        std::fs::create_dir_all(&checkout).expect("create the checkout");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).expect("link to the checkout's parent");
        #[cfg(windows)]
        link_directory(&real, &link);
        let resolved = std::fs::canonicalize(&checkout).expect("resolve the checkout");
        let opened_as = link.join("repo");

        let by_checkout = ports_by_checkout(
            parse_lsof("p501\ncnode\nn*:3000\n"),
            &processes(&[(501, &resolved.join("web").to_string_lossy())]),
            std::slice::from_ref(&opened_as),
            &HashSet::new(),
        );
        std::fs::remove_dir_all(&root).ok();

        assert_eq!(
            by_checkout
                .get(&opened_as)
                .map(|ports| ports.iter().map(|port| port.port).collect::<Vec<_>>()),
            Some(vec![3000]),
            "filed under the path the checkout was opened as: {by_checkout:?}"
        );
    }

    /// An agent CLI runs in the checkout and listens on a port of its own
    /// (Claude Code's IDE bridge, opencode's server). That is not a dev server;
    /// one the agent starts is a process of its own and still counts.
    #[test]
    fn a_port_of_a_skipped_process_is_left_out() {
        let ports = parse_lsof(
            "p10
c2.1.353
n127.0.0.1:56460
p11\ncnode
n*:3000
",
        );
        let by_checkout = ports_by_checkout(
            ports,
            &processes(&[(10, "/repo"), (11, "/repo")]),
            &[PathBuf::from("/repo")],
            &HashSet::from([10]),
        );
        let ports: Vec<_> = by_checkout[Path::new("/repo")]
            .iter()
            .map(|port| port.port)
            .collect();
        assert_eq!(ports, [3000]);
    }

    /// Claude Code's process is named for its version ("2.1.353"), so the
    /// program is read from how it was started. A CLI shipped as a script runs
    /// under node or bun, and its own path is the second word.
    #[test]
    fn a_process_is_known_by_the_program_it_was_started_as() {
        let programs = ["claude", "codex", "opencode"];
        let runs = |argv: &[&str]| {
            let argv: Vec<std::ffi::OsString> = argv.iter().map(Into::into).collect();
            runs_one_of(&argv, &programs)
        };
        assert!(runs(&["/Users/me/.local/bin/claude", "--resume", "abc"]));
        assert!(runs(&["opencode", "serve"]));
        assert!(runs(&[
            "node",
            "/usr/local/lib/node_modules/@openai/codex/bin/codex.js"
        ]));
        assert!(runs(&["C:\\Tools\\claude.exe"]));
        assert!(!runs(&["python3", "-m", "http.server", "8765"]));
        assert!(
            !runs(&["node", "server.js", "claude"]),
            "an argument is not the program"
        );
        assert!(
            !runs(&["/opt/claude-tools/vite"]),
            "a directory is not the program"
        );
        assert!(!runs(&[]));
    }

    /// Claude Code's installer keeps each version as a file named for it and
    /// links `~/.local/bin/claude` there; a process started through the link
    /// reports the versioned path.
    #[test]
    fn a_cli_started_by_its_versioned_path_is_known_by_its_install_directory() {
        let programs = ["claude", "codex", "opencode"];
        let runs = |argv: &[&str]| {
            let argv: Vec<std::ffi::OsString> = argv.iter().map(Into::into).collect();
            runs_one_of(&argv, &programs)
        };
        assert!(runs(&["/Users/me/.local/share/claude/versions/2.1.353"]));
        assert!(runs(&["C:\\Users\\me\\claude\\versions\\2.1.353", "-p"]));
        assert!(
            !runs(&["/opt/python/versions/3.12.1"]),
            "a versioned program that is not an agent"
        );
        assert!(
            !runs(&["/Users/me/claude/bin/server"]),
            "the directory counts only for a file named for a version"
        );
    }

    #[test]
    fn only_the_process_the_scan_saw_is_stopped() {
        let port = ListeningPort {
            port: 3000,
            pid: 501,
            process_name: "node".into(),
            identity: Some(identity("node", 1_700_000_000)),
        };
        assert!(check_identity(&port, Some(identity("node", 1_700_000_000))).is_ok());

        let reused = check_identity(&port, Some(identity("node", 1_700_000_500)))
            .expect_err("a later process under the same pid");
        assert!(reused.to_string().contains("no longer"), "{reused}");
        assert!(
            check_identity(&port, Some(identity("sshd", 1_700_000_000))).is_err(),
            "another program under the same pid"
        );
        assert!(
            check_identity(&port, None).is_err(),
            "a process that has exited"
        );
        let unscanned = ListeningPort {
            identity: None,
            ..port
        };
        assert!(
            check_identity(&unscanned, Some(identity("node", 1_700_000_000))).is_err(),
            "a port the scan never matched to a process"
        );
    }

    #[test]
    fn init_and_the_kernel_are_never_stopped() {
        for pid in [0, 1] {
            let port = ListeningPort {
                port: 80,
                pid,
                process_name: "launchd".into(),
                identity: Some(identity("launchd", 1)),
            };
            assert!(stop_process(&port).is_err(), "pid {pid}");
        }
    }

    #[test]
    fn a_running_process_is_identified_as_the_scan_would() {
        let own = std::process::id();
        let details = process_details(&[own]);
        let identity = &details
            .get(&own)
            .expect("this test's own process is running")
            .identity;
        assert!(!identity.name.is_empty());
        assert!(identity.start_time > 0);

        // `stop_process` refreshes with nothing extra; it has to read the
        // same identity, or every stop would be refused.
        use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, System};
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[SysPid::from_u32(own)]),
            true,
            ProcessRefreshKind::nothing(),
        );
        let live = system.process(SysPid::from_u32(own)).map(identity_of);
        assert_eq!(live.as_ref(), Some(identity));
    }

    /// A stand-in for a hung `lsof`: its output never ends. Not a real
    /// child process, which `sysinfo_process_sampler_tests` running in the
    /// same process would count as a descendant of the test binary.
    #[test]
    fn output_that_never_ends_is_given_up_on_at_the_deadline() {
        let (reader, writer) = std::io::pipe().expect("a pipe");
        let started = std::time::Instant::now();
        let error =
            read_within(reader, Duration::from_millis(100)).expect_err("the writer is still open");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);
    }

    #[test]
    fn output_that_ends_within_the_deadline_is_returned_whole() {
        let output = read_within(std::io::Cursor::new(b"p1\ncnode\n".to_vec()), LSOF_DEADLINE)
            .expect("the output ends");
        assert_eq!(output, b"p1\ncnode\n");
    }

    const PROC_TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000   501        0 111 1 0000000000000000 100 0 0 10 0
   1: 00000000:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 222 1 0000000000000000 100 0 0 10 0
   2: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000   501        0 333 1 0000000000000000 100 0 0 10 0
";
    const PROC_TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:14EB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000   501        0 444 1 0000000000000000 100 0 0 10 0
   1: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000   501        0 555 1 0000000000000000 100 0 0 10 0
";

    #[test]
    fn only_listening_sockets_are_read_from_the_proc_table() {
        let sockets = parse_proc_net_tcp(PROC_TCP);
        assert_eq!(
            sockets,
            [
                ListeningSocket {
                    port: 3000,
                    user: 501,
                    inode: 111
                },
                ListeningSocket {
                    port: 5173,
                    user: 0,
                    inode: 222
                },
            ]
        );
        let ports: Vec<u16> = parse_proc_net_tcp(PROC_TCP6)
            .iter()
            .map(|socket| socket.port)
            .collect();
        assert_eq!(
            ports,
            [5355, 3000],
            "IPv6 addresses are longer, not different"
        );
    }

    #[test]
    fn a_damaged_or_empty_proc_table_reads_what_it_can() {
        assert!(parse_proc_net_tcp("").is_empty());
        let damaged = "header
   0: nonsense
   1: 0100007F:ZZZZ 00000000:0000 0A 0:0 0:0 0 501 0 1
   2: 0100007F:0000 00000000:0000 0A 0:0 0:0 0 501 0 2
   3: 0100007F:1FFFF 00000000:0000 0A 0:0 0:0 0 501 0 3
   4: 0100007F:0050 00000000:0000 0A 0:0 0:0 0 nobody 0 4
\u{0}\u{1}
   5: 0100007F:0050 00000000:0000 0A 0:0 0:0 0 501 0 5";
        assert_eq!(
            parse_proc_net_tcp(damaged),
            [ListeningSocket {
                port: 80,
                user: 501,
                inode: 5
            }]
        );
    }

    #[test]
    fn a_huge_proc_table_is_cut_off() {
        let line = "   0: 0100007F:0050 00000000:0000 0A 0:0 0:0 0 501 0 5\n";
        let table = format!("header\n{}", line.repeat(20_000));
        assert_eq!(parse_proc_net_tcp(&table).len(), MAX_SOCKETS);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_goes_to_the_process_that_holds_it() {
        let root = tempfile::tempdir().unwrap();
        let proc_root = root.path();
        std::fs::create_dir(proc_root.join("net")).unwrap();
        std::fs::write(proc_root.join("net/tcp"), PROC_TCP).unwrap();
        std::fs::write(proc_root.join("net/tcp6"), PROC_TCP6).unwrap();
        std::fs::create_dir_all(proc_root.join("501/fd")).unwrap();
        std::fs::write(proc_root.join("501/comm"), "node\n").unwrap();
        std::os::unix::fs::symlink("socket:[111]", proc_root.join("501/fd/3")).unwrap();
        std::os::unix::fs::symlink("socket:[555]", proc_root.join("501/fd/4")).unwrap();
        std::os::unix::fs::symlink("/dev/null", proc_root.join("501/fd/0")).unwrap();
        std::fs::create_dir_all(proc_root.join("self/fd")).unwrap();

        let ports = proc_listening_ports(proc_root, 501, Duration::from_secs(10)).unwrap();
        assert_eq!(
            ports,
            [
                ListeningPort {
                    port: 3000,
                    pid: 501,
                    process_name: "node".into(),
                    identity: None,
                },
                ListeningPort {
                    port: 5355,
                    pid: 0,
                    process_name: String::new(),
                    identity: None,
                },
            ],
            "another user's port is left out, one whose holder cannot be read is still listed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_machine_without_the_proc_table_says_so() {
        let root = tempfile::tempdir().unwrap();
        assert!(proc_listening_ports(root.path(), 501, Duration::from_secs(10)).is_err());
    }
}
