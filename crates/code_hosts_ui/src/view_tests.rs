//! The tab over a fake host, a fake repository and a keychain in memory:
//! nothing here leaves the process.

use std::path::Path;
use std::sync::Arc;

use code_hosts::{
    ChangedFile, CodeHost, Comment, Connection, FakeHost, FileChange, FileDiff, HostError,
    HostKind, ReviewScope, ReviewState, Secret, Service, keychain_url,
};
use fs::FakeFs;
use github_ui::RemoteMarkdown;
use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window};
use issue_trackers::test_http::{Keychain, SECRET};
use project::Project;
use serde_json::json;
use settings::{Settings as _, SettingsStore};
use ui_input::InputField;
use util::path;
use workspace::{MultiWorkspace, Workspace};

use crate::connections::{CodeHostEnvironment, Connections, STORE_KEY};
use crate::create_review::CreateReviewModal;
use crate::review_files::Diff;
use crate::review_view::{ReviewView, ShownComment};
use crate::reviews_view::ReviewsView;
use crate::{OpenReviews, has_connections};

struct Harness {
    fake: FakeHost,
    keychain: Arc<Keychain>,
    fs: Arc<FakeFs>,
}

impl Harness {
    fn count(&self, call: &str) -> usize {
        self.fake
            .calls()
            .iter()
            .filter(|made| made.starts_with(call))
            .count()
    }

    fn pushed(&self) -> bool {
        self.fs
            .with_git_state(Path::new(path!("/repo/.git")), false, |state| {
                !state.remote_refs.is_empty()
            })
            .expect("the repository")
    }
}

/// A workspace on a checkout of `dana/app` on gitlab.com, on the branch `fix`
/// which is not pushed.
async fn init(cx: &mut TestAppContext) -> (Harness, Entity<Workspace>, &mut VisualTestContext) {
    let fake = FakeHost::new(HostKind::GitLab);
    let keychain = Arc::new(Keychain::default());
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        project::DisableAiSettings::register(cx);
        editor::init(cx);
        cx.set_global(db::AppDatabase::test_new());
        crate::init(cx);
        let host = fake.clone();
        cx.set_global(CodeHostEnvironment {
            credentials: keychain.clone(),
            make_host: Arc::new(move |_, _, _| Ok(Arc::new(host.clone()) as Arc<dyn CodeHost>)),
        });
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/repo"), json!({ ".git": {}, "a.txt": "a" }))
        .await;
    let dot_git = Path::new(path!("/repo/.git"));
    fs.set_remote_for_repo(dot_git, "origin", "git@gitlab.com:dana/app.git");
    fs.insert_branches(dot_git, &["main", "fix"]);
    fs.set_branch_name(dot_git, Some("fix"));
    let project = Project::test(fs.clone(), [path!("/repo").as_ref()], cx).await;
    cx.run_until_parked();
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    draw(cx);
    (Harness { fake, keychain, fs }, workspace, cx)
}

fn connection(kind: HostKind) -> Connection {
    Connection {
        id: "one".to_string(),
        name: "Work".to_string(),
        kind,
        site: match kind {
            HostKind::Bitbucket => code_hosts::BITBUCKET_API.to_string(),
            _ => "https://gitlab.com".to_string(),
        },
        email: None,
        account: String::new(),
    }
}

async fn connect_as(kind: HostKind, cx: &mut VisualTestContext) {
    let task = cx.update(|_, cx| {
        let connections = Connections::global(cx);
        let secret = Secret::new(SECRET).expect("a secret");
        connections.update(cx, |connections, cx| {
            connections.connect(connection(kind), secret, cx)
        })
    });
    task.await.expect("connected");
}

async fn connect(cx: &mut VisualTestContext) {
    connect_as(HostKind::GitLab, cx).await;
}

fn type_into(field: &Entity<InputField>, text: &str, window: &mut Window, cx: &mut App) {
    field.update(cx, |field, cx| field.set_text(text, window, cx));
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn open_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<ReviewsView> {
    cx.update(|window, cx| window.dispatch_action(Box::new(OpenReviews), cx));
    draw(cx);
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ReviewsView>(cx).next()
        })
        .expect("the tab is open")
}

