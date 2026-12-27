//! Ordinary terminals under the host, over a real socket and with real ptys.

use std::{
    io::Read as _,
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    client::{
        AttachedTerminal, FoundTerminal, FromHost, Replayed, ToHost, attach, attach_terminal, kill,
        list, list_terminals, record, start, start_terminal,
    },
    host::{MAX_TERMINALS, serve_until_idle_for},
    protocol::{Hosted, Launch, Size},
    replay::MAX_BYTES,
    tests::{LIMIT, SIZE, begin_host, read_exit, read_until, say, shell},
};

const NO_PROGRAM: &str = "not-needed";

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LIMIT, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn begin(directory: &Path, id: &str, launch: Launch) -> AttachedTerminal {
    start_terminal(directory, Path::new(NO_PROGRAM), id.into(), launch).unwrap()
}

fn terminals(directory: &Path) -> Vec<Hosted> {
    list_terminals(directory)
        .unwrap()
        .expect("this host has them")
}

/// Lets go of a terminal, as a window that closes does, and waits for the host
/// to have noticed.
fn leave(directory: &Path, id: &str, terminal: AttachedTerminal) {
    drop(terminal);
    wait_until("the tab was never let go of", || {
        terminals(directory)
            .iter()
            .all(|listed| listed.id != id || !listed.attached)
    });
}

fn come_back(directory: &Path, id: &str) -> AttachedTerminal {
    match attach_terminal(directory, id.into()).unwrap() {
        FoundTerminal::Attached(terminal) => terminal,
        FoundTerminal::InUse => panic!("{id} is in use"),
        FoundTerminal::Ended => panic!("{id} has ended"),
    }
}

fn text(replay: &[Replayed]) -> String {
    replay
        .iter()
        .map(|piece| match piece {
            Replayed::Output(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            Replayed::Size(_) => String::new(),
        })
        .collect()
}

fn last_size(replay: &[Replayed]) -> Option<Size> {
    replay.iter().rev().find_map(|piece| match piece {
        Replayed::Size(size) => Some(*size),
        Replayed::Output(_) => None,
    })
}

fn is_running(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(i32::try_from(pid).unwrap(), 0) == 0 }
}

/// The number printed after `name=`.
fn printed_number(seen: &str, name: &str) -> u32 {
    let (_, rest) = seen.rsplit_once(&format!("{name}=")).unwrap();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap()
}

#[test]
fn a_terminal_comes_back_as_it_was_left() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let host = begin_host(&directory);
    let wide = Size {
        columns: 132,
        rows: 40,
    };

    let first = begin(&directory, "a", shell(dir.path()));
    say(&first.attached, "echo \"[$HOSTED_WORD]\"");
    read_until(&first.attached, "[marmalade]");
    first
        .attached
        .commands
        .send_blocking(ToHost::Resize(wide))
        .unwrap();
    say(&first.attached, "stty size; echo wi''de");
    assert!(read_until(&first.attached, "wide").contains("40 132"));
    let pid = first.attached.agent.pid;
    leave(&directory, "a", first);

    let again = come_back(&directory, "a");
    assert_eq!(again.attached.agent.pid, pid, "the same process");
    let seen = text(&again.replay);
    let word = seen.find("[marmalade]").expect("what was drawn first");
    assert!(word < seen.find("40 132").expect("and what came after"));
    assert_eq!(
        last_size(&again.replay),
        Some(wide),
        "nobody resized it since"
    );
    say(&again.attached, "exit 3");
    assert_eq!(read_exit(&again.attached), Some(3));
    drop(again);
    host.join().unwrap();
}

#[test]
fn what_is_recorded_is_replayed_and_never_reaches_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    // It gives back whatever it is sent, as does the tty before it.
    let echoing = Launch {
        program: "/bin/cat".into(),
        args: Vec::new(),
        ..shell(dir.path())
    };
    let first = begin(&directory, "a", echoing);
    say(&first.attached, "before");
    read_until(&first.attached, "before\r\nbefore\r\n");

    record(&directory, "a".into(), b"<reset>".to_vec()).unwrap();
    say(&first.attached, "after");
    let live = read_until(&first.attached, "after\r\nafter\r\n");
    assert!(!live.contains("<reset>"), "it is for later: {live:?}");
    leave(&directory, "a", first);

    let seen = text(&come_back(&directory, "a").replay);
    assert_eq!(seen.matches("<reset>").count(), 1, "{seen:?}");
    let reset = seen.find("<reset>").unwrap();
    assert!(seen.find("before").unwrap() < reset);
    assert!(reset < seen.find("after").unwrap());

    record(&directory, "gone".into(), b"x".to_vec()).expect("an ended one is no error");
    kill(&directory, "a".into()).unwrap();
}

