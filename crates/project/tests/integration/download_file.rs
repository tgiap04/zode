use std::path::{Path, PathBuf};

use fs::FakeFs;
use futures::FutureExt as _;
use gpui::{Entity, Task, TestAppContext};
use project::{DownloadTooLarge, Project, TestFileSend, WorktreeId};
use util::rel_path::rel_path;

async fn project_sent(
    announced: u64,
    chunks: &[&[u8]],
    answers: bool,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, Entity<()>) {
    let send = TestFileSend {
        announced,
        chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
        answers,
    };
    let fs = FakeFs::new(cx.executor());
    Project::test_remote_sending_file(fs, send, cx, server_cx).await
}

fn download(
    project: &Entity<Project>,
    destination: &Path,
    max_bytes: Option<u64>,
    cx: &mut TestAppContext,
) -> Task<anyhow::Result<()>> {
    let destination = PathBuf::from(destination);
    project.update(cx, |project, cx| {
        let worktree_id = WorktreeId::from_usize(1);
        let path = rel_path("doc.pdf").into();
        match max_bytes {
            Some(max_bytes) => {
                project.download_file_up_to(worktree_id, path, destination, max_bytes, cx)
            }
            None => project.download_file(worktree_id, path, destination, cx),
        }
    })
}

fn under_way(project: &Entity<Project>, cx: &mut TestAppContext) -> usize {
    project.read_with(cx, |project, _| project.downloads_under_way())
}

fn refused_at(ended: Option<anyhow::Result<()>>) -> Option<u64> {
    let error = ended
        .expect("the download has ended")
        .expect_err("the download is refused");
    error
        .downcast_ref::<DownloadTooLarge>()
        .map(|too_large| too_large.size)
}

#[gpui::test]
async fn a_file_announced_over_the_limit_is_refused_before_it_is_sent(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, _server) = project_sent(11, &[], false, cx, server_cx).await;
    let folder = tempfile::tempdir().expect("a folder");
    let destination = folder.path().join("copy");

    let downloading = download(&project, &destination, Some(10), cx);
    cx.run_until_parked();

    assert_eq!(refused_at(downloading.now_or_never()), Some(11));
    assert_eq!(under_way(&project, cx), 0);
    assert!(!destination.exists());
}

#[gpui::test]
async fn a_file_that_sends_more_than_the_limit_is_refused_when_it_passes_it(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    for answers in [false, true] {
        let chunks: &[&[u8]] = &[b"abc", &[b'x'; 20], b"more"];
        let (project, _server) = project_sent(14, chunks, answers, cx, server_cx).await;
        let folder = tempfile::tempdir().expect("a folder");
        let destination = folder.path().join("copy");

        let downloading = download(&project, &destination, Some(14), cx);
        cx.run_until_parked();

        assert_eq!(
            refused_at(downloading.now_or_never()),
            Some(23),
            "{answers}"
        );
        assert_eq!(under_way(&project, cx), 0);
        assert!(!destination.exists());
    }
}

#[gpui::test]
async fn a_file_exactly_at_the_limit_is_copied(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    for (content, chunks) in [
        (&b"0123456789"[..], &[&b"012345"[..], b"6789"][..]),
        (b"", &[]),
    ] {
        let limit = content.len() as u64;
        let (project, _server) = project_sent(limit, chunks, true, cx, server_cx).await;
        let folder = tempfile::tempdir().expect("a folder");
        let destination = folder.path().join("copy");

        let downloading = download(&project, &destination, Some(limit), cx);
        cx.run_until_parked();

        let ended = downloading.now_or_never();
        assert!(matches!(ended, Some(Ok(()))), "{ended:?}");
        assert_eq!(std::fs::read(&destination).expect("the copy"), content);
        assert_eq!(under_way(&project, cx), 0);
    }
}

#[gpui::test]
async fn a_file_sent_short_does_not_leave_a_limited_download_waiting_for_good(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, _server) = project_sent(8, &[b"abc"], true, cx, server_cx).await;
    let folder = tempfile::tempdir().expect("a folder");
    let destination = folder.path().join("copy");

    let downloading = download(&project, &destination, Some(10), cx);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();

    let ended = downloading.now_or_never();
    assert!(matches!(ended, Some(Ok(()))), "{ended:?}");
    assert!(!destination.exists());
}

#[gpui::test]
async fn a_download_without_a_limit_ends_when_answered_and_takes_what_is_sent(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let chunks: &[&[u8]] = &[b"abc", &[b'x'; 20]];
    let (project, _server) = project_sent(4, chunks, true, cx, server_cx).await;
    let folder = tempfile::tempdir().expect("a folder");
    let destination = folder.path().join("copy");

    let downloading = download(&project, &destination, None, cx);
    cx.run_until_parked();

    let ended = downloading.now_or_never();
    assert!(matches!(ended, Some(Ok(()))), "{ended:?}");
    assert_eq!(std::fs::read(&destination).expect("the copy").len(), 23);

    let (project, _server) = project_sent(100, &[b"abc"], true, cx, server_cx).await;
    let destination = folder.path().join("short");
    let downloading = download(&project, &destination, None, cx);
    cx.run_until_parked();

    let ended = downloading.now_or_never();
    assert!(matches!(ended, Some(Ok(()))), "{ended:?}");
    assert!(!destination.exists());
}
