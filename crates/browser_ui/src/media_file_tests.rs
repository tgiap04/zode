use crate::{
    BrowserView,
    browser_item::{REMOTE_COPY_URL, persistence::BrowserTabsDb},
    browser_view_tests::{init_test, set_unload_minutes},
    media_file::{
        Arriving, CANNOT_SHOW_FILE, CopiesFolderForTest, MAX_REMOTE_FILE_BYTES, MediaFile,
        MediaKind, Opened, PageFiles, RemoteCopies, RemoteCopy, check_remote_size, copies_folder,
        copy_name, copy_to_temporary_folder, delete_old_copies_in, delete_old_copies_of, file_url,
        local_media, may_download, may_download_named, may_navigate, media_kind, open_remote,
    },
    page_view::{PageEvent, PageEvents},
};
use editor::Editor;
use fs::FakeFs;
use futures::FutureExt as _;
use gpui::{
    App, AppContext as _, AsyncApp, Entity, EntityId, Task, TestAppContext, VisualTestContext,
};
use project::{Project, ProjectItem as _, ProjectPath, TestFileSend};
use serde_json::json;
use std::{
    cell::RefCell,
    future::pending,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use util::{path, rel_path::rel_path};
use workspace::{
    MultiWorkspace, Workspace,
    item::{ProjectItem as _, SerializableItem as _},
};
use zode_actions::browser::ToggleBrowser;

#[test]
fn each_extension_has_its_kind_whatever_its_case() {
    let kinds = [
        (MediaKind::Pdf, &["pdf"][..]),
        (
            MediaKind::Audio,
            &["mp3", "wav", "m4a", "aac", "ogg", "oga", "flac", "opus"][..],
        ),
        (MediaKind::Video, &["mp4", "m4v", "mov", "webm"][..]),
    ];
    for (kind, extensions) in kinds {
        for extension in extensions {
            for name in [
                format!("a.{extension}"),
                format!("dir/A.{}", extension.to_uppercase()),
            ] {
                assert_eq!(media_kind(Path::new(&name)), Some(kind), "{name}");
            }
        }
    }
}

#[test]
fn other_files_have_no_kind() {
    for name in [
        "notes.txt",
        "photo.png",
        "icon.svg",
        "README",
        "pdf",
        ".mp3",
        "a.mp3.txt",
        "a.pdfx",
    ] {
        assert_eq!(media_kind(Path::new(name)), None, "{name}");
    }
}

#[test]
fn a_file_address_names_the_same_file_again() {
    for path in [
        path!("/root/a b#c%.pdf"),
        path!("/root/tài liệu?.pdf"),
        path!("/root/%41.mp4"),
    ] {
        let url = file_url(Path::new(path)).expect("an absolute path has an address");
        assert!(!url.contains(' ') && !url.contains('#'), "{url}");
        let (named, _) = local_media(&url).expect("it names a media file");
        assert_eq!(named, PathBuf::from(path), "{url}");
    }
    assert_eq!(local_media("https://a.test/a.pdf"), None);
    assert_eq!(local_media("file:///tmp/index.html"), None);
}

#[test]
fn a_remote_file_over_the_limit_is_refused() {
    assert!(check_remote_size("a.mp4", 0).is_ok());
    assert!(check_remote_size("a.mp4", MAX_REMOTE_FILE_BYTES).is_ok());
    let error = check_remote_size("a.mp4", MAX_REMOTE_FILE_BYTES + 1)
        .expect_err("one byte over is over")
        .to_string();
    assert!(
        error.contains("a.mp4") && error.contains("100 MiB"),
        "{error}"
    );
}

#[test]
fn a_copy_is_named_by_its_kind_alone() {
    let long = format!("{}.mp4", "n".repeat(400));
    for (name, expected) in [
        (r"..\..\start:up.pdf", "copy.pdf"),
        ("CON.PDF", "copy.pdf"),
        ("a\u{1}b.Mp3", "copy.mp3"),
        (long.as_str(), "copy.mp4"),
    ] {
        assert_eq!(copy_name(name), expected, "{name:?}");
    }
}

#[test]
fn an_address_has_nothing_webkit_would_encode_again() {
    let url = file_url(Path::new(path!("/root/x[1]^|.pdf"))).expect("an address");
    assert!(!url.contains(['[', ']', '^', '|']), "{url}");
    let (named, _) = local_media(&url).expect("it names a media file");
    assert_eq!(named, PathBuf::from(path!("/root/x[1]^|.pdf")));
}

#[test]
fn copies_are_kept_where_the_browser_can_read_them() {
    assert_eq!(copies_folder(None), paths::temp_dir().join("remote-media"));
    let snap = copies_folder(Some(Path::new("/snap/bin/chromium")));
    let own = util::paths::home_dir().join("snap/chromium/common");
    assert!(
        snap.starts_with(&own),
        "a snap sees only {own:?}, not {snap:?}"
    );
    assert!(snap.ends_with("remote-media"), "{snap:?}");
}

#[test]
fn old_copies_are_swept_and_recent_ones_kept() {
    let folder = tempfile::tempdir().expect("a folder");
    let copy = folder.path().join("zode-media-abc");
    let other = folder.path().join("something-else");
    for directory in [&copy, &other] {
        std::fs::create_dir(directory).expect("a folder inside");
        std::fs::write(directory.join("copy.pdf"), b"x").expect("a file inside");
    }

    delete_old_copies_in(folder.path(), Duration::from_secs(3600)).expect("a sweep");
    assert!(copy.exists(), "a recent copy may be another window's");
    std::thread::sleep(Duration::from_millis(20));
    delete_old_copies_in(folder.path(), Duration::from_millis(1)).expect("a sweep");
    assert!(!copy.exists(), "{copy:?} is left behind");
    assert!(other.exists(), "only copies are swept");

    delete_old_copies_in(&folder.path().join("missing"), Duration::ZERO)
        .expect("nothing has been copied yet");
}

async fn workspace_with_files(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            ".git": {},
            ".gitignore": "build\n",
            "build": { "manual.pdf": "" },
            "doc.pdf": "",
            "song.mp3": "",
            "notes.txt": "hello",
            "folder.pdf": { "inside.txt": "" },
        }),
    )
    .await;
    for (link, target) in [
        (path!("/root/link.pdf"), path!("/root/doc.pdf")),
        (path!("/root/blob.pdf"), path!("/root/notes.txt")),
    ] {
        fs.insert_symlink(link, PathBuf::from(target)).await;
    }
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    (workspace, cx)
}

