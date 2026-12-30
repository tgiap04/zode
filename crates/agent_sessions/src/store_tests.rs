//! The stores that keep one transcript a session, on sample stores made here:
//! what is listed, what is left out, and what a damaged or newer one does.

use crate::{
    AgentKind, CursorProvider, DroidProvider, Fork, GeminiProvider, KimiProvider, Limits,
    SessionProvider, SessionSummary, TranscriptSearch, Voice,
};
use std::path::Path;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a file in a folder")).unwrap();
    std::fs::write(path, text).unwrap();
}

fn lines(values: &[serde_json::Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

fn only(provider: &dyn SessionProvider) -> SessionSummary {
    let mut listed = provider.list().unwrap();
    assert_eq!(listed.len(), 1, "{listed:#?}");
    listed.remove(0)
}

fn said(provider: &dyn SessionProvider, session: &SessionSummary) -> Vec<(Voice, String)> {
    provider
        .recent(session)
        .unwrap()
        .into_iter()
        .map(|utterance| (utterance.voice, utterance.text))
        .collect()
}

fn found(provider: &dyn SessionProvider, session: &SessionSummary, query: &str) -> bool {
    let search = TranscriptSearch::new(query).expect("a query");
    provider
        .search_transcript(session, &search)
        .unwrap()
        .is_some()
}

fn resume(provider: &dyn SessionProvider, session: &SessionSummary) -> Vec<String> {
    let command = provider
        .resume_command(session, Fork::Continue)
        .expect("a documented resume flag");
    assert_eq!(command.cwd, session.cwd);
    assert_eq!(provider.resume_command(session, Fork::New), None);
    let mut line = vec![command.program];
    line.extend(command.args);
    line
}

fn words(expected: &[(Voice, &str)]) -> Vec<(Voice, String)> {
    expected
        .iter()
        .map(|(voice, text)| (*voice, text.to_string()))
        .collect()
}

fn gemini_context() -> serde_json::Value {
    serde_json::json!({
        "id": "m0", "type": "user",
        "content": [{ "text": "<session_context>\n**Workspace Directories:**\n  - /repo/web\n" }]
    })
}

#[test]
fn gemini_reads_a_line_transcript_and_counts_a_rewritten_message_once() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("web/chats/session-1.jsonl"),
        &lines(&[
            serde_json::json!({ "sessionId": "g-1", "startTime": "2026-12-01T10:00:00Z" }),
            gemini_context(),
            serde_json::json!({ "id": "m1", "type": "user", "content": "add a footer" }),
            serde_json::json!({ "id": "m2", "type": "gemini", "content": "Adding", "model": "gemini-3" }),
            serde_json::json!({ "id": "m2", "type": "gemini", "content": "Added the footer" }),
            serde_json::json!({ "$set": { "lastUpdated": "2026-12-01T10:05:00Z" } }),
        ]),
    );
    let provider = GeminiProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(session.agent, AgentKind::Gemini);
    assert_eq!(&*session.id, "g-1");
    assert_eq!(session.cwd, Path::new("/repo/web"));
    assert_eq!(session.title, "add a footer");
    assert_eq!(session.preview, "Added the footer");
    assert_eq!(session.model.as_deref(), Some("gemini-3"));
    assert_eq!(
        said(&provider, &session),
        words(&[
            (Voice::User, "add a footer"),
            (Voice::Agent, "Added the footer")
        ])
    );
    assert!(found(&provider, &session, "footer"));
    assert!(!found(&provider, &session, "session_context"));
    assert_eq!(resume(&provider, &session), ["gemini", "--resume", "g-1"]);
    assert!(!provider.offers_delete());
    assert_eq!(provider.find("g-1").unwrap(), Some(session));
    assert_eq!(provider.find("nobody").unwrap(), None);
}

#[test]
fn gemini_reads_the_older_whole_document() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("web/chats/session-2.json"),
        &serde_json::json!({
            "sessionId": "g-2",
            "messages": [
                gemini_context(),
                { "type": "user", "content": "rename it" },
                { "type": "gemini", "content": "Renamed" },
            ]
        })
        .to_string(),
    );
    // Beside the chats, and not a chat.
    write(&root.path().join("web/logs.json"), "[]");
    let provider = GeminiProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(&*session.id, "g-2");
    assert_eq!(session.title, "rename it");
    assert_eq!(session.preview, "Renamed");
    assert_eq!(said(&provider, &session).len(), 2);
    assert!(found(&provider, &session, "renamed"));
}

