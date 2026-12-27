use std::path::Path;
use std::sync::Arc;

use fs::FakeFs;
use git::repository::UpstreamTrackingStatus;
use git_ui::pull_request_host::{PullRequestHost as _, remote_head};
use github::{FakeGithubBackend, FakeWrite, fake_pull_request, fake_pull_request_details};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use util::path;
use workspace::MultiWorkspace;

use super::*;
use crate::github_view::{AuthState, GithubView, Session};
use crate::github_view_session::{end_test_session, hold_test_session, test_session};
use crate::issues::issues_test_support::init;
use crate::pull_requests::create_pull_request::{destination, open_form_for_checkout, route};
use crate::pull_requests::{GithubPullRequests, PullRequestDetailView};

const FORK: &str = "https://github.com/me/repo.git";
const PARENT: &str = "https://github.com/octo/repo.git";

fn dot_git() -> &'static Path {
    Path::new(path!("/project/.git"))
}

fn id(owner: &str) -> RepositoryId {
    RepositoryId::new(owner, "repo").expect("a valid repository")
}

fn issue(repository: &str) -> LinkedIssue {
    LinkedIssue {
        reference: zode_actions::IssueReference::GitHub {
            repository: repository.to_string(),
            number: 12,
        },
        title: "Login fails".to_string(),
        url: "https://github.com/octo/repo/issues/12".to_string(),
    }
}

/// A checkout on `fix` with these remotes.
async fn checkout<'a>(
    remotes: &[(&str, &str)],
    cx: &'a mut TestAppContext,
) -> (
    Arc<FakeFs>,
    Entity<Workspace>,
    Entity<Repository>,
    &'a mut VisualTestContext,
) {
    init(cx);
    cx.update(hold_test_session);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/project"),
        json!({
            ".git": {},
            ".github": { "pull_request_template.md": "## Why\n" },
        }),
    )
    .await;
    for (name, url) in remotes {
        fs.set_remote_for_repo(dot_git(), *name, *url);
    }
    fs.set_branch_name(dot_git(), Some("fix"));
    let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("the project has a repository");
    (fs, workspace, repository, cx)
}

fn open(
    backend: &Arc<FakeGithubBackend>,
    workspace: &Entity<Workspace>,
    repository: &Entity<Repository>,
    issue: Option<LinkedIssue>,
    cx: &mut VisualTestContext,
) -> Entity<CreatePullRequestDialog> {
    let signed_in = SignedIn {
        backend: backend.clone(),
        session: test_session(),
        holder: None,
    };
    let dialog = workspace.update_in(cx, |workspace, window, cx| {
        let route = route(repository.read(cx)).expect("the remote is on GitHub");
        let project = workspace.project().clone();
        let handle = cx.entity().downgrade();
        workspace.toggle_modal(window, cx, |window, cx| {
            CreatePullRequestDialog::new(
                signed_in,
                handle,
                project,
                repository.clone(),
                route,
                issue,
                window,
                cx,
            )
        });
        workspace
            .active_modal::<CreatePullRequestDialog>(cx)
            .expect("the dialog is open")
    });
    cx.run_until_parked();
    dialog
}

fn type_title(dialog: &Entity<CreatePullRequestDialog>, title: &str, cx: &mut VisualTestContext) {
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .title
            .update(cx, |editor, cx| editor.set_text(title, window, cx))
    });
}

fn submit(dialog: &Entity<CreatePullRequestDialog>, cx: &mut VisualTestContext) {
    dialog.update_in(cx, |dialog, window, cx| dialog.submit(window, cx));
    cx.run_until_parked();
}

fn created(backend: &FakeGithubBackend) -> Vec<(RepositoryId, NewPullRequest)> {
    backend
        .writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::CreatePullRequest(repository, new) => Some((repository, new)),
            _ => None,
        })
        .collect()
}

