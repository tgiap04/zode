//! The tab over a fake tracker and a keychain in memory: nothing here leaves
//! the process.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use credentials_provider::CredentialsProvider;
use fs::FakeFs;
use gpui::{App, AppContext as _, AsyncApp, Entity, TestAppContext, VisualTestContext, Window};
use issue_trackers::{
    Connection, FakeTracker, Secret, Service, TrackerError, TrackerKind, keychain_url,
};
use parking_lot::Mutex;
use project::Project;
use settings::{Settings as _, SettingsStore};
use ui_input::InputField;
use workspace::{MultiWorkspace, Workspace};

use crate::connections::{Connections, GlobalConnections, TrackerEnvironment};
use crate::create_issue::CreateIssueModal;
use crate::issue_view::{Field, IssueView};
use crate::issues_view::{IssuesView, ListChoice};
use crate::remote_markdown::RemoteMarkdown;
use crate::{OpenIssues, has_connections};

const SECRET: &str = "s3cr3t-t0ken-value";

#[derive(Default)]
struct Keychain {
    entries: Mutex<HashMap<String, (String, Vec<u8>)>>,
    /// Writes and deletes fail, as when the keychain is locked.
    locked: AtomicBool,
}

impl Keychain {
    fn open_for_change(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.locked.load(SeqCst), "the keychain is locked");
        Ok(())
    }
}

impl CredentialsProvider for Keychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let entry = self.entries.lock().get(url).cloned();
        Box::pin(async move { Ok(entry) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        let result = self.open_for_change().map(|()| {
            self.entries
                .lock()
                .insert(url.to_string(), (username.to_string(), password.to_vec()));
        });
        Box::pin(async move { result })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        let result = self.open_for_change().map(|()| {
            self.entries.lock().remove(url);
        });
        Box::pin(async move { result })
    }
}

struct Harness {
    fake: FakeTracker,
    keychain: Arc<Keychain>,
}

async fn init(cx: &mut TestAppContext) -> (Harness, Entity<Workspace>, &mut VisualTestContext) {
    let fake = FakeTracker::new();
    let keychain = Arc::new(Keychain::default());
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        project::DisableAiSettings::register(cx);
        editor::init(cx);
        cx.set_global(db::AppDatabase::test_new());
        crate::init(cx);
        let tracker = fake.clone();
        cx.set_global(TrackerEnvironment {
            credentials: keychain.clone(),
            make_tracker: Arc::new(move |_, _, _| Ok(Arc::new(tracker.clone()))),
        });
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    (Harness { fake, keychain }, workspace, cx)
}

fn connection() -> Connection {
    Connection {
        id: "one".to_string(),
        name: "Work".to_string(),
        kind: TrackerKind::JiraCloud,
        site: "https://acme.atlassian.net".to_string(),
        email: Some("me@acme.test".to_string()),
        account: String::new(),
    }
}

async fn connect(cx: &mut VisualTestContext) {
    let task = cx.update(|_, cx| {
        let connections = Connections::global(cx);
        let secret = Secret::new(SECRET).expect("a secret");
        connections.update(cx, |connections, cx| {
            connections.connect(connection(), secret, cx)
        })
    });
    task.await.expect("connected");
}

fn type_into(field: &Entity<InputField>, text: &str, window: &mut Window, cx: &mut App) {
    field.update(cx, |field, cx| field.set_text(text, window, cx));
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn open_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<IssuesView> {
    cx.update(|window, cx| window.dispatch_action(Box::new(OpenIssues), cx));
    draw(cx);
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<IssuesView>(cx).next()
        })
        .expect("the tab is open")
}

fn open_issue(
    workspace: &Entity<Workspace>,
    view: &Entity<IssuesView>,
    key: &str,
    cx: &mut VisualTestContext,
) -> Entity<IssueView> {
    view.update_in(cx, |view, window, cx| view.open_issue(key, window, cx));
    draw(cx);
    workspace
        .read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<IssueView>(cx)
                .find(|item| item.read(cx).issue_id() == key)
        })
        .expect("the issue's tab is open")
}