fn review_tabs(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<ReviewView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<ReviewView>(cx).collect()
    })
}

fn open_review(
    workspace: &Entity<Workspace>,
    view: &Entity<ReviewsView>,
    number: u64,
    cx: &mut VisualTestContext,
) -> Entity<ReviewView> {
    view.update_in(cx, |view, window, cx| view.open_review(number, window, cx));
    draw(cx);
    review_tabs(workspace, cx)
        .into_iter()
        .find(|tab| tab.read_with(cx, |tab, _| tab.number == number))
        .expect("the review's tab is open")
}

fn numbers(view: &Entity<ReviewsView>, cx: &mut VisualTestContext) -> Vec<u64> {
    view.read_with(cx, |view, _| {
        view.reviews.iter().map(|review| review.number).collect()
    })
}

#[gpui::test]
async fn with_no_connection_the_remote_host_is_offered_and_nothing_is_read(
    cx: &mut TestAppContext,
) {
    let (harness, workspace, cx) = init(cx).await;
    cx.update(|_, cx| assert!(!has_connections(cx)));
    let view = open_tab(&workspace, cx);
    view.read_with(cx, |view, _| {
        assert!(view.form.is_some());
        assert_eq!(
            view.offers,
            [(Some(HostKind::GitLab), "gitlab.com".to_string())]
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.connect_offer(Some(HostKind::GitLab), "gitlab.com", window, cx)
    });
    draw(cx);
    view.read_with(cx, |view, cx| {
        let form = view.form.as_ref().expect("a form").read(cx);
        assert_eq!(form.site.read(cx).text(cx), "gitlab.com");
        assert_eq!(form.unchecked_site(cx), None);
    });
    assert!(
        harness.fake.calls().is_empty(),
        "{:?}",
        harness.fake.calls()
    );
}

#[gpui::test]
async fn a_server_of_unknown_kind_is_offered_too(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fs.set_remote_for_repo(
        Path::new(path!("/repo/.git")),
        "origin",
        "git@code.acme.test:dana/app.git",
    );
    draw(cx);
    let view = open_tab(&workspace, cx);
    view.update(cx, |view, cx| view.reload(cx));
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.offers, [(None, "code.acme.test".to_string())]);
    });
}

#[gpui::test]
async fn an_address_only_the_remote_vouches_for_is_warned_of(cx: &mut TestAppContext) {
    let (_harness, workspace, cx) = init(cx).await;
    let view = open_tab(&workspace, cx);
    let site = "gitlab.com.example.net";
    view.update_in(cx, |view, window, cx| {
        view.connect_offer(Some(HostKind::GitLab), site, window, cx)
    });
    draw(cx);
    let form = view
        .read_with(cx, |view, _| view.form.clone())
        .expect("a form");
    form.read_with(cx, |form, cx| {
        assert_eq!(form.unchecked_site(cx), Some(site))
    });

    form.update_in(cx, |form, window, cx| {
        for same in [
            "https://gitlab.com.example.net/",
            " GitLab.com.example.net/x",
        ] {
            type_into(&form.site, same, window, cx);
            assert_eq!(form.unchecked_site(cx), Some(site), "{same}");
        }
        type_into(&form.site, "gitlab.acme.test", window, cx);
        assert_eq!(form.unchecked_site(cx), None, "the user typed this one");
    });
}

#[gpui::test]
async fn connecting_keeps_the_token_in_the_keychain_and_reads_the_remotes_project(
    cx: &mut TestAppContext,
) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    let view = open_tab(&workspace, cx);
    let form = view
        .read_with(cx, |view, _| view.form.clone())
        .expect("a form");
    form.update_in(cx, |form, window, cx| {
        type_into(&form.secret, SECRET, window, cx);
        form.connect(window, cx);
    });
    draw(cx);

    view.read_with(cx, |view, _| {
        assert!(view.form.is_none());
        assert_eq!(view.account.as_deref(), Some("Dana"));
        let project = view.project.as_ref().expect("found in the remote");
        assert_eq!(project.to_string(), "dana/app");
        assert!(view.offers.is_empty());
    });
    assert_eq!(numbers(&view, cx), [1]);
    let id = cx.update(|_, cx| {
        assert!(has_connections(cx));
        Connections::global(cx).read(cx).list()[0].id.clone()
    });
    assert_eq!(
        harness.keychain.0.lock().get(&keychain_url(&id)).cloned(),
        Some(("https://gitlab.com".to_string(), SECRET.as_bytes().to_vec()))
    );
    let saved = cx.update(|_, cx| {
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(STORE_KEY)
            .expect("read")
            .expect("saved")
    });
    assert!(saved.contains("gitlab.com") && !saved.contains(SECRET));
}