#[test]
fn cursor_takes_the_folder_and_title_from_the_chat_beside_the_transcript() {
    let root = tempfile::tempdir().unwrap();
    let transcript = |chat: &str| {
        root.path()
            .join("projects/repo/agent-transcripts")
            .join(chat)
            .join(format!("{chat}.jsonl"))
    };
    let body = lines(&[
        serde_json::json!({ "role": "user", "message": { "content": [{ "type": "text",
            "text": "<timestamp>now</timestamp>\n<user_query>\nsort the list\n</user_query>" }] } }),
        serde_json::json!({ "role": "assistant", "message": { "content": "Sorted." } }),
    ]);
    write(&transcript("c-1"), &body);
    write(
        &root.path().join("chats/hash/c-1/meta.json"),
        r#"{"title":"Sorting","cwd":"/repo"}"#,
    );
    // No folder is known for this one, so it cannot be placed.
    write(&transcript("c-2"), &body);
    let provider = CursorProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(&*session.id, "c-1");
    assert_eq!(session.title, "Sorting");
    assert_eq!(session.cwd, Path::new("/repo"));
    assert_eq!(
        said(&provider, &session),
        words(&[(Voice::User, "sort the list"), (Voice::Agent, "Sorted.")])
    );
    assert_eq!(
        resume(&provider, &session),
        ["cursor-agent", "--resume", "c-1"]
    );
}

#[test]
fn droid_leaves_out_what_neither_side_said() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("sessions/-repo/d-1.jsonl"),
        &lines(&[
            serde_json::json!({ "type": "session_start", "id": "d-1", "title": "Ports", "cwd": "/repo" }),
            serde_json::json!({ "type": "message", "message": { "role": "user",
                "visibility": "llm_only", "content": "injected context" } }),
            serde_json::json!({ "type": "message", "message": { "role": "user",
                "content": [{ "type": "text", "text": "which port" }] } }),
            serde_json::json!({ "type": "message", "message": { "role": "assistant",
                "content": [{ "type": "text", "text": "8080" }] } }),
        ]),
    );
    write(
        &root.path().join("sessions/-repo/d-1.settings.json"),
        r#"{"model":"opus"}"#,
    );
    let provider = DroidProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(session.title, "Ports");
    assert_eq!(session.preview, "8080");
    assert_eq!(session.model.as_deref(), Some("opus"));
    assert_eq!(
        said(&provider, &session),
        words(&[(Voice::User, "which port"), (Voice::Agent, "8080")])
    );
    assert!(!found(&provider, &session, "injected"));
    assert_eq!(resume(&provider, &session), ["droid", "--resume", "d-1"]);
}

#[test]
fn kimi_joins_the_parts_of_one_answer() {
    let root = tempfile::tempdir().unwrap();
    let session_dir = root.path().join("sessions/ws/session_k1");
    write(
        &session_dir.join("state.json"),
        r#"{"title":"Caching","updatedAt":1796000000000,
            "agents":{"a0":{"type":"main"},"a1":{"type":"sub","parentAgentId":"a0"}}}"#,
    );
    write(
        &root.path().join("session_index.jsonl"),
        &lines(&[
            serde_json::json!({ "sessionId": "session_k1", "workDir": "/old" }),
            serde_json::json!({ "sessionId": "session_k1", "workDir": "/repo" }),
        ]),
    );
    let part = |text: &str| {
        serde_json::json!({ "type": "context.append_loop_event",
            "event": { "type": "content.part", "part": { "type": "text", "text": text } } })
    };
    write(
        &session_dir.join("agents/a0/wire.jsonl"),
        &lines(&[
            serde_json::json!({ "type": "context.append_message", "message": {
                "role": "user", "origin": { "kind": "system" }, "content": "a reminder" } }),
            serde_json::json!({ "type": "context.append_message", "message": {
                "role": "user", "origin": { "kind": "user" },
                "content": [{ "type": "text", "text": "cache it" }] } }),
            part("Cached for "),
            part("an hour."),
            serde_json::json!({ "type": "context.append_loop_event", "event": { "type": "step.end" } }),
        ]),
    );
    let provider = KimiProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(&*session.id, "session_k1");
    assert_eq!(session.cwd, Path::new("/repo"));
    assert_eq!(session.title, "Caching");
    assert_eq!(session.preview, "Cached for an hour.");
    assert_eq!(
        said(&provider, &session),
        words(&[
            (Voice::User, "cache it"),
            (Voice::Agent, "Cached for an hour.")
        ])
    );
    assert!(
        found(&provider, &session, "for an hour"),
        "a phrase split across parts is one sentence"
    );
    assert_eq!(
        resume(&provider, &session),
        ["kimi", "--session", "session_k1"]
    );
}