fn pushed_to(fs: &FakeFs, remote: &str) -> Vec<String> {
    fs.with_git_state(dot_git(), false, |state| {
        let mut names: Vec<String> = state
            .remote_refs
            .get(remote)
            .map(|refs| refs.keys().cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    })
    .expect("the fake repository exists")
}

#[gpui::test]
async fn a_forks_branch_is_pushed_and_offered_to_the_repository_it_came_from(
    cx: &mut TestAppContext,
) {
    let (fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new().with_default_branch(&id("octo"), "trunk"));
    let dialog = open(
        &backend,
        &workspace,
        &repository,
        Some(issue("octo/repo")),
        cx,
    );
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Login fails");
        assert_eq!(dialog.body.read(cx).text(cx), "## Why\n", "the template");
        assert_eq!(dialog.base_branch_text(cx), "trunk");
        assert!(dialog.can_create(cx));
    });
    submit(&dialog, cx);

    assert_eq!(pushed_to(&fs, "origin"), ["refs/heads/fix"]);
    assert_eq!(
        created(&backend),
        [(
            id("octo"),
            NewPullRequest {
                title: "Login fails".to_string(),
                body: "## Why\n\nFixes #12\n".to_string(),
                head: "me:fix".to_string(),
                head_repository: None,
                base: "trunk".to_string(),
                draft: false,
            }
        )]
    );
    workspace.read_with(cx, |workspace, cx| {
        assert!(
            workspace
                .active_modal::<CreatePullRequestDialog>(cx)
                .is_none()
        );
        assert_eq!(
            workspace.items_of_type::<PullRequestDetailView>(cx).count(),
            1,
            "it opens in the app"
        );
    });
}

#[gpui::test]
async fn two_clicks_make_one_pull_request(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    let answer = backend.hold_next_review_write();
    submit(&dialog, cx);
    submit(&dialog, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.hide_modal(window, cx);
        assert!(
            workspace
                .active_modal::<CreatePullRequestDialog>(cx)
                .is_some(),
            "it stays until GitHub has answered"
        );
    });
    answer.send(()).ok();
    cx.run_until_parked();
    let created = created(&backend);
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].1.head, "fix",
        "the same repository needs no owner"
    );
}

#[gpui::test]
async fn a_branch_that_has_one_is_offered_it_instead(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let mut open_one = fake_pull_request(7, "Fix login");
    open_one.head_ref_name = "fix".to_string();
    open_one.base_ref_name = "main".to_string();
    let mut details = fake_pull_request_details(open_one);
    details.head_repository = Some("octo/repo".to_string());
    let backend =
        Arc::new(FakeGithubBackend::new().with_pull_request_details(&id("octo"), details));
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Again", cx);
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.repeated(cx).map(|open| open.number), Some(7));
        assert!(!dialog.can_create(cx));
    });

    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .base_branch
            .update(cx, |editor, cx| editor.set_text("release", window, cx))
    });
    dialog.read_with(cx, |dialog, cx| {
        assert!(dialog.can_create(cx), "GitHub allows one for each base");
    });
    assert!(pushed_to(&fs, "origin").is_empty());
}

#[gpui::test]
async fn a_failed_push_sends_nothing_and_keeps_what_was_typed(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    fs.with_git_state(dot_git(), false, |state| {
        state.simulated_push_error = Some("permission denied".to_string());
    })
    .expect("the fake repository exists");
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    submit(&dialog, cx);
    assert!(created(&backend).is_empty());
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.error.as_deref(), Some("permission denied"));
        assert_eq!(dialog.title.read(cx).text(cx), "Fix login");
        assert!(dialog.can_create(cx), "it can be sent again");
    });

    // Closed and opened again, it still holds the text.
    dialog.update(cx, |dialog, cx| dialog.cancel(cx));
    cx.run_until_parked();
    let dialog = open(&backend, &workspace, &repository, None, cx);
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Fix login");
    });
}

#[gpui::test]
async fn a_checkout_moved_to_another_branch_is_not_sent_in_its_place(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    fs.set_branch_name(dot_git(), Some("other"));
    cx.run_until_parked();
    submit(&dialog, cx);
    assert!(created(&backend).is_empty() && pushed_to(&fs, "origin").is_empty());
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .error
                .as_deref()
                .is_some_and(|error| error.contains("on other now, not on fix"))
        );
    });
}

