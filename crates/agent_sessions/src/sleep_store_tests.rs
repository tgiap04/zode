//! What each store says before a CLI is ended for having nothing left to do.

use crate::{CodexProvider, OpenCodeProvider, SessionProvider};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn at(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

const FIRST: u64 = 10_000;
const LATEST: u64 = 20_000;

/// A Codex store with one thread, last written at `written`, and one child of
/// it last written at `child_written` under an edge in `child_status`.
fn codex(written: u64, child: Option<(&str, u64)>) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "create table threads (id text primary key, title text, preview text,
                first_user_message text, cwd text, git_branch text, model text,
                recency_at_ms integer, updated_at_ms integer, updated_at integer,
                rollout_path text);
             create table thread_spawn_edges (parent_thread_id text,
                child_thread_id text, status text);",
        )
        .unwrap();
    database
        .execute(
            "insert into threads (id, updated_at_ms) values ('one', ?1)",
            [written as i64],
        )
        .unwrap();
    if let Some((status, child_written)) = child {
        database
            .execute(
                "insert into threads (id, updated_at_ms) values ('child', ?1)",
                [child_written as i64],
            )
            .unwrap();
        database
            .execute(
                "insert into thread_spawn_edges values ('one', 'child', ?1)",
                [status],
            )
            .unwrap();
    }
    directory
}

fn settled(provider: &dyn SessionProvider, id: &str) -> bool {
    provider.work_is_settled(id, at(FIRST), at(LATEST)).unwrap()
}

#[test]
fn codex_is_settled_only_with_the_turn_written_and_no_child_at_work() {
    let answer = |written, child| {
        let store = codex(written, child);
        settled(&CodexProvider::new(store.path().to_path_buf()), "one")
    };
    assert!(answer(LATEST + 1, None));
    assert!(answer(LATEST + 1, Some(("closed", LATEST))));
    assert!(
        answer(LATEST + 1, Some(("open", FIRST - 1))),
        "a child of an earlier run"
    );
    assert!(
        !answer(LATEST - 1, None),
        "the turn was not written to this thread"
    );
    assert!(
        !answer(LATEST + 1, Some(("open", FIRST + 1))),
        "a child at work"
    );

    let store = codex(LATEST + 1, None);
    assert!(!settled(
        &CodexProvider::new(store.path().to_path_buf()),
        "other"
    ));
    let empty = tempfile::tempdir().unwrap();
    assert!(!settled(
        &CodexProvider::new(empty.path().to_path_buf()),
        "one"
    ));
    std::fs::write(empty.path().join("state_5.sqlite"), "not a database").unwrap();
    assert!(
        CodexProvider::new(empty.path().to_path_buf())
            .work_is_settled("one", at(FIRST), at(LATEST))
            .map_or(true, |settled| !settled)
    );
}

fn opencode(rows: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("opencode.db")).unwrap();
    database
        .execute_batch(
            r#"create table session (id text primary key, parent_id text);
               create table session_v2 (id text primary key, parent_id text,
                   time_updated integer, time_busy integer, time_idle integer);
               create table kv (key text primary key, value text);
               insert into kv values ('migration.v1-v2', '{"phase":"completed"}');"#,
        )
        .unwrap();
    database.execute_batch(rows).unwrap();
    directory
}

#[test]
fn opencode_is_settled_only_when_it_and_its_children_are_idle() {
    let answer = |rows: &str| {
        let store = opencode(rows);
        settled(&OpenCodeProvider::new(store.path().to_path_buf()), "one")
    };
    let idle = "insert into session_v2 values ('one', null, 20001, 20000, 20001);";
    assert!(answer(idle));
    assert!(answer(&format!(
        "{idle} insert into session_v2 values ('child', 'one', 15000, 12000, 15000);"
    )));
    assert!(!answer(&format!(
        "{idle} insert into session_v2 values ('child', 'one', 15000, 12000, null);"
    )));
    assert!(
        !answer("insert into session_v2 values ('one', null, 20001, 20000, 19000);"),
        "still busy"
    );
    assert!(
        !answer("insert into session_v2 values ('one', null, 19999, 1000, 19999);"),
        "the turn was not written to this session"
    );
    assert!(
        !answer("insert into session_v2 values ('one', null, 20001, null, null);"),
        "never stamped"
    );
    assert!(!answer(""), "no such session");

    // A store from before busy stamps cannot say.
    let old = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(old.path().join("opencode.db")).unwrap();
    database
        .execute_batch(
            "create table session (id text primary key, parent_id text, time_updated integer);
             insert into session values ('one', null, 20001);",
        )
        .unwrap();
    assert!(!settled(
        &OpenCodeProvider::new(old.path().to_path_buf()),
        "one"
    ));
}