#[gpui::test]
async fn a_refused_token_saves_nothing(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.fail_next_read(HostError::SecretRejected {
        service: Service::GitLab,
    });
    let view = open_tab(&workspace, cx);
    let form = view
        .read_with(cx, |view, _| view.form.clone())
        .expect("a form");
    form.update_in(cx, |form, window, cx| {
        type_into(&form.secret, SECRET, window, cx);
        form.connect(window, cx);
    });
    draw(cx);
    form.read_with(cx, |form, _| {
        let error = form.error.clone().expect("an error");
        assert!(error.contains("did not accept"), "{error}");
        assert!(!error.contains(SECRET));
    });
    assert!(harness.keychain.0.lock().is_empty());
    cx.update(|_, cx| assert!(!has_connections(cx)));
}

#[gpui::test]
async fn the_list_pages_filters_and_takes_a_typed_project(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    for number in 1..=3 {
        harness.fake.add_review(number, "Change");
    }
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    assert_eq!(numbers(&view, cx), [1, 2]);
    view.update(cx, |view, cx| view.load_more(cx));
    draw(cx);
    assert_eq!(numbers(&view, cx), [1, 2, 3]);

    view.update(cx, |view, cx| view.set_state(ReviewState::Merged, cx));
    draw(cx);
    assert!(numbers(&view, cx).is_empty());
    view.update(cx, |view, cx| view.set_scope(ReviewScope::ToReview, cx));
    draw(cx);

    let type_project = |text: &str, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.project_editor
                .update(cx, |editor, cx| editor.set_text(text, window, cx));
            view.open_typed_project(window, cx);
        });
        draw(cx);
    };
    type_project("alone", cx);
    view.read_with(cx, |view, _| {
        let error = view.project_error.clone().expect("told");
        assert!(error.contains("group/project"), "{error}");
    });
    type_project("https://gitlab.com/group/other", cx);
    view.read_with(cx, |view, _| assert_eq!(view.project_error, None));
    assert!(
        harness
            .fake
            .calls()
            .contains(&"reviews group/other Merged ToReview None".to_string()),
        "{:?}",
        harness.fake.calls()
    );
}

#[gpui::test]
async fn a_comment_whose_answer_is_lost_is_not_sent_again(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    let send = |text: &str, cx: &mut VisualTestContext| {
        review.update_in(cx, |review, window, cx| {
            review
                .composer
                .update(cx, |editor, cx| editor.set_text(text, window, cx));
            review.send_comment(window, cx);
        });
        draw(cx);
    };

    harness.fake.fail_next_write(HostError::OutcomeUnknown {
        service: Service::GitLab,
        message: "connection reset".to_string(),
    });
    send("hello", cx);
    review.read_with(cx, |review, cx| {
        let error = review.write_error.clone().expect("shown");
        assert!(error.contains("may already have applied"), "{error}");
        assert_eq!(review.composer.read(cx).text(cx), "hello");
        assert!(!review.writing);
    });
    assert_eq!(harness.count("add_comment"), 1);

    send("again", cx);
    review.read_with(cx, |review, cx| {
        assert_eq!(review.write_error, None);
        assert_eq!(review.composer.read(cx).text(cx), "");
        assert_eq!(review.comments.len(), 1);
    });
}

