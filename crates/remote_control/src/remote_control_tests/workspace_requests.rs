//! The workspace channel as a paired device meets it: the real session, the
//! real encryption, a repository on a fake disk and a fake GitHub.

use std::{any::TypeId, path::Path};

use github::FakeWrite;
use project::Project;
use remote_relay_protocol::{
    ChangesReply, Control, IdentifiedReply, IdentifiedRequest, InnerKind, MAX_INNER_PAYLOAD_LEN,
    MAX_WORKSPACE_PART_BYTES, MergeChoice, StagedState, WORKSPACE_CHANNEL_ID, WorkspaceChange,
    WorkspaceMessageReader, WorkspaceReply, WorkspaceRequest, decode_workspace_reply,
    encode_workspace_message, error_code, workspace_error,
};
use serde_json::{Value, json};
use util::path;
use workspace::notifications::NotificationId;

use super::{
    file_requests::greeted,
    session_requests::{Folder, window, worktree_id_of},
    *,
};
use crate::{
    hosting::WRITE_DEADLINE,
    open_notice::{ChangedToast, change_toast},
    workspace_service_tests::{HEAD, fake_disk, on_github},
};

const STREAM: u32 = 9;

fn attach(stream_id: u32) -> Control {
    Control::TerminalAttach {
        terminal_id: WORKSPACE_CHANNEL_ID.into(),
        stream_id,
    }
}

fn attached(stream_id: u32) -> Control {
    Control::TerminalAttached {
        terminal_id: WORKSPACE_CHANNEL_ID.into(),
        stream_id,
        columns: 0,
        rows: 0,
    }
}

/// Opens the channel, which must be answered.
fn open_channel(connected: &mut Connected, browser: &Browser, cx: &mut TestAppContext) {
    connected.controls(browser);
    connected.send(browser, &attach(STREAM));
    cx.run_until_parked();
    assert_eq!(connected.controls(browser), [attached(STREAM)]);
}

fn message(id: u32, request: WorkspaceRequest) -> Vec<u8> {
    encode_workspace_message(&IdentifiedRequest { id, request }).expect("it encodes")
}

/// Whatever the host has answered on the channel since.
fn replies(connected: &mut Connected, browser: &Browser) -> Vec<IdentifiedReply> {
    let mut reader = WorkspaceMessageReader::default();
    let mut replies = Vec::new();
    for (kind, stream_id, payload) in connected.receive(browser) {
        assert!(payload.len() <= MAX_INNER_PAYLOAD_LEN);
        if kind == InnerKind::Data && stream_id == STREAM {
            for message in reader.read(&payload).expect("whole messages") {
                replies.push(decode_workspace_reply(&message).expect("a reply"));
            }
        }
    }
    replies
}

fn ask(
    connected: &mut Connected,
    browser: &Browser,
    id: u32,
    request: WorkspaceRequest,
    cx: &mut TestAppContext,
) -> Vec<WorkspaceReply> {
    connected.send_data(browser, STREAM, &message(id, request));
    cx.run_until_parked();
    replies(connected, browser)
        .into_iter()
        .map(|reply| {
            assert_eq!(reply.id, id);
            reply.reply
        })
        .collect()
}

fn error_of(replies: &[WorkspaceReply]) -> &str {
    match replies {
        [WorkspaceReply::Error { code, .. }] => code,
        other => panic!("not one error: {other:?}"),
    }
}

fn changes_of(replies: Vec<WorkspaceReply>) -> ChangesReply {
    match replies.as_slice() {
        [WorkspaceReply::Changes(changes)] => changes.clone(),
        other => panic!("not changes: {other:?}"),
    }
}

async fn open_work(
    cx: &mut TestAppContext,
) -> (std::sync::Arc<fs::FakeFs>, Entity<Project>, String) {
    let fs = fake_disk(cx).await;
    let project = Project::test(fs.clone(), [Path::new(path!("/work"))], cx).await;
    cx.run_until_parked();
    let root = project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().expect("a folder");
        worktree.read(cx).id().to_proto().to_string()
    });
    (fs, project, root)
}

