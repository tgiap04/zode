//! The host and its client over a real socket, with real ptys.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    client::{Attached, FromHost, ToHost, attach, kill, list, set_note, start},
    host::serve_until_idle_for,
    protocol::{Launch, Size},
};

pub(crate) const SIZE: Size = Size {
    columns: 80,
    rows: 24,
};
pub(crate) const LIMIT: Duration = Duration::from_secs(20);

/// A shell that stays until told to leave, which is what an agent looks like.
pub(crate) fn shell(directory: &Path) -> Launch {
    let (program, args) = if cfg!(windows) {
        ("cmd.exe", vec!["/Q".to_string(), "/K".to_string()])
    } else {
        ("/bin/sh", vec!["-i".to_string()])
    };
    Launch {
        program: program.to_string(),
        args,
        env: [("HOSTED_WORD".to_string(), "marmalade".to_string())].into(),
        working_directory: Some(directory.to_path_buf()),
        size: SIZE,
        escape_args: true,
        label: "Shell".to_string(),
        note: "a note".to_string(),
    }
}

pub(crate) fn begin_host(directory: &Path) -> std::thread::JoinHandle<()> {
    let host = std::thread::spawn({
        let directory = directory.to_path_buf();
        move || serve_until_idle_for(&directory, Duration::from_secs(2)).unwrap()
    });
    let started = Instant::now();
    while net::UnixStream::connect(crate::socket_path(directory)).is_err() {
        assert!(started.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    host
}

/// Reads until `wanted` has been printed; gives all that was.
pub(crate) fn read_until(attached: &Attached, wanted: &str) -> String {
    let mut seen = String::new();
    let started = Instant::now();
    while !seen.contains(wanted) {
        assert!(
            started.elapsed() < LIMIT,
            "never saw {wanted:?} in {seen:?}"
        );
        match attached.output.try_recv() {
            Ok(FromHost::Replay(bytes) | FromHost::Output(bytes)) => {
                seen.push_str(&String::from_utf8_lossy(&bytes));
            }
            Ok(FromHost::Exited(code)) => panic!("ended with {code:?} after {seen:?}"),
            Ok(FromHost::Foreground(_)) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    seen
}

pub(crate) fn read_exit(attached: &Attached) -> Option<i32> {
    let started = Instant::now();
    loop {
        assert!(started.elapsed() < LIMIT, "it never ended");
        match attached.output.try_recv() {
            Ok(FromHost::Exited(code)) => return code,
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

pub(crate) fn say(attached: &Attached, line: &str) {
    attached
        .commands
        .send_blocking(ToHost::Input(format!("{line}\r").into_bytes()))
        .unwrap();
}

pub(crate) fn echo_word() -> &'static str {
    if cfg!(windows) {
        "echo [%HOSTED_WORD%]"
    } else {
        "echo \"[$HOSTED_WORD]\""
    }
}

#[test]
fn an_agent_outlives_its_tab_and_is_found_as_it_was_left() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let host = begin_host(&directory);
    let no_program = Path::new("not-needed");

    let first = start(&directory, no_program, "a".into(), shell(dir.path())).unwrap();
    assert!(first.agent.pid > 0);
    assert_eq!(list(&directory).unwrap()[0].note, "a note");
    set_note(&directory, "a".into(), "another".into()).unwrap();
    assert_eq!(list(&directory).unwrap()[0].note, "another");
    say(&first, echo_word());
    read_until(&first, "[marmalade]");
    let pid = first.agent.pid;
    drop(first);

    let started = Instant::now();
    while list(&directory).unwrap()[0].attached {
        assert!(started.elapsed() < LIMIT, "the tab was never let go of");
        std::thread::sleep(Duration::from_millis(10));
    }
    let again = attach(&directory, "a".into(), SIZE).unwrap().unwrap();
    assert_eq!(again.agent.pid, pid, "the same process");
    let Ok(FromHost::Replay(replay)) = again.output.recv_blocking() else {
        panic!("what was missed comes first");
    };
    assert!(String::from_utf8_lossy(&replay).contains("[marmalade]"));

    say(&again, "exit 7");
    assert_eq!(read_exit(&again), Some(7));
    drop(again);
    assert!(attach(&directory, "a".into(), SIZE).unwrap().is_none());
    host.join().unwrap();
    assert!(attach(&directory, "a".into(), SIZE).unwrap().is_none());
    assert!(list(&directory).unwrap().is_empty());
    assert!(
        !crate::socket_path(&directory).exists(),
        "a host with nothing to do goes"
    );
}

#[test]
fn an_agent_is_ended_on_request_shown_or_not() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let no_program = Path::new("not-needed");

    let shown = start(&directory, no_program, "shown".into(), shell(dir.path())).unwrap();
    assert!(
        start(&directory, no_program, "shown".into(), shell(dir.path())).is_err(),
        "one id, one agent"
    );
    drop(start(&directory, no_program, "hidden".into(), shell(dir.path())).unwrap());
    assert_eq!(list(&directory).unwrap().len(), 2);

    shown.commands.send_blocking(ToHost::Kill).unwrap();
    read_exit(&shown);
    kill(&directory, "hidden".into()).unwrap();
    assert!(
        attach(&directory, "hidden".into(), SIZE).unwrap().is_none(),
        "one on its way out is waited for, not shown"
    );
    kill(&directory, "never was".into()).unwrap();
    let started = Instant::now();
    while !list(&directory).unwrap().is_empty() {
        assert!(started.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_second_tab_takes_the_agent_over() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);

    let first = start(&directory, Path::new("x"), "a".into(), shell(dir.path())).unwrap();
    let second = attach(&directory, "a".into(), SIZE).unwrap().unwrap();
    let started = Instant::now();
    while !first.output.is_closed() || !first.output.is_empty() {
        first.output.try_recv().ok();
        assert!(started.elapsed() < LIMIT, "the first is told");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The first letting go afterwards must not take the second's place away.
    drop(first);
    say(&second, echo_word());
    read_until(&second, "[marmalade]");
    second.commands.send_blocking(ToHost::Kill).unwrap();
    read_exit(&second);
}

/// A tab that stopped reading, as one of a Zode that hangs has.
#[test]
fn a_tab_that_reads_nothing_holds_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let endless = if cfg!(windows) {
        "for /L %i in (0,0,1) do @echo a line that nobody is going to read at all"
    } else {
        "while :; do echo a line that nobody is going to read at all; done"
    };

    let stuck = start(&directory, Path::new("x"), "a".into(), shell(dir.path())).unwrap();
    say(&stuck, endless);
    std::thread::sleep(Duration::from_secs(2));

    let started = Instant::now();
    let taken = attach(&directory, "a".into(), SIZE).unwrap().unwrap();
    assert!(started.elapsed() < LIMIT);
    read_until(&taken, "nobody");
    // The second one stops reading as well, and it can still be ended.
    std::thread::sleep(Duration::from_secs(2));
    kill(&directory, "a".into()).unwrap();
    while !list(&directory).unwrap().is_empty() {
        assert!(started.elapsed() < LIMIT * 2, "it was not ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_start_that_comes_after_its_end_does_not_go_through() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    kill(&directory, "a".into()).unwrap();
    let late = start(
        &directory,
        Path::new("not-needed"),
        "a".into(),
        shell(dir.path()),
    );
    assert!(late.is_err());
    assert!(list(&directory).unwrap().is_empty());
}

#[test]
fn a_program_that_cannot_start_is_an_error_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let launch = Launch {
        program: "no-such-program-anywhere".into(),
        ..shell(dir.path())
    };
    if let Ok(attached) = start(&directory, Path::new("x"), "a".into(), launch) {
        // Unix finds out after the fork.
        read_exit(&attached);
    }
    assert!(list(&directory).unwrap().is_empty());
}

#[test]
fn without_a_host_there_is_nothing_to_find() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list(dir.path()).unwrap().is_empty());
    assert!(attach(dir.path(), "a".into(), SIZE).unwrap().is_none());
    kill(dir.path(), "a".into()).unwrap();
}

#[test]
fn a_second_host_leaves_the_first_alone() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("host");
    let _host = begin_host(&directory);
    let started = Instant::now();
    serve_until_idle_for(&directory, LIMIT).unwrap();
    assert!(started.elapsed() < LIMIT / 2, "it returns at once");
    assert!(
        list(&directory).unwrap().is_empty(),
        "the first still answers"
    );
}
