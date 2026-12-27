//! File browsing as a paired browser meets it: the real session, the real
//! encryption, a project on a fake disk.

use std::{path::Path, time::Duration};

use fs::FakeFs;
use project::Project;
use remote_relay_protocol::{
    Control, InnerKind, MAX_INNER_PAYLOAD_LEN, decode_control, error_code,
};
use serde_json::json;
use util::path;

use super::*;
use crate::file_browse;

const HOST_STREAMS_FROM: u32 = 0x8000_0000;

async fn signed_in_rig(cx: &mut TestAppContext) -> Rig {
    rig_with_files(
        cx,
        true,
        AccountStatus::SignedIn(AccountUser {
            id: USER_ID.into(),
            email: "ada@example.com".into(),
            name: None,
            avatar_url: None,
        }),
        true,
    )
    .await
}

pub(super) async fn greeted(cx: &mut TestAppContext) -> (Rig, Browser, Connected) {
    let rig = signed_in_rig(cx).await;
    let browser = Browser::new(&rig, "browser-1");
    pair(&rig, &browser, cx);
    let mut connected = open_session(&rig, &browser, cx);
    connected.send(&browser, &hello(1));
    cx.run_until_parked();
    (rig, browser, connected)
}

/// As [`greeted`], with a relay connection that has room for only a few frames
/// at once.
async fn greeted_on_a_narrow_relay(cx: &mut TestAppContext) -> (Rig, Browser, Connected) {
    let rig = rig_with_files(
        cx,
        false,
        AccountStatus::SignedIn(AccountUser {
            id: USER_ID.into(),
            email: "ada@example.com".into(),
            name: None,
            avatar_url: None,
        }),
        true,
    )
    .await;
    rig.relay.set_outbound_capacity(4);
    set_remote_control(cx, true, None);
    cx.run_until_parked();
    let browser = Browser::new(&rig, "browser-1");
    pair(&rig, &browser, cx);
    let mut connected = open_session(&rig, &browser, cx);
    connected.send(&browser, &hello(1));
    cx.run_until_parked();
    (rig, browser, connected)
}

fn read_request(request_id: u32, worktree_id: &str, path: &str) -> Control {
    Control::FileRead {
        request_id,
        worktree_id: Some(worktree_id.to_string()),
        path: path.to_string(),
    }
}

async fn open_project(cx: &mut TestAppContext) -> (Entity<Project>, String) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/work"),
        json!({ "src": { "main.rs": "fn main() {}\n" }, "README.md": "# work\n" }),
    )
    .await;
    let big: String = (0..40_000)
        .map(|index| format!("line {index:06}\n"))
        .collect();
    fs.insert_file(path!("/work/big.txt"), big.into_bytes())
        .await;
    let project = Project::test(fs, [Path::new(path!("/work"))], cx).await;
    cx.run_until_parked();
    let id = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .next()
            .expect("a worktree")
            .read(cx)
            .id()
            .to_proto()
            .to_string()
    });
    (project, id)
}

#[gpui::test]
async fn the_files_capability_is_advertised_when_the_host_can_serve_files(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[0],
            Control::HelloAck { capabilities, .. }
                if capabilities
                    == &["terminal".to_string(), "files".to_string(), "upload".to_string(), "workspace".to_string(), "push".to_string()]
        ),
        "{controls:?}"
    );
}