fn write(operation: &str, root: &str, change: WorkspaceChange) -> WorkspaceRequest {
    WorkspaceRequest::Write {
        operation: operation.into(),
        root: root.into(),
        change,
    }
}

fn stage(operation: &str, root: &str, path: &str) -> WorkspaceRequest {
    let paths = vec![path.to_string()];
    write(operation, root, WorkspaceChange::Stage { paths })
}

#[gpui::test]
async fn a_device_looks_at_the_changes_and_stages_one(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, _project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    let look = || WorkspaceRequest::Changes { root: root.clone() };
    let changes = changes_of(ask(&mut connected, &browser, 1, look(), cx));
    assert_eq!(changes.files.len(), 3);
    assert_eq!(
        ask(
            &mut connected,
            &browser,
            2,
            stage("one", &root, "edited.txt"),
            cx
        ),
        [WorkspaceReply::Done { version: None }]
    );
    let changes = changes_of(ask(&mut connected, &browser, 3, look(), cx));
    let edited = changes
        .files
        .iter()
        .find(|file| file.path == "edited.txt")
        .expect("it is still listed");
    assert_eq!(edited.staged, StagedState::All);
}

#[gpui::test]
async fn requests_this_zode_does_not_know_are_answered_and_the_rest_still_works(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, _project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    let raw = |value: Value| {
        let body = value.to_string();
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend(body.as_bytes());
        bytes
    };
    for (request, expected) in [
        (
            json!({"id": 1, "t": "blame", "root": root}),
            workspace_error::UNSUPPORTED,
        ),
        (
            json!({"id": 1, "t": "write", "operation": "x", "root": root, "change": {"kind": "rebase"}}),
            workspace_error::UNSUPPORTED,
        ),
        (json!({"id": 1, "t": "changes"}), error_code::MALFORMED),
    ] {
        connected.send_data(&browser, STREAM, &raw(request.clone()));
        cx.run_until_parked();
        let answered: Vec<_> = replies(&mut connected, &browser)
            .into_iter()
            .map(|reply| reply.reply)
            .collect();
        assert_eq!(error_of(&answered), expected, "{request}");
    }
    // What a later version adds to a request it already has is passed over.
    let grown = raw(json!({"id": 1, "t": "changes", "root": root, "deep": true}));
    // One byte at a time: how it is cut into frames says nothing.
    for byte in grown {
        connected.send_data(&browser, STREAM, &[byte]);
    }
    cx.run_until_parked();
    assert_eq!(replies(&mut connected, &browser).len(), 1);
}

#[gpui::test]
async fn a_message_past_the_limit_closes_the_channel_and_not_the_session(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, _project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    connected.send_data(&browser, STREAM, &u32::MAX.to_be_bytes());
    cx.run_until_parked();
    assert_eq!(
        connected.controls(&browser),
        [Control::TerminalClosed {
            terminal_id: WORKSPACE_CHANNEL_ID.into(),
            exit_code: None,
        }]
    );
    open_channel(&mut connected, &browser, cx);
    let look = WorkspaceRequest::Changes { root };
    changes_of(ask(&mut connected, &browser, 1, look, cx));
}

#[gpui::test]
async fn the_channel_takes_no_stream_that_is_in_use_and_is_closed_when_asked(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, _project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    connected.send(&browser, &attach(STREAM));
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    assert!(
        matches!(&controls[..], [Control::Error { code, .. }] if code == error_code::MALFORMED),
        "{controls:?}"
    );
    connected.send(
        &browser,
        &Control::TerminalDetach {
            terminal_id: WORKSPACE_CHANNEL_ID.into(),
        },
    );
    let look = WorkspaceRequest::Changes { root };
    assert_eq!(ask(&mut connected, &browser, 1, look, cx), []);
    open_channel(&mut connected, &browser, cx);
}