#[test]
fn a_terminal_that_is_shown_is_not_taken_from_its_tab() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);

    let shown = begin(&directory, "a", shell(dir.path()));
    assert!(matches!(
        attach_terminal(&directory, "a".into()).unwrap(),
        FoundTerminal::InUse
    ));
    say(&shown.attached, "echo st''ill");
    read_until(&shown.attached, "still");
    leave(&directory, "a", shown);

    // Two windows that restore at the same moment.
    let rivals: Vec<_> = (0..8)
        .map(|_| {
            let directory = directory.clone();
            std::thread::spawn(move || attach_terminal(&directory, "a".into()).unwrap())
        })
        .collect();
    let found: Vec<_> = rivals
        .into_iter()
        .map(|rival| rival.join().unwrap())
        .collect();
    let attached = found
        .iter()
        .filter(|found| matches!(found, FoundTerminal::Attached(_)))
        .count();
    assert_eq!(attached, 1);
    kill(&directory, "a".into()).unwrap();
}

#[test]
fn terminals_and_agents_are_kept_apart() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let _agent = start(
        &directory,
        Path::new(NO_PROGRAM),
        "agent".into(),
        shell(dir.path()),
    )
    .unwrap();
    let _terminal = begin(&directory, "terminal", shell(dir.path()));

    // What an app that knows nothing of terminals asks.
    let agents = list(&directory).unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].id, "agent");
    assert!(
        attach(&directory, "terminal".into(), SIZE)
            .unwrap()
            .is_none()
    );
    let listed = terminals(&directory);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "terminal");
    assert!(listed[0].attached);
    assert!(matches!(
        attach_terminal(&directory, "agent".into()).unwrap(),
        FoundTerminal::Ended
    ));
    kill(&directory, "agent".into()).unwrap();
    kill(&directory, "terminal".into()).unwrap();
}

#[test]
fn terminals_leave_the_agents_their_places() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let quiet = || Launch {
        program: "/bin/cat".into(),
        args: Vec::new(),
        ..shell(dir.path())
    };
    let _all: Vec<_> = (0..MAX_TERMINALS)
        .map(|index| begin(&directory, &index.to_string(), quiet()))
        .collect();
    let refused = start_terminal(
        &directory,
        Path::new(NO_PROGRAM),
        "one more".into(),
        quiet(),
    );
    let error = refused.err().expect("there is a limit");
    assert!(
        format!("{error:#}").contains("too many terminals"),
        "{error:#}"
    );
    start(&directory, Path::new(NO_PROGRAM), "agent".into(), quiet()).unwrap();
    kill(&directory, "agent".into()).unwrap();
    for index in 0..MAX_TERMINALS {
        kill(&directory, index.to_string()).unwrap();
    }
    wait_until("some were not ended", || terminals(&directory).is_empty());
}

#[test]
fn a_program_that_ignores_the_hang_up_goes_with_its_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let terminal = begin(&directory, "a", shell(dir.path()));
    let shell_pid = terminal.attached.agent.pid;
    say(
        &terminal.attached,
        "set -m; sh -c 'trap \"\" HUP TERM INT; echo stubborn=$$; echo re\"\"ady; while :; do sleep 1; done'",
    );
    let pid = printed_number(&read_until(&terminal.attached, "ready"), "stubborn");
    assert!(is_running(pid));

    kill(&directory, "a".into()).unwrap();
    wait_until("it was left running", || !is_running(pid));
    wait_until("its shell was left running", || !is_running(shell_pid));
    wait_until("it is still listed", || terminals(&directory).is_empty());
}

#[test]
fn what_nobody_reads_is_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let mark = dir.path().join("mark");
    let terminal = begin(&directory, "a", shell(dir.path()));
    say(
        &terminal.attached,
        "sleep 1; yes 'a line of a burst' | head -n 400000; echo bu''rst; touch mark",
    );
    leave(&directory, "a", terminal);
    wait_until("the program was held up", || mark.exists());

    let again = come_back(&directory, "a");
    let seen = text(&again.replay);
    assert!(seen.len() <= MAX_BYTES + 1024, "{}", seen.len());
    assert!(seen.contains("burst\r\n"));
    kill(&directory, "a".into()).unwrap();
}

#[test]
fn a_terminal_that_ends_with_no_tab_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let host = begin_host(&directory);
    let terminal = begin(&directory, "a", shell(dir.path()));
    let pid = terminal.attached.agent.pid;
    say(&terminal.attached, "sleep 1; exit");
    leave(&directory, "a", terminal);
    wait_until("it never ended", || terminals(&directory).is_empty());
    assert!(!is_running(pid));
    assert!(matches!(
        attach_terminal(&directory, "a".into()).unwrap(),
        FoundTerminal::Ended
    ));
    host.join().unwrap();
    assert!(matches!(
        attach_terminal(&directory, "a".into()).unwrap(),
        FoundTerminal::Ended
    ));
    assert!(terminals(&directory).is_empty());
}

#[test]
fn a_large_paste_arrives_whole() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let terminal = begin(&directory, "a", shell(dir.path()));
    say(
        &terminal.attached,
        "stty raw -echo; echo re''ady; head -c 3000000 | wc -c; stty sane; echo do''ne",
    );
    read_until(&terminal.attached, "ready");
    terminal
        .attached
        .commands
        .send_blocking(ToHost::Input(vec![b'x'; 3_000_000]))
        .unwrap();
    assert!(read_until(&terminal.attached, "done").contains("3000000"));
    kill(&directory, "a".into()).unwrap();
}