fn keys(view: &Entity<IssuesView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.issues.iter().map(|issue| issue.key.clone()).collect()
    })
}

fn writes(fake: &FakeTracker, name: &str) -> usize {
    fake.calls()
        .iter()
        .filter(|call| call.starts_with(name))
        .count()
}

#[gpui::test]
async fn with_no_connection_the_tab_asks_for_one_and_reads_nothing(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    cx.update(|_, cx| assert!(!has_connections(cx)));
    let view = open_tab(&workspace, cx);
    view.read_with(cx, |view, _| assert!(view.form.is_some()));
    assert!(
        harness.fake.calls().is_empty(),
        "{:?}",
        harness.fake.calls()
    );
}

#[gpui::test]
async fn connecting_keeps_the_secret_in_the_keychain_only(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    let view = open_tab(&workspace, cx);
    let form = view
        .read_with(cx, |view, _| view.form.clone())
        .expect("a form");
    form.update_in(cx, |form, window, cx| {
        form.set_kind(TrackerKind::JiraCloud, cx);
        type_into(&form.name, "Work", window, cx);
        type_into(&form.site, "acme.atlassian.net", window, cx);
        type_into(&form.email, "me@acme.test", window, cx);
        type_into(&form.secret, SECRET, window, cx);
        form.connect(window, cx);
    });
    draw(cx);

    view.read_with(cx, |view, _| {
        assert!(view.form.is_none(), "the form closes");
        assert_eq!(view.account.as_deref(), Some("Sam"), "shows whose it is");
    });
    assert_eq!(keys(&view, cx), ["ABC-1"]);
    let id = cx.update(|_, cx| {
        assert!(has_connections(cx));
        Connections::global(cx).read(cx).list()[0].id.clone()
    });
    let entry = harness
        .keychain
        .entries
        .lock()
        .get(&keychain_url(&id))
        .cloned();
    assert_eq!(
        entry,
        Some((
            "https://acme.atlassian.net".to_string(),
            SECRET.as_bytes().to_vec()
        ))
    );
    let saved = cx.update(|_, cx| {
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(crate::connections::STORE_KEY)
            .expect("read")
            .expect("saved")
    });
    assert!(saved.contains("acme.atlassian.net") && !saved.contains(SECRET));
}

#[gpui::test]
async fn a_refused_secret_saves_nothing_and_says_why(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.fail_next_read(TrackerError::SecretRejected {
        service: Service::Jira,
    });
    let view = open_tab(&workspace, cx);
    let form = view
        .read_with(cx, |view, _| view.form.clone())
        .expect("a form");
    form.update_in(cx, |form, window, cx| {
        form.set_kind(TrackerKind::JiraServer, cx);
        type_into(&form.site, "https://jira.acme.test", window, cx);
        type_into(&form.secret, SECRET, window, cx);
        form.connect(window, cx);
    });
    draw(cx);
    form.read_with(cx, |form, _| {
        let error = form.error.clone().expect("an error");
        assert!(error.contains("did not accept"), "{error}");
    });
    assert!(harness.keychain.entries.lock().is_empty());
    cx.update(|_, cx| assert!(!has_connections(cx)));
}

#[gpui::test]
async fn the_list_pages_filters_and_searches(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    for (key, title) in [("ABC-1", "First"), ("ABC-2", "Second"), ("ABC-3", "Third")] {
        harness.fake.add_issue(key, title);
    }
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    assert_eq!(keys(&view, cx), ["ABC-1", "ABC-2"]);
    view.update(cx, |view, cx| view.load_more(cx));
    draw(cx);
    assert_eq!(keys(&view, cx), ["ABC-1", "ABC-2", "ABC-3"]);

    view.update(cx, |view, cx| view.set_list(ListChoice::ReportedByMe, cx));
    draw(cx);
    view.update(cx, |view, cx| {
        let project = view.containers.first().cloned();
        view.set_container(project, cx);
    });
    draw(cx);
    view.update_in(cx, |view, window, cx| {
        view.search_editor
            .update(cx, |editor, cx| editor.set_text("Third", window, cx));
        view.search(cx);
    });
    draw(cx);
    assert_eq!(keys(&view, cx), ["ABC-3"]);
    let calls = harness.fake.calls();
    for expected in [
        "issues ReportedByMe None None",
        "issues ReportedByMe Some(\"ABC\") None",
        "issues Search(\"Third\") Some(\"ABC\") None",
    ] {
        assert!(calls.iter().any(|call| call == expected), "{calls:?}");
    }
}