#[gpui::test]
async fn a_paired_browser_lists_the_roots_then_reads_a_file_in_frames(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);

    connected.send(
        &browser,
        &Control::FilesList {
            request_id: 1,
            worktree_id: None,
            path: String::new(),
        },
    );
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    let Control::FilesListReply {
        request_id: 1,
        entries,
        more: false,
        ..
    } = &controls[0]
    else {
        panic!("{controls:?}");
    };
    assert_eq!(entries[0].name, "work");
    assert_eq!(
        entries[0].worktree_id.as_deref(),
        Some(worktree_id.as_str())
    );

    connected.send(
        &browser,
        &Control::FileRead {
            request_id: 2,
            worktree_id: Some(worktree_id),
            path: "big.txt".into(),
        },
    );
    cx.run_until_parked();
    let frames = connected.receive(&browser);
    let (kind, _, payload) = &frames[0];
    assert_eq!(*kind, InnerKind::Control);
    let Control::FileReadReply {
        request_id: 2,
        size,
        stream_id,
    } = decode_control(payload).expect("a control message")
    else {
        panic!("not a read reply");
    };
    assert!(stream_id >= HOST_STREAMS_FROM);
    assert_eq!(size, 40_000 * 12);

    let data: Vec<&(InnerKind, u32, Vec<u8>)> = frames[1..].iter().collect();
    let (end, content) = data.split_last().expect("frames");
    assert_eq!((end.0, end.1, end.2.len()), (InnerKind::Data, stream_id, 0));
    assert!(content.len() > 1, "a file that size spans several frames");
    assert!(
        content
            .iter()
            .all(|(kind, stream, bytes)| *kind == InnerKind::Data
                && *stream == stream_id
                && !bytes.is_empty()
                && bytes.len() <= MAX_INNER_PAYLOAD_LEN)
    );
    let received: Vec<u8> = content
        .iter()
        .flat_map(|(_, _, bytes)| bytes.clone())
        .collect();
    assert_eq!(received.len() as u64, size);
    assert!(received.starts_with(b"line 000000\n"));
}

#[gpui::test]
async fn a_path_outside_the_folder_is_not_found_over_the_wire_and_the_session_lives(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);

    for (request_id, path) in [(5, "../../etc/passwd"), (6, "/etc/passwd")] {
        connected.send(
            &browser,
            &Control::FileRead {
                request_id,
                worktree_id: Some(worktree_id.clone()),
                path: path.into(),
            },
        );
        cx.run_until_parked();
        let controls = connected.controls(&browser);
        assert!(
            matches!(
                &controls[0],
                Control::Error { code, request_id: Some(id), .. }
                    if code == error_code::NOT_FOUND && *id == request_id
            ),
            "{path}: {controls:?}"
        );
    }
    connected.send(&browser, &Control::Ping);
    cx.run_until_parked();
    assert_eq!(connected.controls(&browser), vec![Control::Pong]);
}

#[gpui::test]
async fn a_read_without_a_folder_is_malformed(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    connected.controls(&browser);
    connected.send(
        &browser,
        &Control::DiffRequest {
            request_id: 8,
            worktree_id: None,
        },
    );
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[0],
            Control::Error { code, request_id: Some(8), .. } if code == error_code::MALFORMED
        ),
        "{controls:?}"
    );
}

#[gpui::test]
async fn a_file_request_before_hello_is_refused_and_ends_the_session(cx: &mut TestAppContext) {
    let rig = signed_in_rig(cx).await;
    let browser = Browser::new(&rig, "browser-1");
    pair(&rig, &browser, cx);
    let (_project, worktree_id) = open_project(cx).await;
    let mut connected = open_session(&rig, &browser, cx);
    connected.send(
        &browser,
        &Control::FileRead {
            request_id: 1,
            worktree_id: Some(worktree_id),
            path: "README.md".into(),
        },
    );
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(&controls[0], Control::Error { code, .. } if code == error_code::MALFORMED),
        "{controls:?}"
    );
    assert!(
        controls
            .iter()
            .all(|control| !matches!(control, Control::FileReadReply { .. })),
        "nothing is served"
    );
    assert!(browser.client.was_told_closed(connected.session_id));
}

#[gpui::test]
async fn a_session_that_has_not_proved_the_keys_is_served_nothing(cx: &mut TestAppContext) {
    let rig = signed_in_rig(cx).await;
    let browser = Browser::new(&rig, "browser-1");
    pair(&rig, &browser, cx);
    let (_project, _worktree_id) = open_project(cx).await;
    // The handshake is answered but no frame under its keys has arrived, so
    // the host has nothing to act on and the session is not counted.
    let mut unproven = open_session(&rig, &browser, cx);
    cx.run_until_parked();
    assert!(rig.host.read_with(cx, |host, _| host.sessions().is_empty()));
    assert!(unproven.receive(&browser).is_empty());
}