fn project_path(
    workspace: &Entity<Workspace>,
    path: &str,
    cx: &mut VisualTestContext,
) -> ProjectPath {
    let worktree_id = workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .worktrees(cx)
            .next()
            .expect("the project has a folder")
            .read(cx)
            .id()
    });
    ProjectPath {
        worktree_id,
        path: rel_path(path).into(),
    }
}

async fn open(workspace: &Entity<Workspace>, path: &str, cx: &mut VisualTestContext) {
    let path = project_path(workspace, path, cx);
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        })
        .await
        .expect("the file opens");
    cx.run_until_parked();
}

fn browser_tabs(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<BrowserView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<BrowserView>(cx).collect()
    })
}

fn active_browser_tab(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<BrowserView> {
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_item_as::<BrowserView>(cx)
        })
        .expect("a browser tab is active")
}

fn expected_url(path: &str) -> String {
    gpui::http_client::Url::from_file_path(path)
        .expect("an absolute path")
        .to_string()
}

#[gpui::test]
async fn a_pdf_opens_in_a_browser_tab_that_belongs_to_it(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "doc.pdf", cx).await;

    let url = expected_url(path!("/root/doc.pdf"));
    assert_eq!(log.borrow().created, vec![url]);
    let expected = project_path(&workspace, "doc.pdf", cx);
    workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).expect("a tab is active");
        assert_eq!(item.project_path(cx), Some(expected));
        assert_eq!(item.project_entry_ids(cx).len(), 1);
        assert_eq!(item.tab_content_text(0, cx).as_ref(), "doc.pdf");
        let tooltip = item.tab_tooltip_text(cx).expect("a tooltip");
        assert!(
            tooltip.ends_with("doc.pdf") && !tooltip.contains("file://"),
            "{tooltip}"
        );
    });
}

#[gpui::test]
async fn opening_the_same_file_again_keeps_one_tab(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "doc.pdf", cx).await;
    open(&workspace, "notes.txt", cx).await;
    open(&workspace, "doc.pdf", cx).await;

    assert_eq!(browser_tabs(&workspace, cx).len(), 1);
    active_browser_tab(&workspace, cx);
}

#[gpui::test]
async fn a_text_file_still_opens_in_the_editor(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "notes.txt", cx).await;

    let editor = workspace.read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx));
    assert!(editor.is_some());
    assert!(browser_tabs(&workspace, cx).is_empty());
}

#[gpui::test]
async fn a_file_in_a_folder_not_yet_read_opens_too(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "build/manual.pdf", cx).await;

    assert_eq!(
        log.borrow().created,
        vec![expected_url(path!("/root/build/manual.pdf"))]
    );
}

#[gpui::test]
async fn without_a_browser_or_a_file_nothing_is_claimed(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let claims = |path: &str, cx: &mut VisualTestContext| {
        let path = project_path(&workspace, path, cx);
        cx.update(|_, cx| MediaFile::try_open(&project, &path, cx).is_some())
    };

    assert!(claims("doc.pdf", cx));
    assert!(!claims("folder.pdf", cx), "a folder is not a file");
    assert!(!claims("notes.txt", cx));
    cx.update(|_, cx| crate::mark_available(false, cx));
    assert!(!claims("doc.pdf", cx));
}

#[gpui::test]
async fn a_tab_that_goes_elsewhere_is_no_longer_the_files(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "doc.pdf", cx).await;
    let view = active_browser_tab(&workspace, cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).expect("a tab is active");
        assert_eq!(item.project_path(cx), None);
        assert_eq!(item.tab_content_text(0, cx).as_ref(), "a.test");
    });
    open(&workspace, "doc.pdf", cx).await;
    assert_eq!(browser_tabs(&workspace, cx).len(), 2);
}

#[gpui::test]
async fn a_page_reporting_the_way_out_and_back_is_followed(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "doc.pdf", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let report = |url: String, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.handle_page_event(PageEvent::UrlChanged(url), window, cx)
        });
    };
    let url = expected_url(path!("/root/doc.pdf"));

    report("https://a.test/".into(), cx);
    assert!(view.read_with(cx, |view, cx| view.shown_file(cx).is_none()));
    report(expected_url(path!("/root/other.pdf")), cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.url().to_string()),
        "https://a.test/",
        "a page cannot say it is at another local file"
    );
    report(url, cx);
    assert!(view.read_with(cx, |view, cx| view.shown_file(cx).is_some()));
}

#[gpui::test]
async fn a_song_does_not_stay_loading(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let song = active_browser_tab(&workspace, cx);
    open(&workspace, "doc.pdf", cx).await;
    let document = active_browser_tab(&workspace, cx);

    // WebKit ends the load of audio and video without ever saying it finished.
    for (view, loading) in [(song, false), (document, true)] {
        view.update_in(cx, |view, window, cx| {
            view.handle_page_event(PageEvent::LoadStarted, window, cx)
        });
        assert_eq!(view.read_with(cx, |view, _| view.loading), loading);
    }
}

#[gpui::test]
async fn showing_the_browser_does_not_pick_a_file_tab(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "notes.txt", cx).await;
    open(&workspace, "doc.pdf", cx).await;

    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleBrowser), cx));
    cx.run_until_parked();

    let active = active_browser_tab(&workspace, cx);
    assert_eq!(
        active.read_with(cx, |view, _| view.url().to_string()),
        "about:blank"
    );
    assert_eq!(browser_tabs(&workspace, cx).len(), 2);
}

/// Stands in for the remote server: writes `content` some time after the
/// request was answered, as the real download does.
fn late_download(
    content: &'static [u8],
    written_to: Rc<RefCell<Option<PathBuf>>>,
) -> impl FnOnce(PathBuf, &mut AsyncApp) -> Task<anyhow::Result<()>> {
    move |destination, cx| {
        written_to.replace(Some(destination.clone()));
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            executor.timer(Duration::from_millis(200)).await;
            // A copy given up on has had its folder removed by now.
            if destination.parent().is_some_and(Path::exists) {
                std::fs::write(destination, content).expect("the copy is written");
            }
        })
        .detach();
        Task::ready(Ok(()))
    }
}