#[gpui::test]
async fn a_failed_read_is_shown_and_can_be_retried(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    harness.fake.fail_next_read(TrackerError::RateLimited {
        service: Service::Jira,
        retry_after: Some(std::time::Duration::from_secs(30)),
    });
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    view.read_with(cx, |view, _| {
        let error = view.error.clone().expect("shown").to_string();
        assert!(error.contains("Try again in 30 seconds."), "{error}");
    });
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    view.read_with(cx, |view, _| assert_eq!(view.error, None));
}

#[gpui::test]
async fn a_project_filter_that_could_not_be_read_is_read_again(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    connect(cx).await;
    harness.fake.fail_next_read(TrackerError::Network {
        service: Service::Jira,
        message: "offline".to_string(),
    });
    let view = open_tab(&workspace, cx);
    view.read_with(cx, |view, _| assert!(view.containers.is_empty()));
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    view.read_with(cx, |view, _| assert_eq!(view.containers.len(), 1));
}

#[gpui::test]
async fn a_comment_whose_answer_is_lost_is_not_sent_again(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let issue = open_issue(&workspace, &view, "ABC-1", cx);
    let type_comment = |text: &str, cx: &mut VisualTestContext| {
        issue.update_in(cx, |issue, window, cx| {
            issue
                .composer
                .update(cx, |editor, cx| editor.set_text(text, window, cx));
            issue.send_comment(cx);
        });
        draw(cx);
    };

    harness.fake.fail_next_write(TrackerError::OutcomeUnknown {
        service: Service::Jira,
        message: "connection reset".to_string(),
    });
    type_comment("hello", cx);
    issue.read_with(cx, |issue, cx| {
        let error = issue.write_error.clone().expect("shown");
        assert!(error.contains("may already have applied"), "{error}");
        assert_eq!(issue.composer.read(cx).text(cx), "hello", "the draft stays");
        assert!(!issue.writing);
    });
    assert_eq!(writes(&harness.fake, "add_comment"), 1);

    type_comment("again", cx);
    issue.read_with(cx, |issue, cx| {
        assert_eq!(issue.write_error, None);
        assert_eq!(issue.composer.read(cx).text(cx), "");
        assert_eq!(issue.comments.len(), 1);
        assert_eq!(issue.comments[0].comment.body, "again");
    });
}

#[gpui::test]
async fn status_and_assignee_change_and_a_change_that_needs_fields_is_left_to_the_browser(
    cx: &mut TestAppContext,
) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let issue = open_issue(&workspace, &view, "ABC-1", cx);

    issue.update_in(cx, |issue, window, cx| {
        issue.transition_to("31", window, cx)
    });
    draw(cx);
    assert_eq!(writes(&harness.fake, "transition "), 0);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://acme.atlassian.net/browse/ABC-1")
    );

    issue.update_in(cx, |issue, window, cx| {
        issue.transition_to("21", window, cx)
    });
    draw(cx);
    issue.update(cx, |issue, cx| issue.assign_to_me(cx));
    draw(cx);
    issue.read_with(cx, |issue, _| {
        let detail = issue.detail.as_ref().expect("read");
        assert_eq!(detail.summary.status.name, "In Progress");
        let assignee = detail.summary.assignee.as_ref().expect("assigned");
        assert_eq!(assignee.id, "me");
    });
    issue.update(cx, |issue, cx| issue.assign(None, cx));
    draw(cx);
    assert!(
        harness
            .fake
            .calls()
            .contains(&"assign ABC-1 None".to_string())
    );
}