#[gpui::test]
async fn the_base_branch_itself_and_a_lost_sign_in_send_nothing(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new().with_default_branch(&id("octo"), "fix"));
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    dialog.read_with(cx, |dialog, cx| {
        assert!(dialog.branch_problem(cx).is_some());
        assert!(!dialog.can_create(cx));
    });
    dialog.update(cx, |dialog, cx| dialog.cancel(cx));
    cx.run_until_parked();

    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    dialog.read_with(cx, |dialog, cx| assert!(dialog.can_create(cx)));
    cx.update(|_, cx| end_test_session(cx));
    submit(&dialog, cx);
    assert!(created(&backend).is_empty() && pushed_to(&fs, "origin").is_empty());
    dialog.read_with(cx, |dialog, _| assert!(dialog.error.is_some()));
}

#[gpui::test]
async fn a_branch_that_tracks_another_name_is_pushed_under_its_own(cx: &mut TestAppContext) {
    let (fs, _workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let track = |name: &str, ahead: u32, cx: &mut VisualTestContext| {
        fs.with_git_state(dot_git(), true, |state| {
            state.upstreams.insert(
                "fix".to_string(),
                (
                    format!("refs/remotes/origin/{name}"),
                    UpstreamTrackingStatus { ahead, behind: 0 },
                ),
            );
        })
        .expect("the fake repository exists");
        cx.run_until_parked();
        repository
            .read_with(cx, |repository, _| remote_head(repository))
            .expect("there is a remote")
    };
    let head = track("develop", 0, cx);
    assert_eq!((head.branch.as_ref(), head.needs_push()), ("fix", true));
    let head = track("fix", 0, cx);
    assert_eq!((head.branch.as_ref(), head.needs_push()), ("fix", false));
    let head = track("fix", 2, cx);
    assert_eq!((head.branch.as_ref(), head.needs_push()), ("fix", true));
}

#[test]
fn the_issue_is_named_once_and_in_full_from_another_repository() {
    let base = id("octo");
    let close =
        |body: &str, repository: &str| body_with_issue(body, &issue(repository), true, &base);
    assert_eq!(close("", "octo/repo"), "Fixes #12\n");
    assert_eq!(close("Text\n", "Octo/Repo"), "Text\n\nFixes #12\n");
    assert_eq!(close("Text", "octo/other"), "Text\n\nFixes octo/other#12\n");
    assert_eq!(close("Closes #12.", "octo/repo"), "Closes #12.");
    assert_eq!(
        close("Fixes: octo/repo#12", "octo/repo"),
        "Fixes: octo/repo#12"
    );
    for body in [
        "See #123",
        "See #12",
        "Fixes octo/other#12",
        "Prefixes #12",
        "<!-- Fixes #12 -->",
        "`Fixes #12`",
        "```\nFixes #12\n```",
        "Fixes\n\n#12",
    ] {
        assert_eq!(close(body, "octo/repo"), format!("{body}\n\nFixes #12\n"));
    }
    assert_eq!(
        body_with_issue("See #12", &issue("octo/repo"), false, &base),
        "See #12"
    );
    assert_eq!(
        body_with_issue("", &issue("octo/repo"), false, &base),
        "Refs #12\n"
    );
}

#[test]
fn a_trackers_issue_is_referred_to_by_its_key_and_never_closed() {
    let base = id("octo");
    let issue = LinkedIssue {
        reference: zode_actions::IssueReference::Tracker {
            tracker: "Jira".to_string(),
            key: "ABC-12".to_string(),
        },
        title: "Login fails".to_string(),
        url: "https://acme.atlassian.net/browse/ABC-12".to_string(),
    };
    for close in [true, false] {
        let body = |body: &str| body_with_issue(body, &issue, close, &base);
        assert_eq!(body("Text"), "Text\n\nRefs ABC-12\n");
        assert_eq!(body("See ABC-123"), "See ABC-123\n\nRefs ABC-12\n");
        assert_eq!(body("Fixes abc-12."), "Fixes abc-12.");
    }
    assert!(!closes("Fixes ABC-12", &issue, &base));
}

#[gpui::test]
async fn a_box_left_unticked_does_not_close_the_issue_after_all(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(
        &backend,
        &workspace,
        &repository,
        Some(issue("octo/repo")),
        cx,
    );
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.closes_issue = false;
        dialog
            .body
            .update(cx, |editor, cx| editor.set_text("Fixes #12", window, cx))
    });
    submit(&dialog, cx);
    assert!(created(&backend).is_empty());
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .error
                .as_deref()
                .is_some_and(|error| error.contains("closes #12"))
        );
    });
}

