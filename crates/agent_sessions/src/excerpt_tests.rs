//! What each store's excerpt holds, on small stores made here.

use crate::{
    AgentKind, ClaudeProvider, CodexProvider, CopilotProvider, OpenCodeProvider, SessionProvider,
    SessionSummary, Utterance, Voice,
};
use std::{path::Path, sync::Arc, time::SystemTime};

fn session(id: &str, agent: AgentKind, log_path: Option<&Path>) -> SessionSummary {
    SessionSummary {
        id: Arc::from(id),
        agent,
        title: String::new(),
        preview: String::new(),
        preview_speaker: None,
        cwd: "/repo".into(),
        branch: None,
        model: None,
        updated_at: SystemTime::UNIX_EPOCH,
        log_path: log_path.map(Path::to_path_buf),
        log_bytes: 0,
    }
}

fn lines(utterances: &[Utterance]) -> Vec<(Voice, &str)> {
    utterances
        .iter()
        .map(|utterance| (utterance.voice, utterance.text.as_str()))
        .collect()
}

#[test]
fn claude_shows_the_conversation_and_a_subagent_what_it_did() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("one.jsonl");
    std::fs::write(
        &log,
        concat!(
            r#"{"type":"user","message":{"content":"fix the test"}}"#,
            "\n",
            r#"{"type":"user","isMeta":true,"message":{"content":"a skill body"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"a side chain"}]}}"#,
            "\nnot json\n",
        ),
    )
    .unwrap();
    let subagents = directory.path().join("one").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(
        subagents.join("agent-a.jsonl"),
        concat!(
            r#"{"type":"user","isSidechain":true,"message":{"content":"review it"}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/repo/a.rs"}},{"type":"text","text":"Fine."}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let provider = ClaudeProvider::new(directory.path().to_path_buf());
    let session = session("one", AgentKind::Claude, Some(&log));

    let recent = provider.recent(&session).unwrap();
    assert_eq!(
        lines(&recent),
        vec![(Voice::User, "fix the test"), (Voice::Agent, "Looking.")]
    );
    let subagent = provider
        .subagent_transcript(&session, "agent-a")
        .unwrap()
        .expect("Claude keeps subagent transcripts");
    assert_eq!(
        lines(&subagent),
        vec![
            (Voice::User, "review it"),
            (Voice::Tool, "Read: /repo/a.rs"),
            (Voice::Agent, "Fine."),
        ]
    );
    for bad in ["../one", "a/b", "..", ""] {
        assert!(
            provider.subagent_transcript(&session, bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn codex_shows_messages_and_a_child_thread_its_calls() {
    let directory = tempfile::tempdir().unwrap();
    let rollout = directory.path().join("child.jsonl");
    std::fs::write(
        &rollout,
        concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"count them"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"ls\",\"-a\"]}"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Three."}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let database = rusqlite::Connection::open(directory.path().join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "create table threads (id text primary key, title text, preview text,
                first_user_message text, cwd text, git_branch text, model text,
                recency_at_ms integer, updated_at_ms integer, updated_at integer,
                rollout_path text not null)",
        )
        .unwrap();
    database
        .execute(
            "insert into threads (id, title, cwd, updated_at, rollout_path)
             values ('child', 'Child', '/repo', 1, ?1)",
            [rollout.to_string_lossy().into_owned()],
        )
        .unwrap();
    let provider = CodexProvider::new(directory.path().to_path_buf());
    let parent = session("parent", AgentKind::Codex, None);

    assert!(
        provider.recent(&parent).unwrap().is_empty(),
        "no transcript"
    );
    let child = provider
        .subagent_transcript(&parent, "child")
        .unwrap()
        .expect("Codex keeps child threads");
    assert_eq!(
        lines(&child),
        vec![
            (Voice::User, "count them"),
            (Voice::Tool, "shell: ls -a"),
            (Voice::Agent, "Three."),
        ]
    );
    assert_eq!(
        provider.subagent_transcript(&parent, "nobody").unwrap(),
        Some(Vec::new())
    );
}

#[test]
fn a_codex_rollout_outside_its_store_is_not_read() {
    let directory = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let rollout = elsewhere.path().join("secret.jsonl");
    std::fs::write(
        &rollout,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"secret"}]}}"#,
    )
    .unwrap();
    let database = rusqlite::Connection::open(directory.path().join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "create table threads (id text primary key, title text, preview text,
                first_user_message text, cwd text, git_branch text, model text,
                recency_at_ms integer, updated_at_ms integer, updated_at integer,
                rollout_path text not null)",
        )
        .unwrap();
    database
        .execute(
            "insert into threads (id, title, cwd, updated_at, rollout_path)
             values ('child', 'Child', '/repo', 1, ?1)",
            [rollout.to_string_lossy().into_owned()],
        )
        .unwrap();
    let provider = CodexProvider::new(directory.path().to_path_buf());
    let parent = session("parent", AgentKind::Codex, None);
    assert_eq!(
        provider.subagent_transcript(&parent, "child").unwrap(),
        Some(Vec::new())
    );
}