#[gpui::test]
async fn refusals_wait_their_turn_when_the_relay_is_full_and_the_session_lives(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted_on_a_narrow_relay(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);

    rig.relay.pause_delivery();
    let asked: Vec<u32> = (10..30).collect();
    for request_id in &asked {
        connected.send(
            &browser,
            &read_request(*request_id, &worktree_id, "../nope"),
        );
        cx.run_until_parked();
    }
    assert_eq!(
        rig.host.read_with(cx, |host, _| host.sessions().len()),
        1,
        "a relay with no room is not a reason to drop the device"
    );

    rig.relay.resume_delivery();
    let mut answered = Vec::new();
    for _ in 0..200 {
        cx.background_executor
            .timer(Duration::from_millis(10))
            .await;
        cx.run_until_parked();
        for control in connected.controls(&browser) {
            if let Control::Error {
                request_id: Some(id),
                code,
                ..
            } = control
            {
                assert_eq!(code, error_code::NOT_FOUND);
                answered.push(id);
            }
        }
        if answered.len() == asked.len() {
            break;
        }
    }
    assert_eq!(answered, asked, "every refusal arrives, in order");
    assert!(!browser.client.was_told_closed(connected.session_id));
}

#[gpui::test]
async fn requests_that_never_finish_are_cut_off_and_free_their_places(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), json!({ ".git": {}, "a.txt": "a" }))
        .await;
    fs.with_git_state(Path::new(path!("/work/.git")), false, |state| {
        state.simulated_scoped_diff_hangs = true;
    })
    .expect("a repository");
    let project = Project::test(fs, [Path::new(path!("/work"))], cx).await;
    cx.run_until_parked();
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .next()
            .expect("a worktree")
            .read(cx)
            .id()
            .to_proto()
            .to_string()
    });
    connected.controls(&browser);

    for request_id in 1..=4 {
        connected.send(
            &browser,
            &Control::DiffRequest {
                request_id,
                worktree_id: Some(worktree_id.clone()),
            },
        );
        cx.run_until_parked();
    }
    assert!(
        connected.controls(&browser).is_empty(),
        "nothing answers yet"
    );

    connected.send(&browser, &read_request(5, &worktree_id, "a.txt"));
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [Control::Error { code, request_id: Some(5), .. }] if code == error_code::RATE_LIMITED
        ),
        "all four places are taken: {controls:?}"
    );

    cx.executor()
        .advance_clock(file_browse::REQUEST_DEADLINE + Duration::from_secs(1));
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    let mut cut_off: Vec<u32> = controls
        .iter()
        .filter_map(|control| match control {
            Control::Error {
                code,
                request_id: Some(id),
                ..
            } if code == error_code::INTERNAL => Some(*id),
            _ => None,
        })
        .collect();
    cut_off.sort_unstable();
    assert_eq!(cut_off, [1, 2, 3, 4], "{controls:?}");

    connected.send(&browser, &read_request(6, &worktree_id, "a.txt"));
    cx.run_until_parked();
    let frames = connected.receive(&browser);
    assert!(
        matches!(
            decode_control(&frames[0].2),
            Ok(Control::FileReadReply { request_id: 6, .. })
        ),
        "the places are free again"
    );
    assert!(!browser.client.was_told_closed(connected.session_id));
}

#[gpui::test]
async fn answers_waiting_for_a_slow_device_never_pass_the_allowance(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted_on_a_narrow_relay(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);

    // Each answer is 480,000 bytes. A request is let in only while the answers
    // waiting plus the biggest answer it could yet make fit in 8 MiB, which is
    // fourteen or fifteen of them; counting only what is already waiting would
    // let eighteen in.
    rig.relay.pause_delivery();
    for request_id in 1..=20u32 {
        connected.send(&browser, &read_request(request_id, &worktree_id, "big.txt"));
        cx.run_until_parked();
    }
    rig.relay.resume_delivery();
    let (mut served, mut refused) = (0, 0);
    for _ in 0..500 {
        cx.background_executor
            .timer(Duration::from_millis(10))
            .await;
        cx.run_until_parked();
        for control in connected.controls(&browser) {
            match control {
                Control::FileReadReply { .. } => served += 1,
                Control::Error { code, .. } if code == error_code::RATE_LIMITED => refused += 1,
                other => panic!("{other:?}"),
            }
        }
        if served + refused == 20 {
            break;
        }
    }
    assert_eq!(served + refused, 20);
    assert!(
        (13..=15).contains(&served),
        "{served} served, {refused} refused"
    );
    assert!(!browser.client.was_told_closed(connected.session_id));
}