#[gpui::test]
async fn a_dialog_closed_untouched_is_filled_in_anew(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    dialog.update(cx, |dialog, cx| dialog.cancel(cx));
    cx.run_until_parked();
    let dialog = open(
        &backend,
        &workspace,
        &repository,
        Some(issue("octo/repo")),
        cx,
    );
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Login fails");
        assert!(!dialog.has_draft());
    });
}

#[gpui::test]
async fn a_template_that_is_a_link_is_not_read(cx: &mut TestAppContext) {
    init(cx);
    cx.update(hold_test_session);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/home"),
        json!({
            "secret": { "pull_request_template.md": "a key" },
            "project": { ".git": {} },
        }),
    )
    .await;
    fs.insert_symlink(path!("/home/project/docs"), path!("/home/secret").into())
        .await;
    fs.insert_symlink(
        path!("/home/project/pull_request_template.md"),
        path!("/home/secret/pull_request_template.md").into(),
    )
    .await;
    let dot_git = Path::new(path!("/home/project/.git"));
    fs.set_remote_for_repo(dot_git, "origin", PARENT);
    fs.set_branch_name(dot_git, Some("fix"));
    let project = Project::test(fs, [Path::new(path!("/home/project"))], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("the project has a repository");
    let dialog = open(
        &Arc::new(FakeGithubBackend::new()),
        &workspace,
        &repository,
        None,
        cx,
    );
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.body.read(cx).text(cx), "");
    });
}

#[gpui::test]
async fn a_remote_pointed_elsewhere_since_is_not_pushed_to(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    fs.set_remote_for_repo(dot_git(), "origin", "https://github.com/someone/else.git");
    cx.run_until_parked();
    submit(&dialog, cx);
    assert!(created(&backend).is_empty() && pushed_to(&fs, "origin").is_empty());
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .error
                .as_deref()
                .is_some_and(|error| error.contains("octo/repo"))
        );
    });
}

#[gpui::test]
async fn another_base_repository_takes_its_own_default_branch(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    let backend = Arc::new(
        FakeGithubBackend::new()
            .with_default_branch(&id("octo"), "trunk")
            .with_default_branch(&id("me"), "main"),
    );
    let dialog = open(&backend, &workspace, &repository, None, cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_base(id("me"), window, cx);
        assert_eq!(dialog.base_branch_text(cx), "", "not known yet");
    });
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.base_branch_text(cx), "main")
    });
}

#[gpui::test]
async fn the_form_from_a_tab_offers_the_tabs_repository_and_opens_once(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    let mut route = repository
        .read_with(cx, |repository, _| route(repository))
        .expect("the remote is on GitHub");
    assert_eq!(route.bases, [id("octo"), id("me")]);
    route.prefer(&id("me"));
    assert_eq!(route.bases, [id("me"), id("octo")]);

    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let tab = workspace.update_in(cx, |workspace, window, cx| {
        let tab = cx.new(|cx| GithubView::new(project.clone(), cx));
        workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
        tab
    });
    tab.update(cx, |tab, cx| {
        let session = Session {
            login: "octocat".into(),
            token_source: github::TokenSource::GhCli,
            backend: Arc::new(FakeGithubBackend::new()),
            scopes: Default::default(),
        };
        tab.set_auth(AuthState::SignedIn(session), cx);
    });
    for _ in 0..2 {
        cx.update(|window, cx| {
            assert!(open_form_for_checkout(&project, &id("me"), window, cx));
        });
    }
    cx.run_until_parked();
    let base = workspace.read_with(cx, |workspace, cx| {
        let dialog = workspace.active_modal::<CreatePullRequestDialog>(cx)?;
        Some(dialog.read(cx).base.clone())
    });
    assert_eq!(base, Some(id("me")));
}