#[gpui::test]
async fn a_large_file_comes_in_bounded_parts_and_a_save_goes_back(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (fs, _project, root) = open_work(cx).await;
    let long: String = (0..20_000).map(|line| format!("dòng {line}\n")).collect();
    fs.insert_file(path!("/work/long.txt"), long.clone().into_bytes())
        .await;
    cx.run_until_parked();
    open_channel(&mut connected, &browser, cx);
    let read = WorkspaceRequest::File {
        root: root.clone(),
        path: "long.txt".into(),
    };
    let mut answered = ask(&mut connected, &browser, 1, read, cx);
    let Some(WorkspaceReply::File { parts, version, .. }) = answered.pop() else {
        panic!("not a file");
    };
    assert!(parts > 1);
    assert_eq!(answered.len(), parts as usize);
    let mut text = String::new();
    for (expected, part) in (0..).zip(answered) {
        let WorkspaceReply::Part { index, text: part } = part else {
            panic!("not a part");
        };
        assert_eq!(index, expected);
        assert!(part.len() <= MAX_WORKSPACE_PART_BYTES);
        text.push_str(&part);
    }
    assert_eq!(text, long);

    // Larger than one frame going up as well.
    let edited = long.replacen("dòng 0", "dòng không", 1);
    let save = write(
        "save",
        &root,
        WorkspaceChange::SaveFile {
            path: "long.txt".into(),
            version,
            text: edited.clone(),
        },
    );
    for chunk in message(2, save).chunks(MAX_INNER_PAYLOAD_LEN) {
        connected.send_data(&browser, STREAM, chunk);
    }
    cx.run_until_parked();
    let saved = replies(&mut connected, &browser);
    assert!(
        matches!(
            &saved[..],
            [IdentifiedReply {
                id: 2,
                reply: WorkspaceReply::Done { version: Some(_) }
            }]
        ),
        "{saved:?}"
    );
    assert_eq!(
        fs::Fs::load(&*fs, path!("/work/long.txt").as_ref())
            .await
            .expect("reads"),
        edited
    );
}

#[gpui::test]
async fn a_change_whose_answer_is_lost_is_finished_told_and_never_made_twice(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (fs, _project, root) = open_work(cx).await;
    let backend = on_github(&fs, cx);
    let merge = || {
        write(
            "merge once",
            &root,
            WorkspaceChange::Merge {
                number: 7,
                head: HEAD.into(),
                method: MergeChoice::Squash,
            },
        )
    };
    let release = backend.hold_next_merge();
    open_channel(&mut connected, &browser, cx);
    assert_eq!(ask(&mut connected, &browser, 1, merge(), cx), []);
    assert_eq!(
        error_of(&ask(
            &mut connected,
            &browser,
            2,
            stage("another", &root, "edited.txt"),
            cx
        )),
        workspace_error::BUSY
    );

    // The phone goes through a tunnel while GitHub is merging.
    browser.client.close(connected.session_id);
    cx.run_until_parked();
    let mut again = open_session(&rig, &browser, cx);
    again.send(&browser, &hello(1));
    cx.run_until_parked();
    open_channel(&mut again, &browser, cx);
    let outcome = |operation: &str| WorkspaceRequest::Outcome {
        operation: operation.into(),
    };
    assert_eq!(
        ask(&mut again, &browser, 1, outcome("merge once"), cx),
        [],
        "it is still being merged"
    );
    release.send(()).ok();
    cx.run_until_parked();
    let told: Vec<_> = replies(&mut again, &browser)
        .into_iter()
        .map(|reply| reply.reply)
        .collect();
    assert_eq!(told, [WorkspaceReply::Done { version: None }]);

    assert_eq!(
        ask(&mut again, &browser, 2, merge(), cx),
        [WorkspaceReply::Done { version: None }],
        "sent again, it is answered again"
    );
    let merges = backend
        .writes()
        .iter()
        .filter(|write| matches!(write, FakeWrite::MergePullRequest(..)))
        .count();
    assert_eq!(merges, 1);

    // GitHub merges once however often it is asked. A comment it takes twice.
    for id in 4..6 {
        let comment = WorkspaceChange::Comment {
            number: 7,
            body: "Merged from the train".into(),
        };
        assert_eq!(
            ask(
                &mut again,
                &browser,
                id,
                write("say once", &root, comment),
                cx
            ),
            [WorkspaceReply::Done { version: None }]
        );
    }
    let comments = backend
        .writes()
        .iter()
        .filter(|write| matches!(write, FakeWrite::AddComment(..)))
        .count();
    assert_eq!(comments, 1);
    assert_eq!(
        error_of(&ask(&mut again, &browser, 3, outcome("never asked"), cx)),
        error_code::NOT_FOUND
    );
}