fn providers(root: &Path) -> Vec<Box<dyn SessionProvider>> {
    vec![
        Box::new(GeminiProvider::new(root.to_path_buf())),
        Box::new(CursorProvider::new(root.to_path_buf())),
        Box::new(DroidProvider::new(root.to_path_buf())),
        Box::new(KimiProvider::new(root.to_path_buf())),
    ]
}

#[test]
fn a_store_that_is_not_there_is_empty_and_nothing_to_warn_about() {
    let root = tempfile::tempdir().unwrap();
    for provider in providers(&root.path().join("never-run")) {
        assert!(provider.availability().is_ready(), "{:?}", provider.agent());
        assert!(provider.list().unwrap().is_empty());
        assert_eq!(provider.find("x").unwrap(), None);
    }
}

#[test]
fn damaged_and_newer_stores_list_nothing_and_fail_nothing() {
    let root = tempfile::tempdir().unwrap();
    let junk = "{not json\n\u{0}\u{1}\n[1,2,3]\n{\"type\":\"something_new\",\"v\":9}\n";
    for path in [
        "web/chats/a.jsonl",
        "web/chats/b.json",
        "projects/p/agent-transcripts/c/c.jsonl",
        "chats/h/c/meta.json",
        "sessions/w/d.jsonl",
        "sessions/w/session_e/state.json",
        "sessions/w/session_e/agents/main/wire.jsonl",
        "session_index.jsonl",
    ] {
        write(&root.path().join(path), junk);
    }
    write(&root.path().join("web/chats/empty.jsonl"), "");
    for provider in providers(root.path()) {
        assert_eq!(
            provider.list().unwrap(),
            Vec::new(),
            "{:?}",
            provider.agent()
        );
    }
}

/// An id is typed into a command line and joined onto paths, and it comes out
/// of a file anything may have written.
#[test]
fn an_id_that_is_not_one_is_never_listed() {
    for bad in ["../up", "a/b", "a\\b", "--yolo", "with space", "a;rm", ".."] {
        let root = tempfile::tempdir().unwrap();
        write(
            &root.path().join("sessions/-repo/d.jsonl"),
            &lines(&[
                serde_json::json!({ "type": "session_start", "id": bad, "cwd": "/repo", "title": "t" }),
            ]),
        );
        let provider = DroidProvider::new(root.path().to_path_buf());
        assert!(provider.list().unwrap().is_empty(), "{bad:?}");
    }
}

#[test]
fn a_huge_transcript_is_read_from_its_ends_only() {
    let root = tempfile::tempdir().unwrap();
    let filler = serde_json::json!({ "type": "message", "message": { "role": "assistant",
        "content": "x".repeat(64 * 1024) } });
    let mut body = lines(&[
        serde_json::json!({ "type": "session_start", "id": "big", "cwd": "/repo" }),
        serde_json::json!({ "type": "message", "message": { "role": "user", "content": "first words" } }),
    ]);
    for _ in 0..200 {
        body.push_str(&format!("{filler}\n"));
    }
    body.push_str(&lines(&[serde_json::json!({ "type": "message",
        "message": { "role": "user", "content": "last words" } })]));
    write(&root.path().join("sessions/-repo/big.jsonl"), &body);
    let provider = DroidProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert_eq!(session.title, "first words");
    assert_eq!(session.preview, "last words");
    let recent = provider.recent(&session).unwrap();
    assert!(recent.len() <= Limits::PREVIEW.utterances);
    assert_eq!(
        recent.last().map(|said| said.text.as_str()),
        Some("last words")
    );
}

fn droid_message(role: &str, content: &str) -> serde_json::Value {
    serde_json::json!({ "type": "message", "message": { "role": role, "content": content } })
}