#[gpui::test]
async fn a_description_is_only_edited_when_it_can_be_and_has_not_moved(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    harness.fake.add_issue("ABC-2", "Rich");
    harness
        .fake
        .edit("ABC-2", |issue| issue.editable_description = None);
    connect(cx).await;
    let view = open_tab(&workspace, cx);

    let rich = open_issue(&workspace, &view, "ABC-2", cx);
    rich.update_in(cx, |issue, window, cx| {
        issue.start_edit(Field::Description, window, cx);
        assert!(issue.edit.is_none(), "saving it would lose formatting");
    });

    let plain = open_issue(&workspace, &view, "ABC-1", cx);
    let edit = |field, text: &str, cx: &mut VisualTestContext| {
        plain.update_in(cx, |issue, window, cx| {
            issue.start_edit(field, window, cx);
            let editor = issue.edit.as_ref().expect("editing").editor.clone();
            editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
        });
    };
    edit(Field::Description, "Mine", cx);
    harness.fake.edit("ABC-1", |issue| {
        issue.editable_description = Some("Theirs".to_string());
    });
    plain.update(cx, |issue, cx| issue.save_edit(cx));
    draw(cx);
    assert_eq!(writes(&harness.fake, "set_description"), 0);
    plain.read_with(cx, |issue, _| {
        let error = issue.write_error.clone().expect("told");
        assert!(error.contains("changed"), "{error}");
        assert!(issue.edit.is_some(), "what was typed stays");
    });

    plain.update(cx, |issue, cx| issue.cancel_edit(cx));
    draw(cx);
    edit(Field::Title, "Renamed", cx);
    plain.update(cx, |issue, cx| issue.save_edit(cx));
    draw(cx);
    plain.read_with(cx, |issue, _| {
        assert!(issue.edit.is_none());
        assert_eq!(
            issue.detail.as_ref().expect("read").summary.title,
            "Renamed"
        );
    });
}

#[gpui::test]
async fn disconnecting_forgets_the_secret_and_stops_open_tabs_writing(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let issue = open_issue(&workspace, &view, "ABC-1", cx);

    view.update(cx, |view, cx| view.disconnect(cx));
    draw(cx);
    assert!(harness.keychain.entries.lock().is_empty());
    cx.update(|_, cx| assert!(!has_connections(cx)));
    view.read_with(cx, |view, _| {
        assert!(view.form.is_some());
        assert!(view.issues.is_empty());
    });

    issue.update(cx, |issue, cx| issue.assign(None, cx));
    draw(cx);
    assert_eq!(writes(&harness.fake, "assign"), 0);
    issue.read_with(cx, |issue, _| {
        let error = issue.write_error.clone().expect("told");
        assert!(error.contains("disconnected"), "{error}");
    });

    let calls = harness.fake.calls();
    issue.update(cx, |issue, cx| issue.load(cx));
    draw(cx);
    assert_eq!(harness.fake.calls(), calls, "nothing is read either");
}

#[gpui::test]
async fn a_new_issue_is_created_once_and_opened(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    view.update_in(cx, |view, window, cx| view.new_issue(window, cx));
    draw(cx);
    let modal = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<CreateIssueModal>(cx)
        })
        .expect("the form is open");
    modal.update_in(cx, |modal, window, cx| {
        modal.submit(window, cx);
        assert!(modal.error.is_some(), "a title and a project are asked for");
        let project = modal.containers.first().cloned();
        modal.choose_container(project.expect("a project"), cx);
    });
    draw(cx);
    let release = harness.fake.hold_next_write();
    modal.update_in(cx, |modal, window, cx| {
        modal
            .title
            .update(cx, |editor, cx| editor.set_text("Made here", window, cx));
        modal.submit(window, cx);
        // A second press while it is on its way sends nothing more.
        modal.submit(window, cx);
    });
    draw(cx);
    release.send(()).ok();
    draw(cx);
    assert_eq!(writes(&harness.fake, "create_issue"), 1);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<CreateIssueModal>(cx).is_none());
        assert_eq!(workspace.items_of_type::<IssueView>(cx).count(), 1);
    });
}