async fn project_whose_diffs_hang(cx: &mut TestAppContext) -> (Entity<Project>, String) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), json!({ ".git": {}, "a.txt": "a" }))
        .await;
    fs.with_git_state(Path::new(path!("/work/.git")), false, |state| {
        state.simulated_scoped_diff_hangs = true;
    })
    .expect("a repository");
    let project = Project::test(fs, [Path::new(path!("/work"))], cx).await;
    cx.run_until_parked();
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .next()
            .expect("a worktree")
            .read(cx)
            .id()
            .to_proto()
            .to_string()
    });
    (project, worktree_id)
}

fn ask_for_diffs(
    browser: &Browser,
    connected: &mut Connected,
    worktree_id: &str,
    request_ids: std::ops::RangeInclusive<u32>,
    cx: &mut TestAppContext,
) {
    for request_id in request_ids {
        connected.send(
            browser,
            &Control::DiffRequest {
                request_id,
                worktree_id: Some(worktree_id.to_string()),
            },
        );
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn ending_a_session_drops_the_work_it_was_waiting_on(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, worktree_id) = project_whose_diffs_hang(cx).await;
    connected.controls(&browser);
    let first_session = connected.session_id;

    ask_for_diffs(&browser, &mut connected, &worktree_id, 1..=4, cx);
    assert_eq!(
        rig.host
            .read_with(cx, |host, _| host.file_requests_in_flight(first_session)),
        4
    );

    rig.host.update(cx, |host, cx| host.disconnect_all(cx));
    cx.run_until_parked();
    assert_eq!(
        rig.host
            .read_with(cx, |host, _| host.file_requests_in_flight(first_session)),
        0,
        "nothing is left working for a session that is gone"
    );
    connected.controls(&browser);

    // A new session starts with all four places free.
    let mut second = open_session(&rig, &browser, cx);
    second.send(&browser, &hello(1));
    cx.run_until_parked();
    second.controls(&browser);
    ask_for_diffs(&browser, &mut second, &worktree_id, 1..=4, cx);
    assert!(
        second.controls(&browser).is_empty(),
        "none of the four is refused"
    );
    assert_eq!(
        rig.host.read_with(cx, |host, _| host
            .file_requests_in_flight(second.session_id)),
        4
    );

    cx.executor()
        .advance_clock(file_browse::REQUEST_DEADLINE + Duration::from_secs(1));
    cx.run_until_parked();
    let answered: Vec<u32> = second
        .controls(&browser)
        .into_iter()
        .filter_map(|control| match control {
            Control::Error {
                code,
                request_id: Some(id),
                ..
            } if code == error_code::INTERNAL => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(answered.len(), 4);
    assert!(
        connected.receive(&browser).is_empty(),
        "nothing is sent for the session that ended"
    );
    assert_eq!(
        rig.host.read_with(cx, |host, _| host
            .file_requests_in_flight(second.session_id)),
        0
    );
}

/// The repository runs its git jobs one at a time, and what hangs in one holds
/// up every other, however long ago the request behind it stopped waiting.
#[gpui::test]
async fn diffs_nobody_waits_for_any_more_do_not_hold_up_the_other_jobs_of_the_repository(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let (project, worktree_id) = project_whose_diffs_hang(cx).await;
    connected.controls(&browser);
    ask_for_diffs(&browser, &mut connected, &worktree_id, 1..=4, cx);

    let repository = project.read_with(cx, |project, cx| {
        project
            .repositories(cx)
            .values()
            .next()
            .cloned()
            .expect("a repository")
    });
    let mut afterwards = repository.update(cx, |repository, _| {
        repository.send_job(None, |_, _| async { 7 })
    });
    cx.run_until_parked();
    assert_eq!(
        afterwards.try_recv().expect("still queued"),
        None,
        "the hanging diff holds the queue while it is wanted"
    );

    cx.executor()
        .advance_clock(file_browse::REQUEST_DEADLINE + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        afterwards.try_recv().expect("the queue ran on"),
        Some(7),
        "every diff was let go with its request"
    );
}

#[gpui::test]
async fn a_diff_still_waiting_in_the_queue_when_its_session_ends_is_never_started(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (project, worktree_id) = project_whose_diffs_hang(cx).await;
    connected.controls(&browser);
    ask_for_diffs(&browser, &mut connected, &worktree_id, 1..=4, cx);
    let repository = project.read_with(cx, |project, cx| {
        project
            .repositories(cx)
            .values()
            .next()
            .cloned()
            .expect("a repository")
    });
    let mut afterwards = repository.update(cx, |repository, _| {
        repository.send_job(None, |_, _| async { 9 })
    });

    rig.host.update(cx, |host, cx| host.disconnect_all(cx));
    cx.run_until_parked();
    assert_eq!(
        afterwards.try_recv().expect("the queue ran on"),
        Some(9),
        "ending the session freed the queue at once"
    );
}

async fn session_with_queue_filled_to(
    queued: usize,
    cx: &mut TestAppContext,
) -> (Rig, Browser, Connected, String) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);
    let session_id = connected.session_id;
    rig.host
        .update(cx, |host, _| host.queue_waiting_bytes(session_id, queued));
    (rig, browser, connected, worktree_id)
}

// The allowance for a full queue is 8 MiB, then 64 KiB more for refusals.
const QUEUE_ALLOWANCE: usize = 8 * 1024 * 1024 + 64 * 1024;

#[gpui::test]
async fn a_device_that_has_used_its_allowance_to_the_last_byte_is_ended(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected, worktree_id) =
        session_with_queue_filled_to(QUEUE_ALLOWANCE, cx).await;
    connected.send(&browser, &read_request(1, &worktree_id, "README.md"));
    cx.run_until_parked();
    assert!(browser.client.was_told_closed(connected.session_id));
}