/// `fix`, with a commit its remote lacks, tracking `remote`'s branch of that
/// name.
fn track(fs: &FakeFs, remote: &str, cx: &mut VisualTestContext) {
    fs.with_git_state(dot_git(), true, |state| {
        state.upstreams.insert(
            "fix".to_string(),
            (
                format!("refs/remotes/{remote}/fix"),
                UpstreamTrackingStatus {
                    ahead: 1,
                    behind: 0,
                },
            ),
        );
    })
    .expect("the fake repository exists");
    cx.run_until_parked();
}

#[gpui::test]
async fn a_default_branch_is_not_pushed_for_a_pull_request(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    track(&fs, "upstream", cx);
    let backend = Arc::new(
        FakeGithubBackend::new()
            .with_default_branch(&id("octo"), "fix")
            .with_default_branch(&id("me"), "main"),
    );
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_base(id("me"), window, cx)
    });
    cx.run_until_parked();
    dialog.update(cx, |dialog, cx| {
        assert!(!dialog.can_create(cx));
        dialog.pushes_to_default = false;
    });
    submit(&dialog, cx);
    assert!(created(&backend).is_empty() && pushed_to(&fs, "upstream").is_empty());
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .error
                .as_deref()
                .is_some_and(|error| error.contains("default branch of octo/repo"))
        );
    });
}

#[gpui::test]
async fn a_fork_with_the_same_owner_is_named(cx: &mut TestAppContext) {
    let fork = "https://github.com/octo/repo-fork.git";
    let (_fs, workspace, repository, cx) =
        checkout(&[("origin", fork), ("upstream", PARENT)], cx).await;
    // The parent's own branch of that name has one, which is not this one's.
    let mut other = fake_pull_request(7, "Another fix");
    other.head_ref_name = "fix".to_string();
    let backend = Arc::new(FakeGithubBackend::new().with_pull_request(&id("octo"), other));
    let dialog = open(&backend, &workspace, &repository, None, cx);
    type_title(&dialog, "Fix login", cx);
    submit(&dialog, cx);
    let created = created(&backend);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].1.head, "octo:fix");
    assert_eq!(created[0].1.head_repository.as_deref(), Some("repo-fork"));
}

#[gpui::test]
async fn a_draft_keeps_what_was_chosen_and_outlives_an_agents_text(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let linked = || Some(issue("octo/repo"));
    let dialog = open(&backend, &workspace, &repository, linked(), cx);
    type_title(&dialog, "Fix login", cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_base(id("me"), window, cx);
        dialog
            .base_branch
            .update(cx, |editor, cx| editor.set_text("release", window, cx));
        dialog.draft = true;
        dialog.closes_issue = false;
    });
    cx.run_until_parked();
    dialog.update(cx, |dialog, cx| dialog.cancel(cx));
    cx.run_until_parked();

    let dialog = open(&backend, &workspace, &repository, linked(), cx);
    dialog.update_in(cx, |dialog, window, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Fix login");
        assert_eq!(dialog.base, id("me"));
        assert_eq!(dialog.base_branch_text(cx), "release");
        assert!(dialog.draft && !dialog.closes_issue);
        dialog.fill_in("Written".to_string(), "By an agent".to_string(), window, cx);
        dialog.cancel(cx);
    });
    cx.run_until_parked();
    let dialog = open(&backend, &workspace, &repository, linked(), cx);
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Fix login");
        assert!(dialog.draft);
    });
}

#[gpui::test]
async fn an_agents_text_is_no_draft(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let linked = || Some(issue("octo/repo"));
    let dialog = open(&backend, &workspace, &repository, linked(), cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.fill_in("Written".to_string(), "By an agent".to_string(), window, cx);
        dialog.cancel(cx);
    });
    cx.run_until_parked();
    let dialog = open(&backend, &workspace, &repository, linked(), cx);
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.title.read(cx).text(cx), "Login fails");
        assert!(!dialog.has_draft());
    });
}