#[gpui::test]
async fn text_typed_while_a_comment_is_on_its_way_is_kept(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    review.update(cx, |review, cx| review.toggle_file("src/main.rs", cx));
    draw(cx);

    let release = harness.fake.hold_next_write();
    review.update_in(cx, |review, window, cx| {
        review
            .composer
            .update(cx, |editor, cx| editor.set_text("sent", window, cx));
        review.send_comment(window, cx);
        review.composer.update(cx, |editor, cx| {
            editor.set_text("sent, and more", window, cx)
        });
    });
    release.send(()).ok();
    draw(cx);
    review.read_with(cx, |review, cx| {
        assert_eq!(review.comments.len(), 1);
        assert_eq!(review.composer.read(cx).text(cx), "sent, and more");
    });

    let release = harness.fake.hold_next_write();
    review.update_in(cx, |review, window, cx| {
        review.comment_on("src/main.rs", 2, window, cx);
        review
            .line_composer
            .update(cx, |editor, cx| editor.set_text("why", window, cx));
        review.send_line_comment(window, cx);
        review.comment_on("src/main.rs", 1, window, cx);
        review
            .line_composer
            .update(cx, |editor, cx| editor.set_text("another", window, cx));
    });
    release.send(()).ok();
    draw(cx);
    review.read_with(cx, |review, cx| {
        assert_eq!(review.line_composer.read(cx).text(cx), "another");
        assert_eq!(
            review.files.target.as_ref().map(|target| target.row),
            Some(1)
        );
    });
}

#[gpui::test]
async fn a_reload_that_fails_offers_nothing_to_merge(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    harness.fake.fail_next_read(HostError::Forbidden {
        service: Service::GitLab,
        message: "no".to_string(),
    });
    review.update(cx, |review, cx| review.load(cx));
    draw(cx);
    review.read_with(cx, |review, _| {
        assert!(review.detail.is_none());
        assert!(review.error.is_some());
    });
    review.update(cx, |review, cx| review.load(cx));
    draw(cx);
    review.read_with(cx, |review, _| {
        assert!(review.detail.is_some());
        assert!(review.checks.is_some());
    });
}

#[gpui::test]
async fn an_approval_is_for_the_head_on_screen_and_is_sent_once(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);

    harness
        .fake
        .edit(1, |detail| detail.head = "new".to_string());
    review.update_in(cx, |review, window, cx| review.approve(window, cx));
    draw(cx);
    review.read_with(cx, |review, _| {
        let error = review.write_error.clone().expect("told");
        assert!(error.contains("New commits"), "{error}");
        assert_eq!(review.detail.as_ref().expect("read").head, "abc");
    });

    review.update(cx, |review, cx| review.load(cx));
    draw(cx);
    let release = harness.fake.hold_next_write();
    review.update_in(cx, |review, window, cx| {
        review.approve(window, cx);
        review.approve(window, cx);
    });
    release.send(()).ok();
    draw(cx);
    assert_eq!(harness.count("approve 1 new"), 1);
    review.read_with(cx, |review, _| {
        assert!(review.detail.as_ref().expect("read").approved_by_me);
    });

    review.update_in(cx, |review, window, cx| review.unapprove(window, cx));
    draw(cx);
    review.read_with(cx, |review, _| {
        assert!(!review.detail.as_ref().expect("read").approved_by_me);
    });
}

#[gpui::test]
async fn merging_and_closing_ask_first_and_a_moved_head_merges_nothing(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    harness.fake.add_review(2, "Second");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    let ask = |cx: &mut VisualTestContext| {
        review.update_in(cx, |review, window, cx| review.merge(window, cx));
        draw(cx);
        assert!(cx.has_pending_prompt());
    };

    ask(cx);
    cx.simulate_prompt_answer("Cancel");
    draw(cx);
    assert_eq!(harness.count("merge"), 0);

    ask(cx);
    harness
        .fake
        .edit(1, |detail| detail.head = "new".to_string());
    cx.simulate_prompt_answer("Merge");
    draw(cx);
    assert_eq!(harness.count("merge 1 MergeCommit abc"), 1);
    review.read_with(cx, |review, _| {
        let error = review.write_error.clone().expect("told");
        assert!(error.contains("New commits"), "{error}");
        let detail = review.detail.as_ref().expect("read");
        assert_eq!(detail.summary.state, ReviewState::Open);
    });

    review.update(cx, |review, cx| review.load(cx));
    draw(cx);
    ask(cx);
    cx.simulate_prompt_answer("Merge");
    draw(cx);
    review.read_with(cx, |review, _| {
        let detail = review.detail.as_ref().expect("read");
        assert_eq!(detail.summary.state, ReviewState::Merged);
    });

    let second = open_review(&workspace, &view, 2, cx);
    second.update_in(cx, |review, window, cx| review.close_review(window, cx));
    draw(cx);
    assert_eq!(harness.count("close"), 0);
    cx.simulate_prompt_answer("Close");
    draw(cx);
    assert_eq!(harness.count("close 2"), 1);
}