#[gpui::test]
async fn a_device_one_byte_short_of_its_allowance_is_still_refused_politely(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected, worktree_id) =
        session_with_queue_filled_to(QUEUE_ALLOWANCE - 1, cx).await;
    connected.send(&browser, &read_request(1, &worktree_id, "README.md"));
    cx.run_until_parked();
    assert!(!browser.client.was_told_closed(connected.session_id));
    let controls = connected.controls(&browser);
    assert!(
        controls.iter().any(|control| matches!(
            control,
            Control::Error { code, request_id: Some(1), .. } if code == error_code::RATE_LIMITED
        )),
        "{controls:?}"
    );
}

#[gpui::test]
async fn host_stream_ids_wrap_to_the_start_of_the_hosts_range(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let (_project, worktree_id) = open_project(cx).await;
    connected.controls(&browser);
    let session_id = connected.session_id;
    rig.host.update(cx, |host, _| {
        host.set_next_host_stream(session_id, u32::MAX)
    });

    let mut stream_ids = Vec::new();
    for request_id in [1, 2] {
        connected.send(
            &browser,
            &read_request(request_id, &worktree_id, "README.md"),
        );
        cx.run_until_parked();
        for (_, _, payload) in connected.receive(&browser) {
            if let Ok(Control::FileReadReply { stream_id, .. }) = decode_control(&payload) {
                stream_ids.push(stream_id);
            }
        }
    }
    assert_eq!(stream_ids, [u32::MAX, HOST_STREAMS_FROM]);
}

/// Points the host's uploads at a folder of the test's own.
fn upload_into(rig: &Rig, cx: &mut TestAppContext) -> tempfile::TempDir {
    let root = tempfile::TempDir::new().expect("a temp dir");
    // The host refuses a root other users could open.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private");
    }
    let path = root.path().to_path_buf();
    rig.host.update(cx, |host, _| host.set_upload_root(path));
    root
}