/// A store of one session for each body, listed with the newest first.
fn droid_sessions(root: &Path, bodies: &[&[serde_json::Value]]) -> Vec<SessionSummary> {
    for (index, body) in bodies.iter().enumerate() {
        let id = format!("s{index}");
        let mut all =
            vec![serde_json::json!({ "type": "session_start", "id": id, "cwd": "/repo" })];
        all.extend_from_slice(body);
        write(
            &root.join(format!("sessions/-repo/{id}.jsonl")),
            &lines(&all),
        );
    }
    let mut listed = DroidProvider::new(root.to_path_buf()).list().unwrap();
    listed.sort_by(|left, right| left.id.cmp(&right.id));
    assert_eq!(listed.len(), bodies.len(), "{listed:#?}");
    listed
}

fn hit(
    provider: &dyn SessionProvider,
    session: &SessionSummary,
    search: &TranscriptSearch,
) -> Option<String> {
    provider
        .search_transcript(session, search)
        .unwrap()
        .map(|hit| hit.snippet)
}

#[test]
fn a_search_pays_for_what_it_reads_and_stops_reading_when_that_is_spent() {
    let root = tempfile::tempdir().unwrap();
    let output = serde_json::json!({ "type": "tool_result", "output": "x".repeat(64 * 1024) });
    let sessions = droid_sessions(
        root.path(),
        &[
            &[output, droid_message("user", "the needle")],
            &[droid_message("user", "another needle")],
        ],
    );
    let provider = DroidProvider::new(root.path().to_path_buf());

    let search = TranscriptSearch::with_budget("needle", 1024).unwrap();
    assert_eq!(
        hit(&provider, &sessions[0], &search),
        None,
        "the tool output spent the budget before the message was reached"
    );
    assert_eq!(hit(&provider, &sessions[1], &search), None);

    let search = TranscriptSearch::with_budget("needle", 1024 * 1024).unwrap();
    assert_eq!(
        hit(&provider, &sessions[0], &search).as_deref(),
        Some("the needle")
    );
    assert_eq!(
        hit(&provider, &sessions[1], &search).as_deref(),
        Some("another needle")
    );
}

#[test]
fn a_line_too_long_to_hold_is_paid_for_too() {
    let root = tempfile::tempdir().unwrap();
    let pasted = droid_message("user", &"x".repeat(3 * 1024 * 1024));
    let sessions = droid_sessions(
        root.path(),
        &[&[pasted, droid_message("user", "the needle")]],
    );
    let provider = DroidProvider::new(root.path().to_path_buf());
    let search = TranscriptSearch::with_budget("needle", 1024 * 1024).unwrap();
    assert_eq!(hit(&provider, &sessions[0], &search), None);
    let search = TranscriptSearch::new("needle").unwrap();
    assert_eq!(
        hit(&provider, &sessions[0], &search).as_deref(),
        Some("the needle")
    );
}

#[test]
fn a_search_reads_no_further_than_the_first_message_that_has_the_words() {
    let root = tempfile::tempdir().unwrap();
    let output = serde_json::json!({ "type": "tool_result", "output": "x".repeat(64 * 1024) });
    let sessions = droid_sessions(
        root.path(),
        &[
            &[
                droid_message("user", "first needle"),
                droid_message("assistant", "second needle"),
                output,
            ],
            &[droid_message("user", "another needle")],
        ],
    );
    let provider = DroidProvider::new(root.path().to_path_buf());
    let search = TranscriptSearch::with_budget("needle", 1024).unwrap();
    assert_eq!(
        hit(&provider, &sessions[0], &search).as_deref(),
        Some("first needle")
    );
    assert_eq!(
        hit(&provider, &sessions[1], &search).as_deref(),
        Some("another needle"),
        "what came after the hit was never read, so it cost nothing"
    );
}

#[test]
fn a_message_under_way_when_the_budget_runs_out_is_still_searched() {
    let root = tempfile::tempdir().unwrap();
    let sessions = droid_sessions(
        root.path(),
        &[&[droid_message(
            "user",
            &format!("needle {}", "x".repeat(4096)),
        )]],
    );
    let provider = DroidProvider::new(root.path().to_path_buf());
    let search = TranscriptSearch::with_budget("needle", 200).unwrap();
    assert!(hit(&provider, &sessions[0], &search).is_some());
}

