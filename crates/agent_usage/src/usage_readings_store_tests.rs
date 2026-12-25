use std::time::Duration;

use chrono::Utc;
use gpui::{AppContext as _, Entity, TestAppContext};

use super::*;

const PERSON: &str = "alexandra";

struct Fixture {
    _directory: tempfile::TempDir,
    file: ReadingsFile,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().expect("a temp dir");
    let file = ReadingsFile::beside(&directory.path().join("state").join("agent_usage.json"));
    Fixture {
        _directory: directory,
        file,
    }
}

impl Fixture {
    fn log(&self, cx: &mut TestAppContext) -> Entity<ReadingLog> {
        let file = self.file.clone();
        cx.new(|cx| ReadingLog::new(file, cx))
    }

    fn contents(&self) -> String {
        std::fs::read_to_string(&self.file.file).unwrap_or_default()
    }

    fn kept(&self) -> BTreeMap<String, Series> {
        self.file.read(&Unwritten::default(), now())
    }
}

fn now() -> i64 {
    Utc::now().timestamp()
}

fn place(account: &str, window: &str) -> Place {
    Place {
        connection: None,
        agent: "claude-acp".into(),
        account: account.into(),
        window: window.into(),
    }
}

fn add(log: &Entity<ReadingLog>, account: &str, at: i64, used: u8, cx: &mut TestAppContext) {
    log.update(cx, |log, cx| {
        let point = ReadingPoint(at, used, None);
        log.add(place(account, "session"), "5h", None, point, cx)
    });
    cx.run_until_parked();
}