#[test]
fn a_tab_is_told_what_is_in_the_foreground() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let terminal = begin(&directory, "a", shell(dir.path()));
    // Prints nothing once it has begun.
    say(&terminal.attached, "set -m; sleep 1000");
    let shell_pid = terminal.attached.agent.pid;
    let mut foreground = None;
    wait_until("nothing was said of it", || {
        if let Ok(FromHost::Foreground(pid)) = terminal.attached.output.try_recv() {
            foreground = Some(pid);
        }
        foreground.is_some_and(|pid| pid != shell_pid)
    });
    assert_eq!(terminals(&directory)[0].foreground, foreground);
    kill(&directory, "a".into()).unwrap();
}

#[test]
fn the_users_own_shell_runs_and_ends() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let host = begin_host(&directory);
    let mut launch = shell(dir.path());
    launch.program = String::new();
    launch.args = Vec::new();
    // Its start-up files are not the user's.
    for name in ["HOME", "ZDOTDIR"] {
        launch
            .env
            .insert(name.into(), dir.path().display().to_string());
    }
    std::fs::write(dir.path().join(".zshrc"), "").unwrap();
    let terminal = begin(&directory, "a", launch);
    say(&terminal.attached, "echo shell=$$; echo re''ady");
    let pid = printed_number(&read_until(&terminal.attached, "ready"), "shell");
    kill(&directory, "a".into()).unwrap();
    wait_until("it was left running", || !is_running(pid));
    drop(terminal);
    host.join().unwrap();
}

/// A host as it was before it ran terminals: it closes on what it cannot read.
fn serve_as_an_earlier_host(listener: net::UnixListener) {
    while let Ok((mut stream, _)) = listener.accept() {
        let mut head = [0u8; 5];
        if stream.read_exact(&mut head).is_err() {
            continue;
        }
        let mut request = vec![0u8; u32::from_le_bytes(head[1..].try_into().unwrap()) as usize];
        stream.read_exact(&mut request).unwrap();
        if request == b"\"List\"" {
            let agents = br#"{"List":[{"id":"a","label":"Agent","working_directory":null,"pid":1,"attached":false,"ending":false,"note":""}]}"#;
            crate::protocol::write_frame(&mut stream, crate::protocol::Kind::Reply, agents)
                .unwrap();
        }
    }
}

#[test]
fn an_earlier_host_keeps_its_agents_and_is_given_no_terminals() {
    let dir = tempfile::tempdir().unwrap();
    let listener = net::UnixListener::bind(crate::socket_path(dir.path())).unwrap();
    std::thread::spawn(move || serve_as_an_earlier_host(listener));

    assert_eq!(list(dir.path()).unwrap()[0].id, "a", "agents are still had");
    assert!(list_terminals(dir.path()).unwrap().is_none());
    let program = Path::new(NO_PROGRAM);
    let refused = start_terminal(dir.path(), program, "t".into(), shell(dir.path()));
    let reason = refused.err().expect("it knows no terminals").to_string();
    assert!(reason.contains("an earlier Zode"), "{reason}");
    assert!(attach_terminal(dir.path(), "t".into()).is_err());
    assert!(record(dir.path(), "t".into(), b"x".to_vec()).is_err());
    assert_eq!(list(dir.path()).unwrap()[0].id, "a", "and goes on after it");
}

const HOST_VARIABLE: &str = "AGENT_HOST_TEST_DIRECTORY";

/// Not a test: what the one below runs, to have a host of its own process.
#[test]
#[ignore = "started by another test"]
fn host_process() {
    if let Some(directory) = std::env::var_os(HOST_VARIABLE) {
        serve_until_idle_for(Path::new(&directory), LIMIT).unwrap();
    }
}

#[test]
#[allow(clippy::disallowed_methods, reason = "a test may block")]
fn a_host_that_crashes_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let mut host = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "terminal_tests::host_process"])
        .env(HOST_VARIABLE, &directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the host did not start", || {
        net::UnixStream::connect(crate::socket_path(&directory)).is_ok()
    });
    let terminal = begin(&directory, "a", shell(dir.path()));
    say(&terminal.attached, "set -m; echo re''ady; sleep 1000");
    read_until(&terminal.attached, "ready");
    let shell_pid = terminal.attached.agent.pid;

    host.kill().unwrap();
    host.wait().unwrap();
    wait_until("the shell outlived its host", || !is_running(shell_pid));
    wait_until("the tab was not told", || {
        terminal.attached.output.try_recv().ok();
        terminal.attached.output.is_closed() && terminal.attached.output.is_empty()
    });
    assert!(matches!(
        attach_terminal(&directory, "a".into()).unwrap(),
        FoundTerminal::Ended
    ));

    let _next = begin_host(&directory);
    drop(begin(&directory, "b", shell(dir.path())));
    kill(&directory, "b".into()).unwrap();
}