#[test]
fn a_search_reads_one_session_only_up_to_its_cap() {
    use std::io::{Seek as _, SeekFrom, Write as _};

    let root = tempfile::tempdir().unwrap();
    let sessions = droid_sessions(root.path(), &[&[droid_message("user", "early words")]]);
    let path = sessions[0].log_path.clone().unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(64 * 1024 * 1024)).unwrap();
    write!(file, "\n{}\n", droid_message("user", "late needle")).unwrap();
    let provider = DroidProvider::new(root.path().to_path_buf());
    let search = TranscriptSearch::new("needle").unwrap();
    assert_eq!(hit(&provider, &sessions[0], &search), None);
}

#[test]
fn a_whole_document_is_paid_for_by_its_size() {
    let root = tempfile::tempdir().unwrap();
    for name in ["session-1", "session-2"] {
        let document = serde_json::json!({
            "sessionId": name,
            "summary": "x".repeat(64 * 1024),
            "messages": [
                gemini_context(),
                { "id": "m1", "type": "user", "content": "the needle" },
            ],
        });
        write(
            &root.path().join(format!("web/chats/{name}.json")),
            &document.to_string(),
        );
    }
    let provider = GeminiProvider::new(root.path().to_path_buf());
    let sessions = provider.list().unwrap();
    assert_eq!(sessions.len(), 2, "{sessions:#?}");
    let search = TranscriptSearch::with_budget("needle", 1024).unwrap();
    assert_eq!(
        hit(&provider, &sessions[0], &search).as_deref(),
        Some("the needle"),
        "the read that crosses the line is still allowed"
    );
    assert_eq!(hit(&provider, &sessions[1], &search), None);
}

#[test]
fn a_search_finds_a_message_as_it_ended_up() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("web/chats/session-1.jsonl"),
        &lines(&[
            serde_json::json!({ "sessionId": "g-1" }),
            gemini_context(),
            serde_json::json!({ "id": "m1", "type": "gemini", "content": "Drafting it" }),
            serde_json::json!({ "id": "m1", "type": "gemini", "content": "Added the footer" }),
        ]),
    );
    let provider = GeminiProvider::new(root.path().to_path_buf());
    let session = only(&provider);
    assert!(found(&provider, &session, "the footer"));
    assert!(!found(&provider, &session, "drafting"));
}

/// Writes `text` and has the file look as old as before.
fn write_unnoticed(path: &Path, text: &str) {
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    write(path, text);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

#[test]
fn a_transcript_is_read_again_only_when_it_has_changed() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("sessions/-repo/d.jsonl");
    let transcript = |said: &str| {
        lines(&[
            serde_json::json!({ "type": "session_start", "id": "d", "cwd": "/repo" }),
            serde_json::json!({ "type": "message", "message": { "role": "user", "content": said } }),
        ])
    };
    write(&path, &transcript("one"));
    let provider = DroidProvider::new(root.path().to_path_buf());
    assert_eq!(only(&provider).title, "one");
    write_unnoticed(&path, &transcript("two"));
    assert_eq!(only(&provider).title, "one", "it was not opened");
    write_unnoticed(&path, &transcript("three"));
    assert_eq!(only(&provider).title, "three", "its length is another");

    // One that is gone is forgotten, and not taken for its successor.
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(provider.list().unwrap().is_empty());
    write(&path, &transcript("seven"));
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(modified).unwrap();
    assert_eq!(only(&provider).title, "seven");
}

/// Some CLIs keep a title beside the transcript, which then does not change
/// with it.
#[test]
fn a_new_title_shows_though_the_transcript_is_the_same() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root
            .path()
            .join("projects/repo/agent-transcripts/c/c.jsonl"),
        &lines(&[serde_json::json!({ "role": "user", "message": { "content": "hello" } })]),
    );
    let provider = CursorProvider::new(root.path().to_path_buf());
    // A chat's folder can be there in another workspace without its meta.json.
    write(&root.path().join("chats/a/c/other.json"), "{}");
    for title in ["First", "Second"] {
        write(
            &root.path().join("chats/b/c/meta.json"),
            &serde_json::json!({ "title": title, "cwd": "/repo" }).to_string(),
        );
        assert_eq!(only(&provider).title, title);
    }
}

#[test]
fn a_store_moved_by_the_clis_own_variable_is_taken_only_as_a_full_path() {
    use crate::file_provider::home_from;
    let full = if cfg!(windows) {
        r"C:\stores"
    } else {
        "/stores"
    };
    assert_eq!(home_from(Some(full.into())), Some(full.into()));
    assert_eq!(home_from(Some("stores".into())), None);
    assert_eq!(home_from(Some("".into())), None);
    assert_eq!(home_from(None), None);
}
