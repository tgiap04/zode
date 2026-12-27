use super::*;
use serde_json::json;

fn every_change() -> Vec<WorkspaceChange> {
    let paths = vec!["src/main.rs".to_string()];
    vec![
        WorkspaceChange::Stage {
            paths: paths.clone(),
        },
        WorkspaceChange::Unstage { paths },
        WorkspaceChange::Discard {
            files: vec![ShownFile {
                path: "src/main.rs".into(),
                version: "v1".into(),
            }],
        },
        WorkspaceChange::Commit {
            message: "Fix".into(),
            staged_version: "s1".into(),
        },
        WorkspaceChange::Push {
            to: Some("origin/feature".into()),
        },
        WorkspaceChange::SaveFile {
            path: "a.txt".into(),
            version: "v1".into(),
            text: "one\n".into(),
        },
        WorkspaceChange::Comment {
            number: 7,
            body: "Nice".into(),
        },
        WorkspaceChange::Review {
            number: 7,
            head: "abc".into(),
            verdict: ReviewVerdict::RequestChanges,
            body: "Please".into(),
        },
        WorkspaceChange::Merge {
            number: 7,
            head: "abc".into(),
            method: MergeChoice::Squash,
        },
    ]
}

fn every_request() -> Vec<WorkspaceRequest> {
    let root = "12".to_string();
    let path = "src/main.rs".to_string();
    let mut requests = vec![
        WorkspaceRequest::Changes { root: root.clone() },
        WorkspaceRequest::ChangeDiff {
            root: root.clone(),
            path: path.clone(),
        },
        WorkspaceRequest::File {
            root: root.clone(),
            path: path.clone(),
        },
        WorkspaceRequest::PullRequest { root: root.clone() },
        WorkspaceRequest::PullRequestDiff {
            root: root.clone(),
            number: 7,
            path,
        },
        WorkspaceRequest::Usage,
        WorkspaceRequest::Outcome {
            operation: "op-1".into(),
        },
        WorkspaceRequest::Cancel {
            operation: "op-1".into(),
        },
    ];
    requests.extend(
        every_change()
            .into_iter()
            .map(|change| WorkspaceRequest::Write {
                operation: "op-1".into(),
                root: root.clone(),
                change,
            }),
    );
    requests
}

fn unframed(message: &impl Serialize) -> Vec<u8> {
    let framed = encode_workspace_message(message).expect("encodes");
    let mut messages = WorkspaceMessageReader::default()
        .read(&framed)
        .expect("reads");
    assert_eq!(messages.len(), 1);
    messages.remove(0)
}

fn decode(value: Value) -> DecodedRequest {
    decode_workspace_request(value.to_string().as_bytes()).expect("names a request")
}

#[test]
fn every_request_survives_the_wire_and_is_known_by_its_name() {
    let mut names = std::collections::BTreeSet::new();
    let mut kinds = std::collections::BTreeSet::new();
    for request in every_request() {
        let sent = IdentifiedRequest { id: 9, request };
        let message = unframed(&sent);
        let value: Value = serde_json::from_slice(&message).expect("json");
        names.insert(value["t"].as_str().expect("a type").to_string());
        if let Some(kind) = value["change"]["kind"].as_str() {
            kinds.insert(kind.to_string());
        }
        assert_eq!(
            decode_workspace_request(&message).expect("decodes"),
            DecodedRequest::Known(sent)
        );
    }
    assert_eq!(names, KNOWN_REQUESTS.map(String::from).into());
    assert_eq!(kinds, KNOWN_CHANGES.map(String::from).into());
}

#[test]
fn a_request_from_a_newer_device_is_told_apart_from_a_broken_one() {
    assert_eq!(
        decode(json!({"t": "blame", "id": 3, "root": "1"})),
        DecodedRequest::Unknown { id: 3 }
    );
    assert_eq!(
        decode(json!({
            "t": "write", "id": 4, "root": "1", "operation": "x",
            "change": {"kind": "rebase"}
        })),
        DecodedRequest::Unknown { id: 4 }
    );
    assert_eq!(
        decode(json!({"t": "changes", "id": 5})),
        DecodedRequest::Malformed { id: 5 }
    );
    assert_eq!(
        decode(json!({
            "t": "write", "id": 6, "root": "1", "operation": "x",
            "change": {"kind": "stage"}
        })),
        DecodedRequest::Malformed { id: 6 }
    );
    assert_eq!(
        decode(json!({"t": "changes", "id": 7, "root": "1", "added_later": true})),
        DecodedRequest::Known(IdentifiedRequest {
            id: 7,
            request: WorkspaceRequest::Changes { root: "1".into() }
        }),
        "a field nobody knows is passed over"
    );
}