#[gpui::test]
async fn a_remote_copy_is_shown_only_once_it_is_whole(cx: &mut TestAppContext) {
    let written_to = Rc::new(RefCell::new(None));
    let download = late_download(b"12345", written_to.clone());
    let parent = tempfile::tempdir().expect("a folder for copies");
    let into = parent.path().join("remote-media");
    let copying = cx.spawn({
        let into = into.clone();
        async move |mut cx| {
            copy_to_temporary_folder(into, "report.pdf", 5, download, pending(), &mut cx).await
        }
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    let (folder, file) = copying.await.expect("the copy arrives");

    assert_eq!(std::fs::read(&file).expect("the copy is there"), b"12345");
    assert!(file.starts_with(folder.path()));
    assert_eq!(folder.path().parent(), Some(into.as_path()));
    assert_eq!(
        file.file_name().and_then(|name| name.to_str()),
        Some("copy.pdf")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(folder.path())
            .expect("the folder is there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "only its owner reads the folder");
    }
}

#[gpui::test]
async fn a_copy_that_fails_or_never_arrives_leaves_nothing(cx: &mut TestAppContext) {
    for (download_fails, content) in [(true, &b""[..]), (false, &b"123"[..])] {
        let written_to = Rc::new(RefCell::new(None));
        let late = late_download(content, written_to.clone());
        let download = move |destination: PathBuf, cx: &mut AsyncApp| {
            let answer = late(destination, cx);
            if download_fails {
                Task::ready(Err(anyhow::anyhow!("the connection was lost")))
            } else {
                answer
            }
        };
        let parent = tempfile::tempdir().expect("a folder for copies");
        let into = parent.path().to_path_buf();
        let copying = cx.spawn(async move |mut cx| {
            copy_to_temporary_folder(into, "a.pdf", 5, download, pending(), &mut cx).await
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(120));

        let error = copying.await.expect_err("no whole copy");
        assert!(
            download_fails || format!("{error:#}").contains("could not be written"),
            "a copy that cannot be written is named as a cause: {error:#}"
        );
        cx.run_until_parked();
        let file = written_to
            .borrow()
            .clone()
            .expect("a download was asked for");
        let folder = file.parent().expect("the copy has a folder");
        assert!(!folder.exists(), "{folder:?} is left behind");
    }
}

/// A tab over a copy of a remote file, and the folder of that copy.
fn tab_over_a_copy(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (Entity<BrowserView>, PathBuf) {
    let project_path = project_path(workspace, "doc.pdf", cx);
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let folder = tempfile::tempdir().expect("a folder for the copy");
    let folder_path = folder.path().to_path_buf();
    let copy = folder_path.join("doc.pdf");
    std::fs::write(&copy, b"copy").expect("the copy is written");
    let url = file_url(&copy).expect("the copy has an address");
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let opened = Opened {
            project: project.downgrade(),
            project_path,
            source_path: PathBuf::from("/remote/doc.pdf"),
            file_name: "doc.pdf".into(),
        };
        let file = cx.new(|cx| MediaFile::new(opened, url, Some(folder), cx));
        let view = cx.new(|cx| BrowserView::for_project_item(project, None, file, window, cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    });
    cx.run_until_parked();
    (view, folder_path)
}

#[gpui::test]
async fn a_copy_of_a_remote_file_is_not_restored(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let (view, _folder) = tab_over_a_copy(&workspace, cx);
    let saved = |cx: &mut VisualTestContext| view.read_with(cx, |view, cx| view.url_to_save(cx));

    assert_eq!(saved(cx), REMOTE_COPY_URL);
    assert!(!crate::browser_url::is_restorable_url(&saved(cx)));

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(saved(cx), "https://a.test/", "an ordinary tab again");
}

#[gpui::test]
async fn the_copy_lasts_as_long_as_its_tab(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let (view, folder) = tab_over_a_copy(&workspace, cx);
    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    cx.run_until_parked();
    assert!(folder.exists(), "going back would show it again");

    let weak_view = view.downgrade();
    let item_id = view.entity_id();
    drop(view);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.active_pane().update(cx, |pane, cx| {
            pane.remove_item(item_id, false, false, window, cx)
        })
    });
    cx.run_until_parked();
    // The queue of tabs to save holds on to one until it is saved.
    cx.executor()
        .advance_clock(workspace::SERIALIZATION_THROTTLE_TIME * 2);
    cx.run_until_parked();

    weak_view.assert_released();
    assert!(!folder.exists(), "{folder:?} is left behind");
}

#[gpui::test]
async fn a_link_to_a_file_shows_the_file_it_points_to(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "link.pdf", cx).await;

    // A web view downloads a link to a file rather than show it.
    assert_eq!(
        log.borrow().created,
        vec![expected_url(path!("/root/doc.pdf"))]
    );
    let expected = project_path(&workspace, "link.pdf", cx);
    workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).expect("a tab is active");
        assert_eq!(item.project_path(cx), Some(expected));
        assert_eq!(item.tab_content_text(0, cx).as_ref(), "link.pdf");
        let tooltip = item.tab_tooltip_text(cx).expect("a tooltip");
        assert!(tooltip.ends_with("link.pdf"), "{tooltip}");
    });
}

#[gpui::test]
async fn a_link_to_a_file_of_no_known_kind_is_not_given_to_the_web_view(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;

    open(&workspace, "blob.pdf", cx).await;

    assert_eq!(log.borrow().created, Vec::<String>::new());
    assert!(browser_tabs(&workspace, cx).is_empty());
}

#[gpui::test]
async fn a_page_left_from_a_previewed_file_tab_is_kept(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let preview = async |path: &str, cx: &mut VisualTestContext| {
        let path = project_path(&workspace, path, cx);
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path_preview(path, None, true, true, true, window, cx)
            })
            .await
            .expect("the file opens");
        cx.run_until_parked();
    };
    preview("doc.pdf", cx).await;
    let view = active_browser_tab(&workspace, cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    cx.run_until_parked();
    preview("song.mp3", cx).await;

    let tabs = browser_tabs(&workspace, cx);
    assert!(
        tabs.iter().any(|tab| tab.entity_id() == view.entity_id()),
        "the next preview closed the page"
    );
    assert_eq!(tabs.len(), 2);
}