/// The name a device gives a folder says where its change is kept apart, so
/// only that of an open folder may get as far as being remembered.
#[gpui::test]
async fn a_change_to_a_folder_that_is_not_open_is_refused_and_nothing_of_it_kept(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, _project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    let told = |message: &str| {
        [WorkspaceReply::Error {
            code: error_code::NOT_FOUND.into(),
            message: message.into(),
        }]
    };

    // The second names the open folder, in more than any id is.
    for (id, made_up) in [(1, "9".repeat(1000)), (4, format!("{root:0>65}"))] {
        let operation = format!("made up {id}");
        let change = stage(&operation, &made_up, "edited.txt");
        assert_eq!(
            ask(&mut connected, &browser, id, change, cx),
            told("there is no such file or folder")
        );
        let outcome = WorkspaceRequest::Outcome {
            operation: operation.clone(),
        };
        assert_eq!(
            ask(&mut connected, &browser, id + 1, outcome, cx),
            told("this Zode knows of no such change")
        );
        let change = stage(&operation, &root, "edited.txt");
        assert_eq!(
            ask(&mut connected, &browser, id + 2, change, cx),
            [WorkspaceReply::Done { version: None }],
            "the name was not taken"
        );
    }
    let longest = stage("longest", &format!("{root:0>64}"), "new.txt");
    assert_eq!(
        ask(&mut connected, &browser, 7, longest, cx),
        [WorkspaceReply::Done { version: None }]
    );
}

#[gpui::test]
async fn a_change_sent_again_after_its_folder_was_closed_is_still_answered(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_fs, project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    let done = [WorkspaceReply::Done { version: None }];
    let change = || stage("once", &root, "edited.txt");
    assert_eq!(ask(&mut connected, &browser, 1, change(), cx), done);

    project.update(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().expect("a folder");
        let id = worktree.read(cx).id();
        project.remove_worktree(id, cx);
    });
    cx.run_until_parked();
    assert_eq!(ask(&mut connected, &browser, 2, change(), cx), done);
}

/// A merge that GitHub never answers, being waited for.
async fn merging(
    connected: &mut Connected,
    browser: &Browser,
    cx: &mut TestAppContext,
) -> (
    Entity<Project>,
    String,
    futures::channel::oneshot::Sender<()>,
) {
    let (fs, project, root) = open_work(cx).await;
    let backend = on_github(&fs, cx);
    let release = backend.hold_next_merge();
    open_channel(connected, browser, cx);
    let merge = WorkspaceChange::Merge {
        number: 7,
        head: HEAD.into(),
        method: MergeChoice::Squash,
    };
    let merge = write("merge", &root, merge);
    assert_eq!(ask(connected, browser, 1, merge, cx), []);
    assert!(!release.is_canceled());
    (project, root, release)
}

#[gpui::test]
async fn a_device_stops_the_change_it_has_running_and_can_make_another(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_project, root, release) = merging(&mut connected, &browser, cx).await;
    let cancel = |operation: &str| WorkspaceRequest::Cancel {
        operation: operation.into(),
    };
    assert_eq!(
        error_of(&ask(&mut connected, &browser, 2, cancel("another"), cx)),
        error_code::NOT_FOUND
    );
    assert!(!release.is_canceled());

    connected.send_data(&browser, STREAM, &message(3, cancel("merge")));
    cx.run_until_parked();
    let mut told: Vec<_> = replies(&mut connected, &browser)
        .into_iter()
        .map(|reply| (reply.id, error_of(&[reply.reply]).to_string()))
        .collect();
    told.sort();
    let unconfirmed = workspace_error::UNCONFIRMED.to_string();
    assert_eq!(told, [(1, unconfirmed.clone()), (3, unconfirmed)]);
    assert!(release.is_canceled(), "nothing waits for GitHub any more");

    let stage = stage("another", &root, "edited.txt");
    assert_eq!(
        ask(&mut connected, &browser, 4, stage, cx),
        [WorkspaceReply::Done { version: None }]
    );
}