#[test]
fn a_message_that_names_no_request_cannot_be_answered() {
    for message in [
        json!({"t": "changes", "root": "1"}),
        json!({"t": "changes", "root": "1", "id": -1}),
        json!({"t": "changes", "root": "1", "id": 1u64 << 40}),
        json!([1, 2]),
    ] {
        assert!(matches!(
            decode_workspace_request(message.to_string().as_bytes()),
            Err(WorkspaceMessageError::NoRequest)
        ));
    }
    assert!(matches!(
        decode_workspace_request(b"not json"),
        Err(WorkspaceMessageError::NotJson(_))
    ));
}

#[test]
fn messages_are_put_together_however_they_were_cut() {
    let first = encode_workspace_message(&json!({"a": "é"})).expect("encodes");
    let second = encode_workspace_message(&json!({"b": 2})).expect("encodes");
    let joined = [first, second].concat();
    for size in [1, 3, 5, joined.len()] {
        let mut reader = WorkspaceMessageReader::default();
        let mut messages = Vec::new();
        for piece in joined.chunks(size) {
            messages.extend(reader.read(piece).expect("reads"));
        }
        let messages: Vec<Value> = messages
            .iter()
            .map(|message| serde_json::from_slice(message).expect("json"))
            .collect();
        assert_eq!(messages, [json!({"a": "é"}), json!({"b": 2})], "by {size}");
    }
}

#[test]
fn a_length_nobody_reads_is_refused_before_the_message_arrives() {
    let longest = (MAX_WORKSPACE_MESSAGE_BYTES as u32).to_be_bytes();
    assert!(
        WorkspaceMessageReader::default()
            .read(&longest)
            .expect("a message this long is waited for")
            .is_empty()
    );
    let too_long = (MAX_WORKSPACE_MESSAGE_BYTES as u32 + 1).to_be_bytes();
    assert!(matches!(
        WorkspaceMessageReader::default().read(&too_long),
        Err(WorkspaceMessageError::TooLong(_))
    ));
    assert!(matches!(
        WorkspaceMessageReader::default().read(&[0; 4]),
        Err(WorkspaceMessageError::Empty)
    ));
    let text = "x".repeat(MAX_WORKSPACE_MESSAGE_BYTES);
    assert!(matches!(
        encode_workspace_message(&json!({ "text": text })),
        Err(WorkspaceMessageError::TooLong(_))
    ));
}

#[test]
fn the_largest_file_fits_a_message_however_it_is_escaped() {
    let save = IdentifiedRequest {
        id: 1,
        request: WorkspaceRequest::Write {
            operation: "x".repeat(MAX_OPERATION_LEN),
            root: "1".into(),
            change: WorkspaceChange::SaveFile {
                path: "p".repeat(4096),
                version: "v".repeat(64),
                text: "\u{1}".repeat(MAX_SAVED_FILE_BYTES),
            },
        },
    };
    assert!(encode_workspace_message(&save).is_ok());
}

#[test]
fn text_is_cut_into_parts_between_characters() {
    assert!(split_workspace_text("").is_empty());
    assert_eq!(split_workspace_text("short"), ["short"]);
    let text = "é".repeat(MAX_WORKSPACE_PART_BYTES);
    let text = format!("a{text}");
    let parts = split_workspace_text(&text);
    assert!(parts.len() > 2);
    assert!(
        parts
            .iter()
            .all(|part| !part.is_empty() && part.len() <= MAX_WORKSPACE_PART_BYTES)
    );
    assert_eq!(parts.concat(), text);
}

#[test]
fn a_reply_reads_as_it_is_documented() {
    let reply = IdentifiedReply {
        id: 2,
        reply: WorkspaceReply::Changes(ChangesReply {
            branch: Some("main".into()),
            ahead: 1,
            files: vec![ChangedFile {
                path: "a.txt".into(),
                state: FileState::Conflict,
                staged: StagedState::Partly,
                added: Some(1),
                deleted: None,
                version: "v1".into(),
            }],
            staged_version: "s1".into(),
            push_to: Some("origin/main".into()),
            can_change: true,
            ..ChangesReply::default()
        }),
    };
    let message = unframed(&reply);
    assert_eq!(
        serde_json::from_slice::<Value>(&message).expect("json"),
        json!({
            "t": "changes", "id": 2, "branch": "main", "ahead": 1, "behind": 0,
            "files": [{"path": "a.txt", "state": "conflict", "staged": "partly", "added": 1, "version": "v1"}],
            "truncated": false, "staged_elsewhere": 0, "staged_version": "s1",
            "push_to": "origin/main", "can_change": true
        })
    );
    assert_eq!(decode_workspace_reply(&message).expect("decodes"), reply);
}