#[gpui::test]
async fn a_song_in_a_hidden_tab_keeps_its_page(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    set_unload_minutes(cx, 10);
    open(&workspace, "song.mp3", cx).await;
    let song = active_browser_tab(&workspace, cx);
    open(&workspace, "doc.pdf", cx).await;
    let document = active_browser_tab(&workspace, cx);
    open(&workspace, "notes.txt", cx).await;

    cx.executor().advance_clock(Duration::from_secs(11 * 60));
    cx.run_until_parked();

    assert!(song.read_with(cx, |view, _| view.has_live_page()));
    assert!(!document.read_with(cx, |view, _| view.has_live_page()));
}

#[gpui::test]
async fn a_copy_is_still_a_copy_once_deleted(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let (view, folder) = tab_over_a_copy(&workspace, cx);
    let file = view.read_with(cx, |view, _| view.media_file.clone().expect("a file tab"));

    // As quitting does, after which the tabs may be saved once more.
    file.update(cx, |file, cx| file.delete_copy(cx)).await;

    assert!(!folder.exists());
    assert_eq!(
        view.read_with(cx, |view, cx| view.url_to_save(cx)),
        REMOTE_COPY_URL
    );
}

#[gpui::test]
async fn a_remote_file_over_the_limit_is_never_copied(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());

    // A project that is not remote refuses any download, so an error of
    // another kind shows that none was asked for.
    for (size, expected) in [
        (Some(MAX_REMOTE_FILE_BYTES + 1), "100 MiB"),
        (None, "is not known"),
    ] {
        let path = project_path(&workspace, "doc.pdf", cx);
        let opened = Opened {
            project: project.downgrade(),
            project_path: path,
            source_path: PathBuf::from("/remote/doc.pdf"),
            file_name: "doc.pdf".into(),
        };
        let error = cx
            .update(|_, cx| open_remote(opened, size, cx))
            .await
            .expect_err("refused");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
}

#[gpui::test]
async fn a_saved_copy_of_a_remote_file_does_not_come_back(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let (workspace, cx) = workspace_with_files(cx).await;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let workspaces = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
    let tabs = cx.update(|_, cx| BrowserTabsDb::global(cx));
    let workspace_id = workspaces.next_id().await.expect("workspace row inserts");
    tabs.save_tab(1, workspace_id, REMOTE_COPY_URL.into(), 1.0, None)
        .await
        .expect("tab saves");
    tabs.save_tab(2, workspace_id, "https://a.test/".into(), 1.0, None)
        .await
        .expect("tab saves");
    let restore = |item_id, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            BrowserView::deserialize(
                project.clone(),
                workspace.downgrade(),
                workspace_id,
                item_id,
                window,
                cx,
            )
        })
    };

    assert!(restore(1, cx).await.is_err(), "it came back");
    let other = restore(2, cx).await.expect("an ordinary tab");
    assert_eq!(
        other.read_with(cx, |view, _| view.url().to_string()),
        "https://a.test/"
    );
}

#[gpui::test]
async fn a_copy_under_way_does_not_keep_its_project(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "doc.pdf": "" }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    cx.run_until_parked();
    let worktree_id = project.read_with(cx, |project, cx| {
        let worktree = project.worktrees(cx).next().expect("a worktree");
        worktree.read(cx).id()
    });
    let opened = Opened {
        project: project.downgrade(),
        project_path: ProjectPath {
            worktree_id,
            path: util::rel_path::rel_path("doc.pdf").into(),
        },
        source_path: PathBuf::from("/remote/doc.pdf"),
        file_name: "doc.pdf".into(),
    };
    let copying = cx.update(|cx| open_remote(opened, Some(10), cx));
    let weak_project = project.downgrade();

    drop(project);
    cx.update(|_| {});

    weak_project.assert_released();
    let error = copying.await.expect_err("nothing to copy from");
    assert!(format!("{error:#}").contains("was closed"), "{error:#}");
}

/// A project with one file that a copy can be asked of, and that file.
async fn project_with_a_pdf(cx: &mut TestAppContext) -> (Entity<Project>, ProjectPath) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "doc.pdf": "" }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    cx.run_until_parked();
    let worktree_id = project.read_with(cx, |project, cx| {
        let worktree = project.worktrees(cx).next().expect("a worktree");
        worktree.read(cx).id()
    });
    let project_path = ProjectPath {
        worktree_id,
        path: rel_path("doc.pdf").into(),
    };
    (project, project_path)
}

fn remote_pdf(project: &Entity<Project>, project_path: &ProjectPath) -> Opened {
    Opened {
        project: project.downgrade(),
        project_path: project_path.clone(),
        source_path: PathBuf::from("/remote/doc.pdf"),
        file_name: "doc.pdf".into(),
    }
}

fn copy_on_its_way(key: &(EntityId, ProjectPath), cx: &mut App) -> Option<Arriving> {
    match cx.default_global::<RemoteCopies>().0.get(key) {
        Some(RemoteCopy::Arriving(arriving)) => Some(arriving.clone()),
        _ => None,
    }
}

#[gpui::test]
async fn a_file_already_on_its_way_is_not_copied_again(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (project, project_path) = project_with_a_pdf(cx).await;
    let key = (project.entity_id(), project_path.clone());

    let first = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    let on_its_way = cx
        .update(|cx| copy_on_its_way(&key, cx))
        .expect("a copy on its way");
    let second = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    assert!(
        cx.update(|cx| copy_on_its_way(&key, cx))
            .is_some_and(|still| still.ptr_eq(&on_its_way)),
        "asking again started a copy of its own"
    );

    // With nothing to copy from, both are told so, and nothing is remembered.
    drop(project);
    cx.update(|_| {});
    for copying in [first, second] {
        let error = copying.await.expect_err("nothing to copy from");
        assert!(format!("{error:#}").contains("was closed"), "{error:#}");
    }
    assert!(cx.update(|cx| cx.default_global::<RemoteCopies>().0.is_empty()));
}

#[gpui::test]
async fn a_file_already_shown_is_not_copied_again(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (project, project_path) = project_with_a_pdf(cx).await;
    let folder = tempfile::tempdir().expect("a folder for the copy");
    let file = cx.new(|cx| {
        let opened = remote_pdf(&project, &project_path);
        MediaFile::new(opened, "file:///copies/copy.pdf".into(), Some(folder), cx)
    });
    cx.update(|cx| {
        let key = (project.entity_id(), project_path.clone());
        cx.default_global::<RemoteCopies>()
            .0
            .insert(key, RemoteCopy::Arrived(file.downgrade()));
    });

    // Its size is not asked: nothing is copied.
    let again = cx
        .update(|cx| open_remote(remote_pdf(&project, &project_path), None, cx))
        .await
        .expect("the copy that is shown");
    assert_eq!(again, file);

    // Once nothing shows it the copy is gone, and it has to be copied anew.
    drop((again, file));
    cx.run_until_parked();
    let error = cx
        .update(|cx| open_remote(remote_pdf(&project, &project_path), None, cx))
        .await
        .expect_err("a copy that is gone is not handed out");
    assert!(format!("{error:#}").contains("is not known"), "{error:#}");
}