#[gpui::test]
async fn a_line_takes_a_comment_for_the_shown_head(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    review.update(cx, |review, cx| review.toggle_file("src/main.rs", cx));
    draw(cx);
    review.update_in(cx, |review, window, cx| {
        // The removed line: after the hunk's header and the line kept.
        review.comment_on("src/main.rs", 2, window, cx);
        review
            .line_composer
            .update(cx, |editor, cx| editor.set_text("why", window, cx));
        review.send_line_comment(window, cx);
    });
    draw(cx);
    assert_eq!(
        harness.count("add_line_comment 1 abc src/main.rs Some(2) None why"),
        1,
        "{:?}",
        harness.fake.calls()
    );
    review.read_with(cx, |review, _| assert!(review.files.target.is_none()));
}

#[gpui::test]
async fn a_host_without_line_comments_takes_none(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect_as(HostKind::Bitbucket, cx).await;
    let view = open_tab(&workspace, cx);
    view.update_in(cx, |view, window, cx| {
        view.project_editor
            .update(cx, |editor, cx| editor.set_text("dana/app", window, cx));
        view.open_typed_project(window, cx);
    });
    draw(cx);
    let review = open_review(&workspace, &view, 1, cx);
    review.update(cx, |review, cx| review.toggle_file("src/main.rs", cx));
    draw(cx);
    review.update_in(cx, |review, window, cx| {
        review.comment_on("src/main.rs", 2, window, cx)
    });
    draw(cx);
    review.read_with(cx, |review, _| assert!(review.files.target.is_none()));
}

#[gpui::test]
async fn a_diff_the_host_does_not_send_is_made_when_the_file_is_opened(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    harness.fake.set_files(vec![ChangedFile {
        path: "a.rs".to_string(),
        previous_path: None,
        change: FileChange::Modified,
        diff: FileDiff::Blobs {
            old: Some("old".to_string()),
            new: Some("new".to_string()),
        },
    }]);
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    assert_eq!(harness.count("file_patch"), 0);
    review.update(cx, |review, cx| review.toggle_file("a.rs", cx));
    draw(cx);
    assert_eq!(harness.count("file_patch"), 1);
    review.read_with(cx, |review, _| {
        assert!(matches!(review.files.open.get("a.rs"), Some(Diff::Rows(_))));
    });
}

#[gpui::test]
async fn disconnecting_forgets_the_token_and_stops_open_tabs(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);

    view.update(cx, |view, cx| view.disconnect(cx));
    draw(cx);
    assert!(harness.keychain.0.lock().is_empty());
    cx.update(|_, cx| assert!(!has_connections(cx)));
    view.read_with(cx, |view, _| {
        assert!(view.form.is_some());
        assert!(view.reviews.is_empty());
    });

    let calls = harness.fake.calls();
    review.update_in(cx, |review, window, cx| {
        review.approve(window, cx);
        review.load(cx);
    });
    draw(cx);
    assert_eq!(harness.fake.calls(), calls);
    review.read_with(cx, |review, _| {
        let error = review.write_error.clone().expect("told");
        assert!(error.contains("disconnected"), "{error}");
    });
}

#[gpui::test]
async fn an_address_the_host_sent_is_only_opened_when_it_is_a_web_one(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    for refused in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "zode://settings",
    ] {
        review.update_in(cx, |review, window, cx| {
            review.open_url(refused, window, cx)
        });
        draw(cx);
        assert_eq!(cx.opened_url(), None, "{refused}");
    }
}