fn file_upload(request_id: u32, name: &str, size: u64, stream_id: u32) -> Control {
    Control::FileUpload {
        request_id,
        name: name.to_string(),
        size,
        stream_id,
    }
}

/// Every file under `root`, one folder down, as uploads are stored.
fn uploaded_files(root: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root)
        .map(|dirs| {
            dirs.flatten()
                .flat_map(|dir| {
                    std::fs::read_dir(dir.path())
                        .into_iter()
                        .flatten()
                        .flatten()
                })
                .map(|file| file.path())
                .collect()
        })
        .unwrap_or_default()
}

#[gpui::test]
async fn an_upload_is_written_exactly_as_sent_and_answered_with_its_path(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    let content: Vec<u8> = (0..150_000u32).map(|index| (index % 251) as u8).collect();
    connected.send(
        &browser,
        &file_upload(21, "screen shot.png", content.len() as u64, 5),
    );
    for chunk in content.chunks(MAX_INNER_PAYLOAD_LEN) {
        connected.send_data(&browser, 5, chunk);
    }
    cx.run_until_parked();
    assert!(
        connected.controls(&browser).is_empty(),
        "nothing is said before the stream ends"
    );
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    let [
        Control::FileUploaded {
            request_id: 21,
            path,
        },
    ] = &controls[..]
    else {
        panic!("{controls:?}");
    };
    let path = Path::new(path);
    assert!(path.is_absolute());
    assert!(path.starts_with(root.path()), "{path:?}");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("screen-shot.png")
    );
    assert_eq!(std::fs::read(path).expect("written"), content);

    // The session carries on.
    connected.send(&browser, &Control::Ping);
    cx.run_until_parked();
    assert_eq!(connected.controls(&browser), vec![Control::Pong]);
}

#[gpui::test]
async fn an_upload_over_twenty_mebibytes_is_refused_and_what_follows_is_dropped(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(
        &browser,
        &file_upload(22, "big.bin", 20 * 1024 * 1024 + 1, 5),
    );
    connected.send_data(&browser, 5, b"already on the wire");
    connected.send_data(&browser, 5, &[]);
    connected.send(&browser, &Control::Ping);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [Control::Error { code, request_id: Some(22), .. }, Control::Pong]
                if code == error_code::TOO_LARGE
        ),
        "{controls:?}"
    );
    assert!(uploaded_files(root.path()).is_empty());
}

#[gpui::test]
async fn an_upload_shorter_than_it_said_is_malformed_and_leaves_nothing(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(&browser, &file_upload(23, "notes.txt", 10, 5));
    connected.send_data(&browser, 5, b"four");
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [Control::Error { code, request_id: Some(23), .. }] if code == error_code::MALFORMED
        ),
        "{controls:?}"
    );
    assert!(uploaded_files(root.path()).is_empty());
}

#[gpui::test]
async fn an_upload_longer_than_it_said_is_refused_once_and_the_rest_dropped(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(&browser, &file_upload(24, "notes.txt", 2, 5));
    connected.send_data(&browser, 5, b"three");
    connected.send_data(&browser, 5, b"more");
    connected.send_data(&browser, 5, &[]);
    connected.send(&browser, &Control::Ping);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [Control::Error { code, request_id: Some(24), .. }, Control::Pong]
                if code == error_code::MALFORMED
        ),
        "{controls:?}"
    );
    assert!(uploaded_files(root.path()).is_empty());
}

#[gpui::test]
async fn an_upload_on_a_stream_already_in_use_is_refused(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let _root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(&browser, &file_upload(25, "a.txt", 2, 5));
    connected.send(&browser, &file_upload(26, "b.txt", 2, 5));
    connected.send_data(&browser, 5, b"ok");
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [
                Control::Error { code, request_id: Some(26), .. },
                Control::FileUploaded { request_id: 25, .. },
            ] if code == error_code::MALFORMED
        ),
        "{controls:?}"
    );
}