#[gpui::test]
async fn quitting_deletes_a_copy_that_is_still_on_its_way(cx: &mut TestAppContext) {
    let written_to = Rc::new(RefCell::new(None));
    let download = {
        let written_to = written_to.clone();
        move |destination: PathBuf, _: &mut AsyncApp| {
            written_to.replace(Some(destination));
            Task::ready(Ok(()))
        }
    };
    let parent = tempfile::tempdir().expect("a folder for copies");
    let into = parent.path().to_path_buf();
    let copying = cx.spawn(async move |mut cx| {
        copy_to_temporary_folder(into, "a.pdf", 5, download, pending(), &mut cx).await
    });
    cx.run_until_parked();
    let file = written_to
        .borrow()
        .clone()
        .expect("a download was asked for");
    let folder = file.parent().expect("the copy has a folder").to_path_buf();
    assert!(folder.exists());

    cx.quit();

    assert!(!folder.exists(), "{folder:?} is left behind");
    drop(copying);
}

/// A project on another computer, which a mock connection stands for, and the
/// PDF a copy is asked of. The last value keeps its server.
async fn project_on_another_computer(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, ProjectPath, Entity<()>) {
    let fs = FakeFs::new(cx.executor());
    let (project, server) = Project::test_remote(fs, cx, server_cx).await;
    let project_path = ProjectPath {
        worktree_id: project::WorktreeId::from_usize(1),
        path: rel_path("doc.pdf").into(),
    };
    (project, project_path, server)
}

fn lose_connection(project: &Entity<Project>, cx: &mut TestAppContext) {
    let remote_client = project.read_with(cx, |project, _| project.remote_client());
    remote_client
        .expect("a remote project has a connection")
        .update(cx, |remote_client, cx| {
            remote_client.force_server_not_running(cx)
        });
    cx.run_until_parked();
}

fn copy_into_a_folder_of_the_test(cx: &mut TestAppContext) -> tempfile::TempDir {
    let folder = tempfile::tempdir().expect("a folder for copies");
    cx.update(|cx| cx.set_global(CopiesFolderForTest(folder.path().to_path_buf())));
    folder
}

fn entries(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .expect("the folder is there")
        .count()
}

fn no_copy_is_remembered(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| cx.default_global::<RemoteCopies>().0.is_empty())
}

/// Asks for a copy and loses the connection before the request has gone out, so
/// that nothing will ever answer it.
fn ask_then_lose_connection(
    project: &Entity<Project>,
    project_path: &ProjectPath,
    cx: &mut TestAppContext,
) -> Task<anyhow::Result<Entity<MediaFile>>> {
    let copying = cx.update(|cx| open_remote(remote_pdf(project, project_path), Some(10), cx));
    lose_connection(project, cx);
    copying
}

async fn project_sent(
    send: TestFileSend,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, ProjectPath, Entity<()>) {
    let fs = FakeFs::new(cx.executor());
    let (project, server) = Project::test_remote_sending_file(fs, send, cx, server_cx).await;
    let project_path = ProjectPath {
        worktree_id: project::WorktreeId::from_usize(1),
        path: rel_path("doc.pdf").into(),
    };
    (project, project_path, server)
}

/// The size it was scanned at is within the cap: what is sent is not.
#[gpui::test]
async fn a_remote_file_grown_over_the_limit_stops_the_copy(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let send = TestFileSend {
        announced: MAX_REMOTE_FILE_BYTES + 1,
        chunks: Vec::new(),
        answers: false,
    };
    let (project, project_path, _server) = project_sent(send, cx, server_cx).await;
    let folder = copy_into_a_folder_of_the_test(cx);

    let copying = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    cx.run_until_parked();

    let ended = copying.now_or_never();
    assert!(
        matches!(
            &ended,
            Some(Err(error)) if error.to_string().contains("doc.pdf is 104857601 bytes")
                && error.to_string().contains("over 100 MiB")
        ),
        "{ended:?}"
    );
    assert!(no_copy_is_remembered(cx));
    assert_eq!(entries(folder.path()), 0, "its folder is left behind");
    assert_eq!(
        project.read_with(cx, |project, _| project.downloads_under_way()),
        0
    );
}

#[gpui::test]
async fn a_remote_file_within_the_limit_is_copied_from_its_server(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let send = TestFileSend {
        announced: 10,
        chunks: vec![b"0123456".to_vec(), b"789".to_vec()],
        answers: true,
    };
    let (project, project_path, _server) = project_sent(send, cx, server_cx).await;
    let folder = copy_into_a_folder_of_the_test(cx);

    let copying = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    let arrived = copying.now_or_never();
    assert!(matches!(&arrived, Some(Ok(_))), "{arrived:?}");
    assert_eq!(entries(folder.path()), 1);
}

#[gpui::test]
async fn nothing_is_asked_over_a_lost_connection(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, project_path, _server) = project_on_another_computer(cx, server_cx).await;
    let _folder = copy_into_a_folder_of_the_test(cx);
    lose_connection(&project, cx);

    let asked = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    let answered = asked.now_or_never();

    assert!(
        matches!(&answered, Some(Err(error)) if error.to_string().contains("is lost")),
        "{answered:?}"
    );
    assert!(no_copy_is_remembered(cx));
}

#[gpui::test]
async fn a_copy_under_way_ends_when_the_connection_is_lost(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, project_path, _server) = project_on_another_computer(cx, server_cx).await;
    let folder = copy_into_a_folder_of_the_test(cx);
    let copying = ask_then_lose_connection(&project, &project_path, cx);
    assert_eq!(entries(folder.path()), 1, "the copy is under way");

    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    let ended = copying.now_or_never();
    assert!(
        matches!(&ended, Some(Err(error)) if error.to_string().contains("was lost")),
        "{ended:?}"
    );
    assert!(no_copy_is_remembered(cx));
    assert_eq!(entries(folder.path()), 0, "its folder is left behind");
}