#[gpui::test]
async fn forgetting_a_device_ends_the_change_it_has_running(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    rig.host
        .update(cx, |host, cx| host.forget_device("browser-1", cx));
    cx.run_until_parked();
    assert!(release.is_canceled());
}

#[gpui::test]
async fn turning_remote_control_off_stops_the_change_a_device_has_running(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    rig.host.update(cx, |host, cx| host.turn_off(cx));
    cx.run_until_parked();
    assert!(release.is_canceled(), "nothing waits for GitHub any more");
}

#[gpui::test]
async fn switching_the_setting_off_stops_the_change_a_device_has_running(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    set_remote_control(cx, false, None);
    cx.run_until_parked();
    assert!(release.is_canceled());
}

#[gpui::test]
async fn signing_out_stops_the_change_a_device_has_running(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    rig.account
        .update(cx, |account, cx| account.sign_out(cx).detach());
    cx.run_until_parked();
    assert!(release.is_canceled());
}

#[gpui::test]
async fn a_device_forgotten_after_remote_control_was_turned_off_has_nothing_running(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    rig.host.update(cx, |host, cx| {
        host.turn_off(cx);
        host.forget_device("browser-1", cx);
    });
    cx.run_until_parked();
    assert!(
        rig.host
            .read_with(cx, |host, _| host.trusted_devices().is_empty())
    );
    assert!(release.is_canceled());
}

#[gpui::test]
async fn disconnecting_all_devices_leaves_their_changes_running(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    rig.host.update(cx, |host, cx| host.disconnect_all(cx));
    cx.run_until_parked();
    assert!(!release.is_canceled());
}

/// A stage waiting for its turn behind another git job of the repository.
#[gpui::test]
async fn a_change_waiting_for_its_turn_is_never_made_once_remote_control_is_off(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_fs, project, root) = open_work(cx).await;
    open_channel(&mut connected, &browser, cx);
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("a repository");
    let (finish, finished) = futures::channel::oneshot::channel::<()>();
    let before = repository.update(cx, |repository, _| {
        repository.send_job(None, move |_, _| async move { finished.await.is_ok() })
    });
    let stage = stage("slow", &root, "edited.txt");
    assert_eq!(ask(&mut connected, &browser, 1, stage, cx), []);

    rig.host.update(cx, |host, cx| host.turn_off(cx));
    cx.run_until_parked();
    finish.send(()).expect("it waits");
    assert!(before.await.expect("it ran"));
    cx.run_until_parked();
    repository
        .update(cx, |repository, cx| repository.rescan_and_wait(cx))
        .await;
    repository.read_with(cx, |repository, _| {
        let edited = repository
            .cached_status()
            .find(|entry| entry.repo_path.as_unix_str() == "edited.txt")
            .expect("it is still a change");
        assert!(!edited.status.staging().has_staged(), "{edited:?}");
    });
}

/// Turns remote control off and on again, and connects the browser anew.
fn off_and_on(rig: &Rig, browser: &Browser, cx: &mut TestAppContext) -> Connected {
    rig.host.update(cx, |host, cx| host.turn_off(cx));
    cx.run_until_parked();
    rig.host
        .update(cx, |host, cx| host.resume_after_manual_off(cx));
    cx.run_until_parked();
    let mut again = open_session(rig, browser, cx);
    again.send(browser, &hello(1));
    cx.run_until_parked();
    open_channel(&mut again, browser, cx);
    again
}