#[test]
fn copilot_shows_what_was_typed_and_answered() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("events.jsonl");
    std::fs::write(
        &log,
        concat!(
            r#"{"type":"user.message","data":{"content":"hello","transformedContent":"<x>hello"}}"#,
            "\n",
            r#"{"type":"assistant.message","data":{"content":"hi"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let provider = CopilotProvider::new(directory.path().to_path_buf());
    let session = session("one", AgentKind::Copilot, Some(&log));
    assert_eq!(
        lines(&provider.recent(&session).unwrap()),
        vec![(Voice::User, "hello"), (Voice::Agent, "hi")]
    );
    assert_eq!(provider.subagent_transcript(&session, "x").unwrap(), None);
}

#[test]
fn opencode_shows_both_store_shapes() {
    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("opencode.db")).unwrap();
    database
        .execute_batch(
            r#"create table message (id text primary key, session_id text,
                   time_created integer, data text);
               create table part (id text primary key, message_id text, session_id text,
                   data text);
               insert into message values
                   ('m1', 'ses_1', 1, '{"role":"user"}'),
                   ('m2', 'ses_1', 2, '{"role":"assistant"}');
               insert into part values
                   ('p1', 'm1', 'ses_1', '{"type":"text","text":"Question"}'),
                   ('p2', 'm2', 'ses_1', '{"type":"tool","tool":"bash","state":{"input":{"command":"ls"}}}'),
                   ('p3', 'm2', 'ses_1', '{"type":"text","text":"Answer"}'),
                   ('p4', 'm2', 'ses_1', 'not json');"#,
        )
        .unwrap();
    let provider = OpenCodeProvider::new(directory.path().to_path_buf());
    let session = session("ses_1", AgentKind::OpenCode, None);
    assert_eq!(
        lines(&provider.recent(&session).unwrap()),
        vec![(Voice::User, "Question"), (Voice::Agent, "Answer")]
    );

    database
        .execute_batch(
            r#"create table session_v2 (id text primary key);
               create table session_message (id text primary key, session_id text,
                   type text, seq integer, data text);
               create table session_part (message_id text, ordinal integer, type text,
                   data text);
               create table kv (key text primary key, value text);
               insert into kv values ('migration.v1-v2', '{"phase":"completed"}');
               insert into session_v2 values ('ses_child');
               insert into session_message values
                   ('a', 'ses_child', 'user', 1, '{"text":"Look"}'),
                   ('b', 'ses_child', 'assistant', 2,
                    '{"content":[{"type":"text","text":"Inline"}]}'),
                   ('c', 'ses_child', 'assistant', 3, '{}');
               insert into session_part values
                   ('c', 0, 'tool', '{"type":"tool","name":"read","state":{"input":{"path":"a"}}}'),
                   ('c', 1, 'text', '{"type":"text","text":"Done"}');"#,
        )
        .unwrap();
    let provider = OpenCodeProvider::new(directory.path().to_path_buf());
    let child = provider
        .subagent_transcript(&session, "ses_child")
        .unwrap()
        .expect("opencode keeps child sessions");
    assert_eq!(
        lines(&child),
        vec![
            (Voice::User, "Look"),
            (Voice::Agent, "Inline"),
            (Voice::Tool, "read: a"),
            (Voice::Agent, "Done"),
        ]
    );
}

#[test]
fn a_finished_subagent_is_still_there_to_be_read() {
    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "create table threads (id text primary key, title text, preview text,
                first_user_message text, cwd text, git_branch text, model text,
                recency_at_ms integer, updated_at_ms integer, updated_at integer,
                created_at_ms integer, created_at integer, agent_nickname text,
                agent_role text, rollout_path text);
             create table thread_spawn_edges (parent_thread_id text,
                child_thread_id text, status text);
             insert into threads (id, title, updated_at_ms, agent_role)
                values ('done', 'Count', 1, 'explorer');
             insert into thread_spawn_edges values ('parent', 'done', 'closed');",
        )
        .unwrap();
    let provider = CodexProvider::new(directory.path().to_path_buf());
    let parent = session("parent", AgentKind::Codex, None);
    assert!(provider.subagents(&parent).unwrap().is_empty());
    let all = provider.all_subagents(&parent).unwrap();
    assert_eq!(
        all.iter()
            .map(|subagent| (&*subagent.id, &*subagent.kind, &*subagent.description))
            .collect::<Vec<_>>(),
        vec![("done", "explorer", "Count")]
    );

    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("opencode.db")).unwrap();
    database
        .execute_batch(
            r#"create table session (id text primary key, parent_id text, title text);
               insert into session values ('ses_done', 'ses_1', 'Look around');"#,
        )
        .unwrap();
    let provider = OpenCodeProvider::new(directory.path().to_path_buf());
    let parent = session("ses_1", AgentKind::OpenCode, None);
    assert!(provider.subagents(&parent).unwrap().is_empty());
    let all = provider.all_subagents(&parent).unwrap();
    assert_eq!(
        all.iter()
            .map(|subagent| (&*subagent.id, &*subagent.description))
            .collect::<Vec<_>>(),
        vec![("ses_done", "Look around")]
    );
}