#[gpui::test]
async fn a_copy_that_cannot_arrive_is_not_joined(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, project_path, _server) = project_on_another_computer(cx, server_cx).await;
    let _folder = copy_into_a_folder_of_the_test(cx);
    let _copying = ask_then_lose_connection(&project, &project_path, cx);

    // Before the copy under way has noticed.
    let asked = cx.update(|cx| open_remote(remote_pdf(&project, &project_path), Some(10), cx));
    let answered = asked.now_or_never();

    assert!(
        matches!(&answered, Some(Err(error)) if error.to_string().contains("is lost")),
        "{answered:?}"
    );
}

#[gpui::test]
async fn a_copy_under_way_ends_when_its_project_is_closed(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let (project, project_path, _server) = project_on_another_computer(cx, server_cx).await;
    let folder = copy_into_a_folder_of_the_test(cx);
    let copying = ask_then_lose_connection(&project, &project_path, cx);
    assert_eq!(entries(folder.path()), 1, "the copy is under way");

    // The request keeps the connection it went out on after the project.
    drop(project);
    cx.update(|_| {});
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    let ended = copying.now_or_never();
    assert!(
        matches!(&ended, Some(Err(error)) if error.to_string().contains("was closed")),
        "{ended:?}"
    );
    assert!(no_copy_is_remembered(cx));
    assert_eq!(entries(folder.path()), 0, "its folder is left behind");
}

#[gpui::test]
async fn a_copy_cut_off_leaves_nothing(cx: &mut TestAppContext) {
    let (say_why, told) = futures::channel::oneshot::channel::<anyhow::Error>();
    let never_answered = |_: PathBuf, cx: &mut AsyncApp| cx.background_spawn(pending());
    let parent = tempfile::tempdir().expect("a folder for copies");
    let into = parent.path().to_path_buf();
    let copying = cx.spawn(async move |mut cx| {
        let cut_off = async move { told.await.expect("told why") };
        copy_to_temporary_folder(into, "a.pdf", 5, never_answered, cut_off, &mut cx).await
    });
    cx.run_until_parked();
    assert_eq!(entries(parent.path()), 1, "the copy is under way");

    say_why
        .send(anyhow::anyhow!("no longer possible"))
        .expect("the copy is waiting");
    let error = copying.await.expect_err("cut off");

    assert!(
        error.to_string().contains("no longer possible"),
        "{error:#}"
    );
    assert_eq!(entries(parent.path()), 0, "its folder is left behind");
}

fn url_of(path: &str) -> String {
    file_url(Path::new(path)).expect("an absolute path has an address")
}

#[test]
fn a_web_view_may_not_save_the_file_it_was_asked_to_show() {
    let song = url_of(path!("/root/tài liệu #1.ogg"));
    let other = url_of(path!("/root/other.ogg"));
    let asked = Path::new(path!("/root/tài liệu #1.ogg"));

    assert!(!may_download(Some(asked), None, &song));
    assert!(
        !may_download(
            Some(asked),
            Some(Path::new(path!("/root/other.ogg"))),
            &song
        ),
        "having shown another file says nothing of this one"
    );
    // As a web view may write the address in its own way.
    let same = song.replace(".ogg", "%2Eogg");
    assert!(!may_download(Some(asked), None, &same), "{same}");

    assert!(
        may_download(Some(asked), Some(asked), &song),
        "a PDF viewer's own button saves what is shown"
    );
    assert!(may_download(Some(asked), None, &other));
    assert!(may_download(Some(asked), None, "https://a.test/a.ogg"));
    assert!(may_download(None, None, &song));
    assert!(may_download(None, None, "https://a.test/a.zip"));
}

#[test]
fn a_browser_that_gives_only_a_name_may_not_save_that_file_either() {
    let asked = Path::new(path!("/root/song.mov"));

    assert!(!may_download_named(Some(asked), None, "song.mov"));
    assert!(may_download_named(Some(asked), Some(asked), "song.mov"));
    assert!(may_download_named(Some(asked), None, "report.zip"));
    assert!(may_download_named(None, None, "song.mov"));
}

fn said(received: &mut futures::channel::mpsc::UnboundedReceiver<PageEvent>) -> Vec<PageEvent> {
    std::iter::from_fn(|| received.try_recv().ok()).collect()
}

#[test]
fn a_page_tells_its_tab_of_a_refused_download_and_hides_its_end() {
    let (events, mut received) = PageEvents::channel();
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("song.ogg");
    std::fs::write(&file, "").expect("a file to show");
    let song = file_url(&file).expect("an address");
    events.new_page_asked_for(&song);
    let files = PageFiles::new(events);

    assert!(!files.may_download(&song));
    assert_eq!(said(&mut received), [PageEvent::FileNotShown(file)]);
    assert!(files.ends_refused_download(&song));
    assert!(!files.ends_refused_download(&song), "it ends once");

    // Some web views report no end at all for a download they were refused.
    assert!(!files.may_download(&song));
    files.page_shows(&song);
    assert!(files.may_download(&song), "it is shown now");
    assert!(
        !files.ends_refused_download(&song),
        "the end of an allowed download is the tab's to know"
    );
}

#[gpui::test]
async fn a_tab_whose_file_cannot_be_shown_says_so(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let url = view.read_with(cx, |view, _| view.url().to_string());
    let report = |event, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.handle_page_event(event, window, cx)
        });
        cx.run_until_parked();
    };

    report(PageEvent::FileNotShown(path!("/root/song.mp3").into()), cx);

    view.read_with(cx, |view, _| {
        assert_eq!(view.error, Some(CANNOT_SHOW_FILE.into()));
        assert!(!view.has_live_page(), "the message is where the page was");
    });
    // What the page that is gone still had to say.
    report(PageEvent::UrlChanged("about:blank".into()), cx);
    assert_eq!(view.read_with(cx, |view, _| view.url().to_string()), url);
    assert!(
        cx.debug_bounds("browser-error-open-external").is_none(),
        "a button that opens nothing for a file"
    );

    view.update_in(cx, |view, window, cx| view.reload(window, cx));
    cx.run_until_parked();
    assert_eq!(log.borrow().created, vec![url.clone(), url]);
    assert!(view.read_with(cx, |view, _| view.error.is_none()));
}