#[gpui::test]
async fn what_was_asked_before_remote_control_went_off_is_not_done_again_once_it_is_on(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, root, _release) = merging(&mut connected, &browser, cx).await;
    // One change to a repository at a time, so the merge is given up first.
    let cancel = WorkspaceRequest::Cancel {
        operation: "merge".into(),
    };
    connected.send_data(&browser, STREAM, &message(2, cancel));
    cx.run_until_parked();
    replies(&mut connected, &browser);
    let stage = stage("finished", &root, "edited.txt");
    assert_eq!(
        ask(&mut connected, &browser, 3, stage, cx),
        [WorkspaceReply::Done { version: None }]
    );

    let mut again = off_and_on(&rig, &browser, cx);
    let outcome = WorkspaceRequest::Outcome {
        operation: "finished".into(),
    };
    assert_eq!(
        ask(&mut again, &browser, 1, outcome, cx),
        [WorkspaceReply::Done { version: None }]
    );
    let merge = WorkspaceChange::Merge {
        number: 7,
        head: HEAD.into(),
        method: MergeChoice::Squash,
    };
    assert_eq!(
        error_of(&ask(
            &mut again,
            &browser,
            2,
            write("merge", &root, merge),
            cx
        )),
        workspace_error::UNCONFIRMED,
        "it is remembered as given up, not made again"
    );
}

#[gpui::test]
async fn a_change_that_never_ends_is_given_up_after_a_while(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_project, _root, release) = merging(&mut connected, &browser, cx).await;
    cx.executor().advance_clock(WRITE_DEADLINE / 2);
    cx.run_until_parked();
    assert!(!release.is_canceled(), "a hook may take minutes");
    cx.executor().advance_clock(WRITE_DEADLINE);
    cx.run_until_parked();
    assert!(release.is_canceled());
}

#[gpui::test]
async fn a_change_shows_on_the_screen_once_for_a_run_of_the_same_kind(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let workspace = &workspaces[0];
    let root = worktree_id_of(workspace, cx);
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().clone()
    });
    let file = folder.root.join("note.txt");
    fs.atomic_write(file, "one\n".into()).await.expect("writes");
    cx.run_until_parked();
    open_channel(&mut connected, &browser, cx);
    let toasts = |cx: &mut gpui::VisualTestContext| {
        workspace.read_with(cx, |workspace, _| {
            workspace
                .notification_ids()
                .iter()
                .filter(|id| {
                    matches!(id, NotificationId::Composite(kind, _) if *kind == TypeId::of::<ChangedToast>())
                })
                .count()
        })
    };
    let mut save = |id: u32, version: String, text: &str, cx: &mut TestAppContext| {
        let change = WorkspaceChange::SaveFile {
            path: "note.txt".into(),
            version,
            text: text.into(),
        };
        let request = write(&format!("save {id}"), &root, change);
        ask(&mut connected, &browser, id, request, cx)
    };
    assert_eq!(
        error_of(&save(1, "not the version".into(), "two\n", cx)),
        workspace_error::CHANGED
    );
    assert_eq!(toasts(cx), 0, "nothing was changed, so nothing is said");
    // The sha256 of "one\n".
    let version = "2c8b08da5ce60398e1f19af0e5dccc744df274b826abe585eaba68c525434806";
    let saved = save(2, version.into(), "two\n", cx);
    let [
        WorkspaceReply::Done {
            version: Some(version),
        },
    ] = saved.as_slice()
    else {
        panic!("{saved:?}");
    };
    assert_eq!(toasts(cx), 1);
    save(3, version.clone(), "three\n", cx);
    assert_eq!(toasts(cx), 1, "the second takes the place of the first");
}

#[test]
fn the_notice_names_the_device_what_it_did_and_the_folder() {
    assert_eq!(
        change_toast("Pixel 9", "pushed the branch", "zode"),
        "Pixel 9 pushed the branch in zode"
    );
    let long = change_toast("phone", &format!("saved {}", "x".repeat(500)), "zode");
    assert!(long.chars().count() < 160, "{long}");
}