fn pass(seconds: u64, cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

fn percents(series: &BTreeMap<String, Series>, key: &str) -> Vec<u8> {
    series
        .get(key)
        .map(|series| series.points.iter().map(|point| point.1).collect())
        .unwrap_or_default()
}

#[gpui::test]
fn readings_inside_five_minutes_are_written_once_at_its_end(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    let start = now() - 3600;
    add(&log, "a", start, 10, cx);
    pass(60, cx);
    add(&log, "a", start + 60, 20, cx);
    pass(239, cx);
    assert_eq!(fixture.contents(), "", "written before five minutes");
    pass(1, cx);
    assert_eq!(
        percents(&fixture.kept(), "local|claude-acp|a|session"),
        [10, 20]
    );
    assert_eq!(log.read_with(cx, |log, _| log.writes()), 1);
    // Nothing has moved, so there is nothing to write.
    add(&log, "a", start + 400, 20, cx);
    pass(600, cx);
    assert_eq!(log.read_with(cx, |log, _| log.writes()), 1);
}

#[gpui::test]
fn quitting_writes_what_is_waiting(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    add(&log, "a", now(), 10, cx);
    assert_eq!(fixture.contents(), "");
    cx.quit();
    assert_eq!(
        percents(&fixture.kept(), "local|claude-acp|a|session"),
        [10]
    );
}

#[gpui::test]
fn what_is_waiting_is_in_the_snapshot(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    add(&log, "a", now(), 10, cx);
    let snapshot = log.read_with(cx, |log, cx| log.snapshot(cx));
    let series = cx.foreground_executor().block_test(snapshot);
    assert_eq!(percents(&series, "local|claude-acp|a|session"), [10]);
}

#[gpui::test]
fn removing_an_account_takes_its_series_at_once_and_for_good(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    add(&log, "gone", now() - 100, 10, cx);
    add(&log, "stays", now() - 100, 10, cx);
    pass(300, cx);
    add(&log, "gone", now() - 50, 20, cx);
    log.update(cx, |log, cx| log.remove_account("gone".into(), cx));
    cx.run_until_parked();
    assert_eq!(
        fixture.kept().keys().collect::<Vec<_>>(),
        ["local|claude-acp|stays|session"]
    );
    // A read that was out when the account went.
    add(&log, "gone", now(), 30, cx);
    pass(300, cx);
    assert!(
        !fixture.contents().contains("gone"),
        "{}",
        fixture.contents()
    );
}

#[test]
fn a_write_keeps_what_another_process_wrote() {
    let fixture = fixture();
    for account in ["first", "second"] {
        let mut unwritten = Unwritten::default();
        unwritten.add(
            place(account, "session"),
            "5h",
            None,
            ReadingPoint(now(), 1, None),
        );
        fixture.file.write(&unwritten).expect("written");
    }
    assert_eq!(fixture.kept().len(), 2);
}

#[test]
fn a_file_over_two_mebibytes_is_ignored_and_replaced() {
    let fixture = fixture();
    let valid = format!(
        r#"{{"version":1,"series":{{"local|claude-acp|old|session":{{"tag":"5h","points":[[{},1,null]]}}}}}}"#,
        now()
    );
    let directory = fixture.file.file.parent().expect("a directory");
    std::fs::create_dir_all(directory).expect("made");
    let padded = |length: usize| format!("{valid}{}", " ".repeat(length - valid.len()));
    std::fs::write(&fixture.file.file, padded(2 * 1024 * 1024)).expect("written");
    assert_eq!(fixture.kept().len(), 1, "two mebibytes are still read");
    std::fs::write(&fixture.file.file, padded(2 * 1024 * 1024 + 1)).expect("written");
    assert_eq!(fixture.kept().len(), 0);

    let mut unwritten = Unwritten::default();
    unwritten.add(
        place("new", "session"),
        "5h",
        None,
        ReadingPoint(now(), 2, None),
    );
    assert!(fixture.file.write(&unwritten).expect("written"));
    assert_eq!(
        fixture.kept().keys().collect::<Vec<_>>(),
        ["local|claude-acp|new|session"]
    );
    assert!(fixture.contents().len() < 1000);
}

#[test]
fn the_most_that_is_kept_stays_under_the_size_that_is_read() {
    let fixture = fixture();
    let mut unwritten = Unwritten::default();
    let start = now() - 100_000;
    for series in 0..128 {
        let account = format!("{series:064x}");
        for index in 0..400 {
            unwritten.add(
                place(&account, "named-premium/a model with a long name"),
                "wk a model with a long name",
                None,
                ReadingPoint(
                    start + index,
                    99 + (index % 2) as u8,
                    Some(start + 1_000_000),
                ),
            );
        }
    }
    fixture.file.write(&unwritten).expect("written");
    assert!(
        fixture.contents().len() as u64 <= MAX_FILE_BYTES,
        "{} bytes",
        fixture.contents().len()
    );
    let kept = fixture.kept();
    assert_eq!(kept.len(), 128);
    assert!(kept.values().all(|series| series.points.len() == 400));
}

#[test]
fn a_remote_host_is_told_apart_without_its_user_being_written() {
    let fixture = fixture();
    let mut unwritten = Unwritten::default();
    for port in [22, 23] {
        let mut remote = place("default", "session");
        remote.connection = Some(format!(r#"["ssh","box","{PERSON}",{port}]"#));
        unwritten.add(remote, "5h", Some("box"), ReadingPoint(now(), 1, None));
    }
    fixture.file.write(&unwritten).expect("written");
    let kept = fixture.kept();
    assert_eq!(kept.len(), 2);
    assert!(
        kept.iter().all(
            |(key, series)| !key.starts_with("local|") && series.host.as_deref() == Some("box")
        )
    );
    assert!(
        !fixture.contents().contains(PERSON),
        "{}",
        fixture.contents()
    );
}

#[test]
fn a_file_that_cannot_be_read_is_not_written_over() {
    let fixture = fixture();
    // A directory where the file would be.
    std::fs::create_dir_all(&fixture.file.file).expect("made");
    let mut unwritten = Unwritten::default();
    unwritten.add(
        place("a", "session"),
        "5h",
        None,
        ReadingPoint(now(), 1, None),
    );
    assert!(fixture.file.write(&unwritten).is_err());
}

fn write_at(fixture: &Fixture, now: i64, used: u8) {
    let mut unwritten = Unwritten::default();
    unwritten.add(
        place("a", "session"),
        "5h",
        None,
        ReadingPoint(now, used, None),
    );
    fixture.file.write(&unwritten).expect("written");
}

#[test]
fn a_clock_that_was_wrong_for_a_while_deletes_nothing() {
    const YEAR: i64 = 365 * 24 * 60 * 60;
    for jump in [YEAR, -YEAR, 15 * 24 * 60 * 60, -15 * 24 * 60 * 60] {
        let fixture = fixture();
        write_at(&fixture, now() - 7200, 10);
        write_at(&fixture, now() - 3600, 20);
        write_at(&fixture, now() + jump, 30);
        write_at(&fixture, now() + jump + 600, 31);
        // Right again.
        write_at(&fixture, now(), 40);
        assert_eq!(
            percents(&fixture.kept(), "local|claude-acp|a|session"),
            [10, 20, 40],
            "{jump}"
        );
    }
}

/// The files beside the history whose name says that they were it.
fn set_aside(fixture: &Fixture) -> Vec<String> {
    let directory = fixture.file.file.parent().expect("a directory");
    std::fs::read_dir(directory)
        .expect("the directory")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| {
            *path != fixture.file.file
                && path.extension().is_some_and(|kind| kind == "json")
                && path.to_string_lossy().contains("agent_usage_readings")
        })
        .map(|path| std::fs::read_to_string(path).expect("a file"))
        .collect()
}

#[test]
fn a_history_that_is_not_understood_is_set_aside_once() {
    for unknown in [
        r#"{"version":2,"series":{},"more":1}"#,
        r#"{"version":1,"series":{"local|cla"#,
    ] {
        let fixture = fixture();
        let directory = fixture.file.file.parent().expect("a directory");
        std::fs::create_dir_all(directory).expect("made");
        std::fs::write(&fixture.file.file, unknown).expect("written");
        assert!(fixture.kept().is_empty());
        assert_eq!(fixture.contents(), unknown, "looking moves nothing");

        write_at(&fixture, now() - 60, 10);
        write_at(&fixture, now(), 20);

        assert_eq!(set_aside(&fixture), [unknown]);
        assert_eq!(
            percents(&fixture.kept(), "local|claude-acp|a|session"),
            [10, 20]
        );
    }
}

#[gpui::test]
fn a_write_that_failed_is_tried_again_by_itself(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    // A directory where the file would be.
    std::fs::create_dir_all(&fixture.file.file).expect("made");
    add(&log, "a", now(), 10, cx);
    pass(300, cx);
    std::fs::remove_dir(&fixture.file.file).expect("removed");
    pass(300, cx);
    assert_eq!(
        percents(&fixture.kept(), "local|claude-acp|a|session"),
        [10]
    );
}

/// Another process that has the file for good must not keep this one open.
#[gpui::test]
fn quitting_does_not_wait_for_the_file(cx: &mut TestAppContext) {
    let fixture = fixture();
    let log = fixture.log(cx);
    add(&log, "a", now(), 10, cx);
    let held = store::lock(&fixture.file.file.with_extension("lock")).expect("locked");
    let (quit, has_quit) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let waited_for = has_quit.recv_timeout(Duration::from_secs(5)).is_err();
        drop(held);
        waited_for
    });
    cx.quit();
    quit.send(()).ok();
    assert!(!holder.join().expect("the thread ends"), "it waited");
}