#[gpui::test]
async fn links_in_remote_text_are_checked_before_they_open(cx: &mut TestAppContext) {
    let (_harness, _workspace, cx) = init(cx).await;
    let text = cx.update(|_, cx| {
        cx.new(|cx| {
            RemoteMarkdown::new(
                "[github.com](https://evil.test) [x](javascript:alert(1))",
                cx,
            )
        })
    });
    for refused in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "zode://settings",
    ] {
        text.update_in(cx, |text: &mut RemoteMarkdown, window, cx| {
            text.open_link(refused, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(cx.opened_url(), None, "{refused}");
    }
    text.update_in(cx, |text: &mut RemoteMarkdown, window, cx| {
        text.open_link("https://evil.test", window, cx)
    });
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None, "its text names another host");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Open");
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://evil.test/"));
}

#[gpui::test]
async fn a_locked_keychain_neither_saves_nor_forgets_a_connection(cx: &mut TestAppContext) {
    let (harness, _workspace, cx) = init(cx).await;
    harness.keychain.locked.store(true, SeqCst);
    let refused = cx.update(|_, cx| {
        let connections = Connections::global(cx);
        let secret = Secret::new(SECRET).expect("a secret");
        connections.update(cx, |connections, cx| {
            connections.connect(connection(), secret, cx)
        })
    });
    let error = refused.await.expect_err("nothing to keep the secret in");
    assert!(!format!("{error} {error:?}").contains(SECRET));
    cx.update(|_, cx| assert!(!has_connections(cx)));

    harness.keychain.locked.store(false, SeqCst);
    connect(cx).await;
    harness.keychain.locked.store(true, SeqCst);
    let refused = cx.update(|_, cx| {
        Connections::global(cx).update(cx, |connections, cx| {
            connections.disconnect("one".to_string(), cx)
        })
    });
    refused.await.expect_err("the secret could not be deleted");
    cx.update(|_, cx| assert!(has_connections(cx), "so it can be tried again"));
}

#[gpui::test]
async fn a_saved_connection_is_read_back_and_its_secret_stays_with_its_site(
    cx: &mut TestAppContext,
) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    // As after a restart: only what was saved is left.
    cx.update(|_, cx| cx.remove_global::<GlobalConnections>());
    let view = open_tab(&workspace, cx);
    assert_eq!(keys(&view, cx), ["ABC-1"]);
    view.read_with(cx, |view, _| {
        assert_eq!(view.account.as_deref(), Some("Sam"))
    });

    // The saved address is changed behind the keychain's back.
    let store = cx.update(|_, cx| db::kvp::KeyValueStore::global(cx));
    let saved = store
        .read_kvp(crate::connections::STORE_KEY)
        .expect("read")
        .expect("saved")
        .replace("acme.atlassian.net", "elsewhere.atlassian.net");
    store
        .write_kvp(crate::connections::STORE_KEY.to_string(), saved)
        .await
        .expect("written");
    cx.update(|_, cx| cx.remove_global::<GlobalConnections>());
    let calls = harness.fake.calls();
    let reopened = cx.update(|window, cx| cx.new(|cx| IssuesView::new(window, cx)));
    draw(cx);
    reopened.read_with(cx, |view, _| {
        assert!(
            matches!(view.error, Some(TrackerError::OtherOrigin { .. })),
            "{:?}",
            view.error
        );
    });
    assert_eq!(harness.fake.calls(), calls, "no tracker was asked anything");
}

#[gpui::test]
async fn a_worktree_can_be_made_for_an_issue(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_issue("ABC-1", "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let issue = open_issue(&workspace, &view, "ABC-1", cx);

    issue.update_in(cx, |issue, window, cx| issue.new_worktree(window, cx));
    draw(cx);
    assert!(
        cx.debug_bounds("create-worktree-field-Issue").is_none(),
        "there is no repository to make it from"
    );

    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    fs.as_fake()
        .insert_tree(
            util::path!("/code"),
            serde_json::json!({ ".git": {}, "main.rs": "" }),
        )
        .await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(util::path!("/code"), true, cx)
        })
        .await
        .expect("the folder opens");
    draw(cx);
    issue.update_in(cx, |issue, window, cx| issue.new_worktree(window, cx));
    draw(cx);
    assert!(cx.debug_bounds("create-worktree-field-Issue").is_some());
}