#[gpui::test]
async fn a_sign_out_during_the_push_opens_nothing(cx: &mut TestAppContext) {
    let (_fs, _workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let backend = Arc::new(FakeGithubBackend::new());
    let signed_in = SignedIn {
        backend: backend.clone(),
        session: test_session(),
        holder: None,
    };
    cx.update(|_, cx| end_test_session(cx));
    let route = repository
        .read_with(cx, |repository, _| route(repository))
        .expect("the remote is on GitHub");
    let pull_request = NewPullRequest {
        title: "Fix login".to_string(),
        body: String::new(),
        head: String::new(),
        head_repository: None,
        base: "main".to_string(),
        draft: false,
    };
    let sent = cx.spawn(async move |mut cx| {
        let askpass = askpass::AskPassDelegate::new(&mut cx, |_, _, _| {});
        send(
            signed_in,
            repository,
            route,
            id("octo"),
            pull_request,
            askpass,
            &mut cx,
        )
        .await
    });
    assert!(sent.await.is_err());
    assert!(created(&backend).is_empty());
}

#[gpui::test]
async fn a_checked_pull_request_needs_a_branch_of_its_own(cx: &mut TestAppContext) {
    let (fs, workspace, repository, cx) = checkout(&[("origin", PARENT)], cx).await;
    let check = |branch: &str| {
        let backend = FakeGithubBackend::new().with_default_branch(&id("octo"), branch);
        let signed_in = SignedIn {
            backend: Arc::new(backend),
            session: test_session(),
            holder: None,
        };
        let repository = repository.clone();
        cx.spawn(async move |mut cx| {
            destination(&signed_in, &repository, &mut cx)
                .await
                .map(|_| ())
        })
    };
    let (own, another) = (check("fix"), check("main"));
    assert!(own.await.is_err());
    assert!(another.await.is_ok());
    drop(workspace);
    assert!(pushed_to(&fs, "origin").is_empty());
}

/// The line on a worktree's card: asked of GitHub only through a tab that is
/// signed in, of the repository the fork came from, by the fork's branches.
#[gpui::test]
async fn a_cards_pull_request_is_asked_only_through_a_signed_in_tab(cx: &mut TestAppContext) {
    let (_fs, workspace, repository, cx) =
        checkout(&[("origin", FORK), ("upstream", PARENT)], cx).await;
    let ask = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            GithubPullRequests.branch_pull_requests(
                workspace,
                repository.read(cx),
                vec!["fix".to_string()],
                cx,
            )
        })
    };
    assert!(ask(cx).is_none(), "no tab, nothing sent");

    let mut pull_request = fake_pull_request(5, "Fix \u{202E}it");
    pull_request.head_ref_name = "fix".to_string();
    pull_request.is_cross_repository = true;
    let mut details = fake_pull_request_details(pull_request.clone());
    details.head_repository = Some("me/repo".to_string());
    let backend = Arc::new(
        FakeGithubBackend::new()
            .with_pull_request(&id("octo"), pull_request)
            .with_pull_request_details(&id("octo"), details),
    );
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let tab = workspace.update_in(cx, |workspace, window, cx| {
        let tab = cx.new(|cx| GithubView::new(project.clone(), cx));
        workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
        tab
    });
    tab.update(cx, |tab, cx| {
        let session = Session {
            login: "octocat".into(),
            token_source: github::TokenSource::GhCli,
            backend: backend.clone(),
            scopes: Default::default(),
        };
        tab.set_auth(AuthState::SignedIn(session), cx);
    });

    let found = ask(cx)
        .expect("asked once signed in")
        .await
        .expect("the fake answers");
    let found = found.get("fix").expect("the branch has one");
    assert_eq!(found.number, 5);
    assert!(!found.title.contains('\u{202E}'), "{}", found.title);
    assert!(found.title.contains("202E"), "{}", found.title);

    workspace.update_in(cx, |workspace, window, cx| {
        GithubPullRequests.open_pull_request(workspace, repository.clone(), 5, window, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert_eq!(
            workspace.items_of_type::<PullRequestDetailView>(cx).count(),
            1
        );
    });
}