fn open_create_form(
    workspace: &Entity<Workspace>,
    view: &Entity<ReviewsView>,
    cx: &mut VisualTestContext,
) -> Entity<CreateReviewModal> {
    view.update_in(cx, |view, window, cx| view.new_review(window, cx));
    draw(cx);
    let problem = view.read_with(cx, |view, _| view.create_problem.clone());
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<CreateReviewModal>(cx)
        })
        .unwrap_or_else(|| panic!("no form: {problem:?}"))
}

#[gpui::test]
async fn a_branch_is_pushed_and_its_review_is_made_once(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let modal = open_create_form(&workspace, &view, cx);
    modal.read_with(cx, |modal, cx| {
        assert_eq!(modal.base.read(cx).text(cx), "main");
    });
    assert!(!harness.pushed());

    let release = harness.fake.hold_next_write();
    modal.update_in(cx, |modal, window, cx| {
        modal
            .title
            .update(cx, |editor, cx| editor.set_text("Fix it", window, cx));
        modal.submit(window, cx);
        modal.submit(window, cx);
    });
    draw(cx);
    release.send(()).ok();
    draw(cx);
    assert!(harness.pushed());
    assert_eq!(harness.count("create_review dana/app fix main Fix it"), 1);
    assert_eq!(harness.count("create_review"), 1);
    assert_eq!(review_tabs(&workspace, cx).len(), 1);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<CreateReviewModal>(cx).is_none());
    });
}

#[gpui::test]
async fn the_default_branch_is_not_pushed_for_a_review(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness
        .fs
        .set_branch_name(Path::new(path!("/repo/.git")), Some("main"));
    connect(cx).await;
    draw(cx);
    let view = open_tab(&workspace, cx);
    let modal = open_create_form(&workspace, &view, cx);
    let submit = |base: &str, cx: &mut VisualTestContext| {
        modal.update_in(cx, |modal, window, cx| {
            modal
                .title
                .update(cx, |editor, cx| editor.set_text("Fix it", window, cx));
            modal
                .base
                .update(cx, |editor, cx| editor.set_text(base, window, cx));
            modal.submit(window, cx);
        });
        draw(cx);
        modal.read_with(cx, |modal, _| {
            assert!(!modal.submitting);
            modal.error.clone().expect("told")
        })
    };
    let error = submit("main", cx);
    assert!(error.contains("into itself"), "{error}");
    let error = submit("release", cx);
    assert!(error.contains("default branch"), "{error}");
    assert!(!harness.pushed());
    assert_eq!(harness.count("create_review"), 0);
}

#[gpui::test]
async fn a_review_already_open_for_the_branch_is_shown_not_made_again(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let modal = open_create_form(&workspace, &view, cx);
    modal.update_in(cx, |modal, window, cx| {
        modal
            .title
            .update(cx, |editor, cx| editor.set_text("Fix it", window, cx));
        modal.submit(window, cx);
    });
    draw(cx);
    assert_eq!(harness.count("create_review"), 0);
    assert!(!harness.pushed());
    assert_eq!(review_tabs(&workspace, cx).len(), 1);
}

/// A host marks a list it did not read whole with a row that nobody wrote at
/// no time. It is a note of its own, not somebody's comment.
#[gpui::test]
async fn a_cut_list_of_comments_says_so_in_a_note(cx: &mut TestAppContext) {
    let (harness, workspace, cx) = init(cx).await;
    harness.fake.add_review(1, "First");
    connect(cx).await;
    let view = open_tab(&workspace, cx);
    let review = open_review(&workspace, &view, 1, cx);
    let row = |author: &str, created_at: &str, cx: &mut VisualTestContext| {
        review.update(cx, |review, cx| {
            let body = cx.new(|cx| RemoteMarkdown::new("Some of it", cx));
            let comment = Comment {
                id: format!("row-{author}"),
                author: author.to_string(),
                body: "Some of it".to_string(),
                created_at: created_at.to_string(),
                place: None,
            };
            review.comments.insert(0, ShownComment { comment, body });
            cx.notify();
        });
        draw(cx);
    };

    row("Sam", "2026-12-01T09:00:00Z", cx);
    assert!(cx.debug_bounds("review-comments-note").is_none());
    row("", "", cx);
    assert!(cx.debug_bounds("review-comments-note").is_some());
}