#[gpui::test]
async fn a_refusal_the_tab_has_left_behind_changes_nothing(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let view = active_browser_tab(&workspace, cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx);
        let refused = PageEvent::FileNotShown(path!("/root/song.mp3").into());
        view.handle_page_event(refused, window, cx);
    });
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(view.error.is_none() && view.has_live_page());
    });
    assert!(cx.debug_bounds("browser-error-open-external").is_none());
}

#[gpui::test]
async fn a_web_page_that_failed_can_still_be_opened_outside(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    let view = crate::browser_view_tests::add_tab(&workspace, "https://a.test/", cx);

    view.update(cx, |view, cx| {
        view.release_page(cx);
        view.error = Some("no page".into());
        cx.notify();
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("browser-error-open-external").is_some());
}

#[gpui::test]
async fn a_download_still_running_is_not_cancelled_for_a_refusal(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let view = active_browser_tab(&workspace, cx);

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(
            PageEvent::DownloadStarted("/downloads/big.iso".into()),
            window,
            cx,
        );
        let refused = PageEvent::FileNotShown(path!("/root/song.mp3").into());
        view.handle_page_event(refused, window, cx);
    });
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(view.has_live_page(), "its download went with it");
        assert_eq!(view.notice, Some(CANNOT_SHOW_FILE.into()));
    });
}

#[gpui::test]
async fn a_page_knows_where_its_tab_is(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "doc.pdf", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let events = log.borrow().events.clone().expect("a page was made");
    let url = view.read_with(cx, |view, _| view.url().to_string());
    assert_eq!(events.tab_address(), url);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(events.tab_address(), "https://a.test/");

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::UrlChanged(url.clone()), window, cx)
    });
    assert_eq!(events.tab_address(), url, "gone back");
}

/// Asks for a copy of another file of `project`.
fn ask_for(
    project: &Entity<Project>,
    name: &str,
    cx: &mut TestAppContext,
) -> Task<anyhow::Result<Entity<MediaFile>>> {
    let mut project_path = cx.update(|cx| {
        let worktree = project.read(cx).worktrees(cx).next().expect("a worktree");
        ProjectPath {
            worktree_id: worktree.read(cx).id(),
            path: rel_path("doc.pdf").into(),
        }
    });
    project_path.path = rel_path(name).into();
    cx.update(|cx| open_remote(remote_pdf(project, &project_path), Some(10), cx))
}

#[gpui::test]
async fn only_so_many_files_are_copied_at_once(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (project, _) = project_with_a_pdf(cx).await;
    let under_way = ["one.pdf", "two.pdf", "three.pdf"].map(|name| ask_for(&project, name, cx));

    let answered = ask_for(&project, "four.pdf", cx).now_or_never();

    assert!(
        matches!(&answered, Some(Err(error)) if error.to_string().contains("still being copied")),
        "a fourth copy was started: {answered:?}"
    );
    // One already on its way is joined, which copies nothing more.
    assert!(ask_for(&project, "one.pdf", cx).now_or_never().is_none());

    drop(project);
    cx.update(|_| {});
    for copying in under_way {
        let error = copying.await.expect_err("nothing to copy from");
        assert!(format!("{error:#}").contains("was closed"), "{error:#}");
    }
    assert!(no_copy_is_remembered(cx));
}

#[gpui::test]
async fn a_copy_that_has_ended_makes_room_for_another(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (project, _) = project_with_a_pdf(cx).await;
    let _folder = copy_into_a_folder_of_the_test(cx);
    for name in ["one.pdf", "two.pdf", "three.pdf", "four.pdf"] {
        // A project that is not remote refuses the download, which ends the copy.
        let error = ask_for(&project, name, cx).await.expect_err("not remote");
        assert!(
            format!("{error:#}").contains("not a remote project"),
            "{error:#}"
        );
    }
}

#[test]
fn a_tab_at_a_file_is_taken_to_no_other_local_file() {
    let document = url_of(path!("/root/tài liệu.pdf"));
    for target in [
        url_of(path!("/root/other.pdf")),
        url_of(path!("/root/page.html")),
        url_of(path!("/root/notes.txt")),
        url_of(path!("/root")),
        "file://another-computer/share/a.pdf".to_string(),
    ] {
        assert!(!may_navigate(&document, None, &target), "{target}");
    }
    for target in [
        document.clone(),
        format!("{document}#page=3"),
        document.replace(".pdf", "%2Epdf"),
        "https://a.test/".to_string(),
        "http://localhost:3000/".to_string(),
        "about:blank".to_string(),
        "about:srcdoc".to_string(),
    ] {
        assert!(may_navigate(&document, None, &target), "{target}");
    }
}

#[test]
fn going_back_to_the_tabs_own_file_is_still_allowed() {
    let own = url_of(path!("/root/own.pdf"));
    let typed = url_of(path!("/root/typed.mp4"));
    let third = url_of(path!("/root/third.pdf"));

    assert!(may_navigate(&typed, Some(&own), &own));
    assert!(may_navigate(&typed, Some(&own), &typed));
    assert!(!may_navigate(&typed, Some(&own), &third));
}

#[test]
fn a_tab_at_no_file_goes_where_it_did() {
    let own = url_of(path!("/root/own.pdf"));
    let other = url_of(path!("/root/other.pdf"));
    let page = url_of(path!("/root/index.html"));
    for address in ["https://a.test/", "about:blank", page.as_str()] {
        assert!(may_navigate(address, None, &other), "{address}");
        assert!(may_navigate(address, Some(&own), &other), "{address}");
    }
}

#[test]
fn a_pages_callbacks_ask_about_the_tab_as_it_is_now() {
    let (events, _received) = PageEvents::channel();
    let document = url_of(path!("/root/doc.pdf"));
    let other = url_of(path!("/root/other.pdf"));
    events.set_tab_address(&document);
    let files = PageFiles::new(events.clone());

    assert!(!files.may_navigate(&other));
    events.set_tab_address("https://a.test/");
    assert!(files.may_navigate(&other));
}

#[gpui::test]
async fn a_page_is_told_which_file_its_tab_is_for(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "doc.pdf", cx).await;
    let events = log.borrow().events.clone().expect("a page was made");
    assert_eq!(
        events.tab_file(),
        Some(expected_url(path!("/root/doc.pdf")).as_str())
    );

    let ordinary = crate::browser_view_tests::add_tab(&workspace, "https://a.test/", cx);
    let events = log.borrow().events.clone().expect("a page was made");
    assert!(ordinary.read_with(cx, |view, _| view.has_live_page()));
    assert_eq!(events.tab_file(), None);
}