#[gpui::test]
async fn a_session_that_ends_mid_upload_takes_the_partial_file_with_it(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(&browser, &file_upload(27, "half.bin", 1000, 5));
    connected.send_data(&browser, 5, &[7; 400]);
    cx.run_until_parked();
    assert_eq!(uploaded_files(root.path()).len(), 1, "it is being written");

    browser.client.close(connected.session_id);
    cx.run_until_parked();
    assert!(uploaded_files(root.path()).is_empty());
    assert_eq!(
        std::fs::read_dir(root.path())
            .expect("the root stays")
            .count(),
        0,
        "its folder went too"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn a_new_upload_sweeps_folders_older_than_a_day(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);
    let old = old_upload_folder(root.path());

    connected.send(&browser, &file_upload(28, "new.txt", 1, 5));
    connected.send_data(&browser, 5, b"n");
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();

    assert!(!old.exists(), "the old folder is swept");
    let files = uploaded_files(root.path());
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(std::fs::read(&files[0]).expect("written"), b"n");
}

#[gpui::test]
async fn an_upload_that_goes_quiet_for_a_minute_is_refused_and_removed(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);

    connected.send(&browser, &file_upload(29, "slow.bin", 1000, 5));
    connected.send_data(&browser, 5, &[1; 100]);
    cx.run_until_parked();
    assert_eq!(uploaded_files(root.path()).len(), 1);

    cx.executor().advance_clock(Duration::from_secs(70));
    cx.run_until_parked();
    let controls = connected.controls(&browser);
    assert!(
        controls.iter().any(|control| matches!(
            control,
            Control::Error { code, request_id: Some(29), .. } if code == error_code::INTERNAL
        )),
        "{controls:?}"
    );
    assert!(uploaded_files(root.path()).is_empty());

    // What still comes is dropped without another word.
    connected.send_data(&browser, 5, &[1; 100]);
    connected.send_data(&browser, 5, &[]);
    connected.send(&browser, &Control::Ping);
    cx.run_until_parked();
    assert_eq!(connected.controls(&browser), vec![Control::Pong]);
}

/// An upload folder whose folder and file are both dated more than a day
/// back, as a sweep would remove.
#[cfg(unix)]
fn old_upload_folder(parent: &Path) -> std::path::PathBuf {
    let old = parent.join("0123456789abcdef");
    std::fs::create_dir(&old).expect("made");
    std::fs::write(old.join("old.txt"), b"old").expect("written");
    let a_day_back = std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60);
    for path in [old.join("old.txt"), old.clone()] {
        std::fs::File::open(&path)
            .expect("opens")
            .set_modified(a_day_back)
            .expect("dated");
    }
    old
}

#[cfg(unix)]
#[gpui::test]
async fn a_refused_upload_sweeps_nothing(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let root = upload_into(&rig, cx);
    connected.controls(&browser);
    let old = old_upload_folder(root.path());

    connected.send(&browser, &file_upload(30, "  ", 1, 5));
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();
    assert!(old.exists(), "a refused request does no work");
}

#[cfg(unix)]
#[gpui::test]
async fn a_root_that_is_a_link_is_refused_and_not_swept_through(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let parent = tempfile::TempDir::new().expect("a temp dir");
    let elsewhere = parent.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("made");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700))
            .expect("private");
    }
    let old = old_upload_folder(&elsewhere);
    let root = parent.path().join("zode-uploads-test");
    std::os::unix::fs::symlink(&elsewhere, &root).expect("linked");
    rig.host.update(cx, |host, _| host.set_upload_root(root));
    connected.controls(&browser);

    connected.send(&browser, &file_upload(31, "a.txt", 1, 5));
    connected.send_data(&browser, 5, b"a");
    connected.send_data(&browser, 5, &[]);
    cx.run_until_parked();

    let controls = connected.controls(&browser);
    assert!(
        matches!(
            &controls[..],
            [Control::Error { code, request_id: Some(31), .. }] if code == error_code::INTERNAL
        ),
        "{controls:?}"
    );
    assert!(old.exists(), "nothing behind the link is removed");
}