/// A folder of copies with one that a sweep finds, and that copy.
fn folder_with_a_copy() -> (tempfile::TempDir, PathBuf) {
    let folder = tempfile::tempdir().expect("a folder");
    let copy = folder.path().join("zode-media-abc");
    std::fs::create_dir(&copy).expect("a copy's folder");
    (folder, copy)
}

#[test]
fn one_unreadable_folder_does_not_stop_the_sweep() {
    // A file where a folder of copies would be cannot be listed.
    let unreadable = tempfile::NamedTempFile::new().expect("a file");
    let (main, main_copy) = folder_with_a_copy();
    let (of_snap, snap_copy) = folder_with_a_copy();
    let snaps = vec![
        unreadable.path().to_path_buf(),
        of_snap.path().to_path_buf(),
    ];
    delete_old_copies_of(main.path(), Ok(snaps), Duration::ZERO);
    assert!(!main_copy.exists(), "the main folder is not swept");
    assert!(!snap_copy.exists(), "the next snap's folder is not swept");

    let (main, main_copy) = folder_with_a_copy();
    let not_listed = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    delete_old_copies_of(main.path(), Err(not_listed), Duration::ZERO);
    assert!(
        !main_copy.exists(),
        "snaps that cannot be listed stop the main folder's sweep"
    );
}

#[gpui::test]
async fn a_hidden_tab_that_has_left_its_song_is_unloaded_after_all(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    set_unload_minutes(cx, 10);
    open(&workspace, "song.mp3", cx).await;
    let song = active_browser_tab(&workspace, cx);
    open(&workspace, "notes.txt", cx).await;
    cx.executor().advance_clock(Duration::from_secs(11 * 60));
    cx.run_until_parked();
    assert!(song.read_with(cx, |view, _| view.has_live_page()));

    song.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::UrlChanged("https://a.test/".into()), window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(11 * 60));
    cx.run_until_parked();

    assert!(
        !song.read_with(cx, |view, _| view.has_live_page()),
        "a web page out of sight keeps its process"
    );
}

/// Expanding its folder never gives the size of a file the project leaves out,
/// so the message may not promise that it does.
#[gpui::test]
async fn a_file_the_project_leaves_out_is_told_it_cannot_be_shown(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (project, project_path) = project_with_a_pdf(cx).await;

    let error = cx
        .update(|cx| open_remote(remote_pdf(&project, &project_path), None, cx))
        .await
        .expect_err("of unknown size");

    let message = error.to_string();
    assert!(
        message.contains("is not known")
            && message.contains("file_scan_exclusions")
            && message.contains("cannot be shown"),
        "{message}"
    );
}

/// WebView2 reports the blank page it is left on before it asks about the
/// download, which only the tab having asked for the file tells from another.
#[gpui::test]
async fn a_blank_page_reported_first_does_not_have_the_file_saved(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let url = view.read_with(cx, |view, _| view.url().to_string());
    let events = log.borrow().events.clone().expect("a page was made");

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::UrlChanged("about:blank".into()), window, cx)
    });
    assert!(!PageFiles::new(events).may_download(&url), "it is saved");
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.error, Some(CANNOT_SHOW_FILE.into()));
        assert_eq!(view.url(), url, "the message is under the file's address");
    });
}

/// A page still being made for a file loads it, whatever the tab has been sent
/// to meanwhile.
#[gpui::test]
async fn a_tab_sent_elsewhere_does_not_have_its_file_saved(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "song.mp3", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let url = view.read_with(cx, |view, _| view.url().to_string());
    let events = log.borrow().events.clone().expect("a page was made");

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://a.test/".into(), window, cx)
    });
    assert!(!PageFiles::new(events).may_download(&url), "it is saved");
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "the tab wants the other page now");
        assert_eq!(view.url(), "https://a.test/");
    });
}

/// The error page of a file that cannot be read is reported under the file's
/// address. Counting it as shown would have a later reload save the file.
#[test]
fn an_error_page_is_not_the_file_shown() {
    let (events, _received) = PageEvents::channel();
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("song.ogg");
    let url = file_url(&file).expect("an address");
    events.new_page_asked_for(&url);
    let files = PageFiles::new(events);

    files.page_shows(&url);
    assert!(!files.may_download(&url), "an error page counted as shown");

    std::fs::write(&file, "").expect("the file is back");
    assert!(!files.may_download(&url), "nothing has been shown since");
    files.page_shows(&url);
    assert!(files.may_download(&url), "it is shown now");
}

#[gpui::test]
async fn a_tab_says_that_its_page_was_kept_from_another_file(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = workspace_with_files(cx).await;
    open(&workspace, "doc.pdf", cx).await;
    let view = active_browser_tab(&workspace, cx);
    let events = log.borrow().events.clone().expect("a page was made");

    assert!(!PageFiles::new(events).may_navigate(&url_of(path!("/root/other.pdf"))));
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice.clone()),
        Some("other.pdf was not opened: a tab showing a file goes to no other file".into())
    );
    assert!(view.read_with(cx, |view, _| view.has_live_page()));
}

#[gpui::test]
async fn another_projects_copies_take_none_of_the_slots(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let _folder = copy_into_a_folder_of_the_test(cx);
    let (project, _) = project_with_a_pdf(cx).await;
    let (other, _) = project_with_a_pdf(cx).await;
    let _under_way = ["one.pdf", "two.pdf", "three.pdf"].map(|name| ask_for(&project, name, cx));

    let answered = ask_for(&other, "four.pdf", cx).now_or_never();

    assert!(
        answered.is_none(),
        "another project's copies are in the way: {answered:?}"
    );
}

#[test]
fn a_page_keeps_the_file_it_was_asked_for_until_another_page_is_made() {
    let (events, _received) = PageEvents::channel();
    let document = url_of(path!("/root/doc.pdf"));

    events.new_page_asked_for(&url_of(path!("/root/notes.txt")));
    assert_eq!(events.asked_file(), None, "no tab shows that kind of file");

    events.new_page_asked_for(&document);
    events.page_asked_for("https://a.test/");
    assert_eq!(events.asked_file(), Some(path!("/root/doc.pdf").into()));
    assert_eq!(events.asked_address(), "https://a.test/");

    events.new_page_asked_for("https://a.test/");
    assert_eq!(events.asked_file(), None);
}
