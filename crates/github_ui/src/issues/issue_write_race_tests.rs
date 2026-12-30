//! Writes that overlap: an edit's save with a triage change, two row writes,
//! and the header that names where an issue's tab writes.

use std::sync::Arc;

use editor::Editor;
use github::{
    Comment, FakeGithubBackend, FakeWrite, GithubBackend, GithubError, IssueState, Label,
    RepositoryId, RepositoryVisibility, StateReason, fake_issue,
};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, Window};
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::github_view::DetailKey;
use crate::github_view_session::{
    SessionAccount, SessionStamp, end_test_session, hold_session, session_ended_message,
    test_session,
};
use crate::issues::issue_detail_writes::EDIT_CONFLICT;
use crate::issues::issues_test_support::{context, init, repository, workspace_window};
use crate::issues::sub_issue_section::sub_issue_write_error;
use crate::issues::{IssueDetailView, IssueList, open_issue_detail};

fn bug() -> Label {
    Label {
        name: "bug".to_string(),
        color: "d73a4a".to_string(),
        description: None,
    }
}

fn fake() -> FakeGithubBackend {
    FakeGithubBackend::new()
        .with_issue(&repository(), fake_issue(1, "First"))
        .with_issue(&repository(), fake_issue(2, "Second"))
        .with_label(&repository(), bug())
}

fn open_detail(
    workspace: &Entity<Workspace>,
    backend: Arc<dyn GithubBackend>,
    key: DetailKey,
    cx: &mut VisualTestContext,
) -> Entity<IssueDetailView> {
    let view = workspace.update_in(cx, |workspace, window, cx| {
        open_issue_detail(workspace, backend, test_session(), key, window, cx)
    });
    cx.run_until_parked();
    view
}

fn key(number: u64) -> DetailKey {
    DetailKey {
        repository: repository(),
        number,
    }
}

fn title_editor(view: &Entity<IssueDetailView>, cx: &mut VisualTestContext) -> Entity<Editor> {
    view.read_with(cx, |view, _| {
        view.edit.as_ref().map(|edit| edit.title.clone())
    })
    .expect("editing")
}

/// A triage write asked for while the title and description are being
/// saved is refused with a reason, not dropped without a word; once the
/// save lands it goes through.
#[gpui::test]
async fn a_triage_write_during_an_edit_save_is_refused_with_a_reason(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    let title = title_editor(&view, cx);
    title.update_in(cx, |editor, window, cx| {
        editor.set_text("Renamed", window, cx)
    });

    view.update_in(cx, |view, window, cx| {
        view.save_edit(cx);
        assert!(
            view.is_busy(),
            "triage controls wait while a save is on its way"
        );
        view.add_label("bug".to_string(), window, cx);
        let error = view.write_error().map(str::to_string);
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("saved")),
            "{error:?}"
        );
    });
    cx.run_until_parked();

    let label_writes = |fake: &FakeGithubBackend| {
        fake.writes()
            .into_iter()
            .filter(|write| matches!(write, FakeWrite::AddLabels(..)))
            .count()
    };
    assert_eq!(label_writes(&fake), 0, "the label was not sent");
    view.read_with(cx, |view, _| {
        assert!(!view.is_saving_edit(), "no stuck “Saving…”");
        assert!(!view.is_editing(), "the save landed");
        assert!(!view.is_busy(), "the controls are enabled again");
        assert_eq!(view.issue().expect("loaded").title, "Renamed");
    });

    view.update_in(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(label_writes(&fake), 1, "after the save, the label goes");
    view.read_with(cx, |view, _| {
        assert_eq!(view.issue().expect("loaded").labels.len(), 1);
    });
}

#[gpui::test]
async fn an_own_triage_write_moves_the_edit_base_forward(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    // GitHub moves `updated_at` on every change, this tab's own included.
    fake.edit_issue(&repository(), 2, |issue| {
        issue.updated_at = "2026-11-02T00:00:00Z".to_string();
    });
    view.update_in(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx)
    });
    cx.run_until_parked();
    let title = title_editor(&view, cx);
    title.update_in(cx, |editor, window, cx| {
        editor.set_text("Renamed", window, cx)
    });

    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.edit_error(), None);
        assert_eq!(
            view.issue().map(|issue| issue.title.as_str()),
            Some("Renamed")
        );
    });
}

fn list_over(backend: Arc<dyn GithubBackend>, cx: &mut VisualTestContext) -> Entity<IssueList> {
    let list = cx.new(|cx| {
        let mut list = IssueList::new(context(backend));
        list.reload(cx);
        list
    });
    cx.run_until_parked();
    list
}

fn row_state(list: &Entity<IssueList>, number: u64, cx: &mut VisualTestContext) -> IssueState {
    list.read_with(cx, |list, _| {
        list.rows()
            .iter()
            .find(|issue| issue.number == number)
            .map(|issue| issue.state)
    })
    .expect("the row is shown")
}

#[gpui::test]
async fn two_row_closes_both_land(cx: &mut TestAppContext) {
    init(cx);
    let (_workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let list = list_over(fake, cx);

    list.update(cx, |list, cx| {
        list.set_issue_state(1, IssueState::Closed, Some(StateReason::Completed), cx);
        list.set_issue_state(2, IssueState::Closed, Some(StateReason::Completed), cx);
    });
    cx.run_until_parked();

    assert_eq!(row_state(&list, 1, cx), IssueState::Closed);
    assert_eq!(row_state(&list, 2, cx), IssueState::Closed);
    assert_eq!(
        list.read_with(cx, |list, _| list.write_error().map(str::to_string)),
        None
    );
}

#[gpui::test]
async fn a_second_write_to_the_same_row_is_refused_while_one_is_pending(cx: &mut TestAppContext) {
    init(cx);
    let (_workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let list = list_over(fake.clone(), cx);

    list.update(cx, |list, cx| {
        list.set_issue_state(1, IssueState::Closed, Some(StateReason::Completed), cx);
        list.set_issue_state(1, IssueState::Open, Some(StateReason::Reopened), cx);
    });
    cx.run_until_parked();

    let sent_for_first = fake
        .writes()
        .iter()
        .filter(|write| matches!(write, FakeWrite::UpdateIssue(_, 1, _)))
        .count();
    assert_eq!(sent_for_first, 1, "the second is not sent");
    assert_eq!(row_state(&list, 1, cx), IssueState::Closed);
    assert_eq!(
        list.read_with(cx, |list, _| list.write_error().map(str::to_string)),
        Some("#1 is still being changed. Try again once it finishes.".to_string())
    );
}

#[gpui::test]
async fn the_detail_header_names_the_issues_own_repository(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let other = RepositoryId::new("attacker", "public").expect("valid");
    let fake = Arc::new(
        fake()
            .with_issue(&other, fake_issue(12, "Elsewhere"))
            .with_repository_visibility(&repository(), RepositoryVisibility::Private)
            .with_repository_visibility(&other, RepositoryVisibility::Public),
    );
    let view = open_detail(
        &workspace,
        fake,
        DetailKey {
            repository: other,
            number: 12,
        },
        cx,
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.target_line()),
        "@octocat → attacker/public (public)"
    );
}

#[gpui::test]
async fn a_failed_header_visibility_read_is_shown_and_retried(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake =
        Arc::new(fake().with_repository_visibility(&repository(), RepositoryVisibility::Private));
    fake.set_failure(Some(GithubError::Network {
        message: "offline".to_string(),
    }));
    let view = open_detail(&workspace, fake.clone(), key(1), cx);
    assert!(view.read_with(cx, |view, _| view.visibility_error().is_some()));

    fake.set_failure(None);
    view.update(cx, |view, cx| view.retry_visibility(cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.visibility_error().is_none());
        assert!(view.target_line().ends_with("→ octo/repo (private)"));
    });
}

/// A sign-out that lands while the save reads the issue again stops the
/// save: the old session sends nothing.
#[gpui::test]
async fn signing_out_while_a_save_reads_the_issue_again_sends_no_update(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    let title = title_editor(&view, cx);
    title.update_in(cx, |editor, window, cx| {
        editor.set_text("Renamed", window, cx)
    });

    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();
    cx.update(|_, cx| end_test_session(cx));
    release.send(()).expect("the read is waiting");
    cx.run_until_parked();

    let updates = fake
        .writes()
        .into_iter()
        .filter(|write| matches!(write, FakeWrite::UpdateIssue(..)))
        .count();
    assert_eq!(updates, 0, "the ended session sent no update");
    view.read_with(cx, |view, _| {
        let edit = view.edit.as_ref().expect("the text being edited stays");
        assert!(!edit.saving, "no stuck “Saving…”");
        assert_eq!(
            edit.error.as_deref(),
            Some(session_ended_message("issue").as_str())
        );
    });
}

fn comment(id: u64) -> Comment {
    Comment {
        id,
        node_id: format!("IC_{id}"),
        author: Some("hubot".to_string()),
        author_avatar_url: None,
        author_is_bot: false,
        body: format!("comment {id}"),
        html_url: format!("https://github.com/octo/repo/issues/2#issuecomment-{id}"),
        created_at: "2026-11-01T00:00:00Z".to_string(),
        updated_at: "2026-11-01T00:00:00Z".to_string(),
    }
}

fn title_of(view: &Entity<IssueDetailView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |view, _| view.issue().expect("loaded").title.clone())
}

/// A Reload asked for before an edit was saved reads the old title; its
/// late answer must not put it back over the saved one.
#[gpui::test]
async fn an_older_reload_does_not_overwrite_a_saved_edit(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    let title = title_editor(&view, cx);
    title.update_in(cx, |editor, window, cx| {
        editor.set_text("Renamed", window, cx)
    });

    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.reload_issue(cx));
    cx.run_until_parked();
    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();
    assert_eq!(title_of(&view, cx), "Renamed");

    // The superseded read may already be gone; either way it must not show.
    release.send(()).ok();
    cx.run_until_parked();
    assert_eq!(title_of(&view, cx), "Renamed", "the saved title stays");
}

/// The same race for a triage write, which shows the issue it read back.
#[gpui::test]
async fn an_older_reload_does_not_overwrite_a_triage_write(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.reload_issue(cx));
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.issue().map(|issue| issue.labels.len())),
        Some(1)
    );

    // The superseded read may already be gone; either way it must not show.
    release.send(()).ok();
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.issue().map(|issue| issue.labels.len())),
        Some(1),
        "the label stays"
    );
}

/// A Reload asked for after the write was sent is the newer answer; the
/// write's read-back, which landed later, must not cover it.
#[gpui::test]
async fn a_read_back_does_not_overwrite_a_newer_reload(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    let release = fake.hold_next_issue_read();
    view.update_in(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx)
    });
    cx.run_until_parked();
    fake.edit_issue(&repository(), 2, |issue| {
        issue.title = "Newer".to_string();
    });
    view.update(cx, |view, cx| view.reload_issue(cx));
    cx.run_until_parked();
    assert_eq!(title_of(&view, cx), "Newer");

    release.send(()).expect("the read-back is waiting");
    cx.run_until_parked();
    assert_eq!(
        title_of(&view, cx),
        "Newer",
        "the older read-back is dropped"
    );
    view.read_with(cx, |view, _| {
        assert!(!view.is_busy(), "the controls are enabled again");
    });
}

/// Two writes asked for together: the second is not sent, and the user is
/// told why instead of nothing happening.
#[gpui::test]
async fn a_write_asked_for_during_another_says_it_is_still_being_saved(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    view.update_in(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx);
        view.add_assignees(vec!["octocat".to_string()], None, window, cx);
        let error = view.write_error().map(str::to_string);
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("still being saved")),
            "{error:?}"
        );
    });
    cx.run_until_parked();
    assert_eq!(fake.writes().len(), 1, "only the first was sent");
    assert_eq!(
        view.read_with(cx, |view, _| view.write_error().map(str::to_string)),
        None,
        "the refusal is not left on screen once the first write has landed"
    );
}

/// A comment sent while the comments are being read again is kept: the
/// older read did not have it.
#[gpui::test]
async fn a_comment_sent_during_a_comments_reload_is_not_lost(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake().with_comment(&repository(), 2, comment(1)));
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    let release = fake.hold_next_comment_list();
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    let editor = view.update_in(cx, |view, window, cx| view.comment_editor(window, cx));
    editor.update_in(cx, |editor, window, cx| editor.set_text("mine", window, cx));
    view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
    cx.run_until_parked();

    // The superseded read may already be gone; either way it must not show.
    release.send(()).ok();
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        let bodies = view
            .comments()
            .map(|comment| comment.body.clone())
            .collect::<Vec<_>>();
        assert_eq!(bodies, vec!["comment 1".to_string(), "mine".to_string()]);
        assert!(!view.loading_comments, "no stuck “loading”");
    });
}

/// With older comments still unread, the new one would sit before them;
/// it is said to come later and shows in its place once they are read.
#[gpui::test]
async fn a_comment_sent_with_unread_pages_takes_its_place_when_they_are_read(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(
        fake()
            .with_page_size(1)
            .with_comment(&repository(), 2, comment(1))
            .with_comment(&repository(), 2, comment(2)),
    );
    let view = open_detail(&workspace, fake, key(2), cx);
    assert!(view.read_with(cx, |view, _| view.has_more_comments()));

    let editor = view.update_in(cx, |view, window, cx| view.comment_editor(window, cx));
    editor.update_in(cx, |editor, window, cx| editor.set_text("mine", window, cx));
    view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.comments().count(), 1, "not put before comment 2");
        assert!(
            view.write_notice().is_some(),
            "the user is told where it went"
        );
    });

    for _ in 0..2 {
        view.update(cx, |view, cx| view.load_more_comments(cx));
        cx.run_until_parked();
    }
    view.read_with(cx, |view, _| {
        let bodies = view
            .comments()
            .map(|comment| comment.body.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            bodies,
            vec![
                "comment 1".to_string(),
                "comment 2".to_string(),
                "mine".to_string()
            ]
        );
    });
}

/// A Reload dropped for a newer answer must not take the own-write refresh
/// with it: that read is what moves an open edit's base forward.
#[gpui::test]
async fn dropping_older_reloads_keeps_the_own_write_refresh_alive(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    fake.edit_issue(&repository(), 2, |issue| {
        issue.updated_at = "2026-11-02T00:00:00Z".to_string();
    });
    let release = fake.hold_next_issue_read();
    let editor = view.update_in(cx, |view, window, cx| view.comment_editor(window, cx));
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("hello", window, cx)
    });
    view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
    cx.run_until_parked();

    view.update(cx, |view, _| {
        view.supersede_issue_reads();
    });
    release.send(()).ok();
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        let edit = view.edit.as_ref().expect("still editing");
        assert_eq!(edit.base_updated_at, "2026-11-02T00:00:00Z");
    });
}

/// "Load more" on its way when a comment is sent: its page is added to the
/// ones shown, and the sent comment comes last, instead of the first page
/// replacing everything.
#[gpui::test]
async fn a_comment_sent_during_load_more_keeps_the_pages_already_read(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(
        fake()
            .with_page_size(2)
            .with_comment(&repository(), 2, comment(1))
            .with_comment(&repository(), 2, comment(2))
            .with_comment(&repository(), 2, comment(3)),
    );
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    assert!(view.read_with(cx, |view, _| view.has_more_comments()));

    let release = fake.hold_next_comment_list();
    view.update(cx, |view, cx| view.load_more_comments(cx));
    cx.run_until_parked();
    let editor = view.update_in(cx, |view, window, cx| view.comment_editor(window, cx));
    editor.update_in(cx, |editor, window, cx| editor.set_text("mine", window, cx));
    view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
    cx.run_until_parked();

    release.send(()).ok();
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        let bodies = view
            .comments()
            .map(|comment| comment.body.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            bodies,
            vec![
                "comment 1".to_string(),
                "comment 2".to_string(),
                "comment 3".to_string(),
                "mine".to_string()
            ]
        );
        assert!(!view.loading_comments, "no stuck “loading”");
    });
}

/// Commenting moves the issue's `updated_at` on GitHub; a description being
/// edited must not take that for someone else's change.
#[gpui::test]
async fn an_own_comment_moves_the_edit_base_forward(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    view.update_in(cx, |view, window, cx| view.start_editing(window, cx));
    fake.edit_issue(&repository(), 2, |issue| {
        issue.updated_at = "2026-11-02T00:00:00Z".to_string();
    });
    let editor = view.update_in(cx, |view, window, cx| view.comment_editor(window, cx));
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("hello", window, cx)
    });
    view.update_in(cx, |view, window, cx| view.send_comment(window, cx));
    cx.run_until_parked();
    let title = title_editor(&view, cx);
    title.update_in(cx, |editor, window, cx| {
        editor.set_text("Renamed", window, cx)
    });

    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert_eq!(view.edit_error(), None);
        assert_eq!(
            view.issue().map(|issue| issue.title.as_str()),
            Some("Renamed")
        );
    });
}

/// A list row's close or reopen is a write like any other: once the session
/// is over the old backend sends nothing.
#[gpui::test]
async fn a_row_write_after_signing_out_sends_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (_workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let list = list_over(fake.clone(), cx);
    cx.update(|_, cx| end_test_session(cx));

    list.update(cx, |list, cx| {
        list.set_issue_state(1, IssueState::Closed, Some(StateReason::Completed), cx)
    });
    cx.run_until_parked();

    assert!(fake.writes().is_empty(), "nothing was sent");
    assert_eq!(row_state(&list, 1, cx), IssueState::Open);
    let error = list.read_with(cx, |list, _| list.write_error().map(str::to_string));
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("Signed out")),
        "{error:?}"
    );
}

/// The tab's menus offer every label and milestone, not the first page.
#[gpui::test]
async fn the_tab_reads_every_page_of_labels_and_milestones(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let repository = repository();
    let fake = (1..=5).fold(fake().with_page_size(2), |fake, number| {
        fake.with_label(
            &repository,
            Label {
                name: format!("label-{number}"),
                color: "d73a4a".to_string(),
                description: None,
            },
        )
        .with_milestone(
            &repository,
            github::Milestone {
                number,
                title: format!("v{number}"),
                is_open: true,
                due_on: None,
            },
        )
    });
    let view = open_detail(&workspace, Arc::new(fake), key(2), cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.labels.len(), 6, "bug and the five more");
        assert_eq!(view.milestones.len(), 5);
        assert_eq!(view.options_note(), None);
    });
}

#[gpui::test]
async fn the_tab_stops_at_the_page_limit_and_says_so(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let repository = repository();
    let fake = (1..=12).fold(fake().with_page_size(1), |fake, number| {
        fake.with_label(
            &repository,
            Label {
                name: format!("label-{number}"),
                color: "d73a4a".to_string(),
                description: None,
            },
        )
    });
    let view = open_detail(&workspace, Arc::new(fake), key(2), cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.labels.len(), 10);
        let note = view.options_note();
        assert!(
            note.as_deref()
                .is_some_and(|note| note.contains("first 10")),
            "{note:?}"
        );
    });
}

/// Opens `view`'s issue again once the sign-in it was opened under is over
/// and another holds, as "Reopen" does.
fn reopen_under_a_new_sign_in(
    workspace: &Entity<Workspace>,
    view: &Entity<IssueDetailView>,
    backend: Arc<dyn GithubBackend>,
    cx: &mut VisualTestContext,
) -> Entity<IssueDetailView> {
    let account = SessionAccount {
        login: "hubot".into(),
        token: None,
    };
    let session = SessionStamp::new(view.entity_id(), account);
    cx.update(|_, cx| {
        end_test_session(cx);
        hold_session(view.entity_id(), session.clone(), cx);
    });
    let key = view.read_with(cx, |view, _| view.key().clone());
    let again = workspace.update_in(cx, |workspace, window, cx| {
        open_issue_detail(workspace, backend, session, key, window, cx)
    });
    cx.run_until_parked();
    again
}

fn write_a_comment_and_an_edit(view: &Entity<IssueDetailView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        let comment = view.comment_editor(window, cx);
        comment.update(cx, |editor, cx| {
            editor.set_text("half a comment", window, cx)
        });
        view.start_editing(window, cx);
        let edit = view.edit.as_ref().expect("the edit is open");
        let (title, body) = (edit.title.clone(), edit.body.clone());
        title.update(cx, |editor, cx| editor.set_text("My title", window, cx));
        body.update(cx, |editor, cx| {
            editor.set_text("My description", window, cx)
        });
    });
}

fn written(view: &Entity<IssueDetailView>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
    view.read_with(cx, |view, cx| {
        let text = |editor: Option<&Entity<Editor>>| editor.map(|editor| editor.read(cx).text(cx));
        vec![
            text(view.comment_editor.as_ref()),
            text(view.edit.as_ref().map(|edit| &edit.title)),
            text(view.edit.as_ref().map(|edit| &edit.body)),
        ]
    })
}

/// A token is refused while a long comment is being written. Opening the
/// issue again under the new sign-in must not be what loses the text.
#[gpui::test]
async fn what_was_being_written_outlasts_a_change_of_the_sign_in(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    write_a_comment_and_an_edit(&view, cx);
    // Someone else's change lands before the new tab reads the issue.
    fake.edit_issue(&repository(), 2, |issue| {
        issue.title = "Theirs".to_string();
        issue.updated_at = "2026-11-02T00:00:00Z".to_string();
    });

    let again = reopen_under_a_new_sign_in(&workspace, &view, fake.clone(), cx);
    assert_ne!(again, view, "the old tab holds the old sign-in");
    assert_eq!(
        written(&again, cx),
        [
            Some("half a comment".to_string()),
            Some("My title".to_string()),
            Some("My description".to_string()),
        ]
    );

    // The edit still knows the version it was started from.
    again.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();
    assert!(fake.writes().is_empty(), "their change is not overwritten");
    again.read_with(cx, |view, _| {
        assert_eq!(view.edit_error(), Some(EDIT_CONFLICT));
    });
    assert_eq!(
        written(&again, cx)[1..],
        [
            Some("My title".to_string()),
            Some("My description".to_string())
        ]
    );
}

#[gpui::test]
async fn a_tab_with_nothing_written_is_replaced_by_an_empty_one(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    let again = reopen_under_a_new_sign_in(&workspace, &view, fake, cx);
    assert_ne!(again, view);
    again.read_with(cx, |view, _| {
        assert!(!view.is_editing(), "no edit is opened that nobody began");
        assert_eq!(view.edit_error(), None);
    });
}

/// A save on its way when the sign-in ended is waited for in its own tab:
/// taken over while it may still land, the same text could be saved twice.
#[gpui::test]
async fn a_tab_whose_save_is_on_its_way_is_not_replaced(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    write_a_comment_and_an_edit(&view, cx);
    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();

    let kept = reopen_under_a_new_sign_in(&workspace, &view, fake.clone(), cx);
    assert_eq!(kept, view, "the save is still on its way");
    assert_eq!(detail_tab_count(&workspace, cx), 1);

    release.send(()).ok();
    cx.run_until_parked();
    assert!(fake.writes().is_empty(), "the ended sign-in saves nothing");
    let again = reopen_under_a_new_sign_in(&workspace, &view, fake.clone(), cx);
    assert_ne!(again, view, "nothing is on its way any more");
    assert_eq!(detail_tab_count(&workspace, cx), 1);
    assert_eq!(
        written(&again, cx),
        [
            Some("half a comment".to_string()),
            Some("My title".to_string()),
            Some("My description".to_string()),
        ]
    );
    again.read_with(cx, |view, _| {
        assert_eq!(
            view.edit_error(),
            None,
            "the old tab's error is about the old sign-in"
        );
    });
}

fn detail_tab_count(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<IssueDetailView>(cx).count()
    })
}

/// Does `write` in the issue's tab and closes the tab in the same turn, so
/// nothing the tab started has run by the time it is gone.
fn close_the_tab_after(
    workspace: &Entity<Workspace>,
    view: Entity<IssueDetailView>,
    cx: &mut VisualTestContext,
    write: impl FnOnce(&mut IssueDetailView, &mut Window, &mut gpui::Context<IssueDetailView>),
) {
    let closed = view.downgrade();
    workspace.update_in(cx, move |workspace, window, cx| {
        view.update(cx, |view, cx| write(view, window, cx));
        let pane = workspace.pane_for(&view).expect("the tab is in a pane");
        pane.update(cx, |pane, cx| {
            pane.remove_item(view.entity_id(), false, false, window, cx)
        });
    });
    cx.update(|_, _| {});
    assert!(closed.upgrade().is_none(), "the closed tab is let go");
}

fn send_a_comment(
    view: &mut IssueDetailView,
    window: &mut Window,
    cx: &mut gpui::Context<IssueDetailView>,
) {
    let editor = view.comment_editor(window, cx);
    editor.update(cx, |editor, cx| editor.set_text("On my way", window, cx));
    view.send_comment(window, cx);
}

fn said(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<NotificationId> {
    workspace.read_with(cx, |workspace, _| workspace.notification_ids())
}

fn notice(message: String) -> NotificationId {
    NotificationId::named(message.into())
}

#[gpui::test]
async fn closing_the_tab_does_not_drop_a_comment_that_was_sent(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);

    close_the_tab_after(&workspace, view, cx, send_a_comment);
    cx.run_until_parked();

    assert_eq!(
        fake.writes(),
        [FakeWrite::AddComment(
            repository(),
            2,
            "On my way".to_string()
        )]
    );
    assert!(said(&workspace, cx).is_empty(), "nothing went wrong");
}

#[gpui::test]
async fn closing_the_tab_does_not_drop_a_save_still_being_checked(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    write_a_comment_and_an_edit(&view, cx);
    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();

    close_the_tab_after(&workspace, view, cx, |_, _, _| {});
    release.send(()).ok();
    cx.run_until_parked();

    let writes = fake.writes();
    let [FakeWrite::UpdateIssue(_, 2, update)] = writes.as_slice() else {
        panic!("the save and nothing else: {writes:?}");
    };
    assert_eq!(update.title.as_deref(), Some("My title"));
    assert_eq!(update.body.as_deref(), Some("My description"));
}

#[gpui::test]
async fn what_a_closed_tabs_writes_could_not_do_is_said(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    let error = GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    };
    fake.set_failure(Some(error.clone()));

    close_the_tab_after(&workspace, view, cx, |view, window, cx| {
        send_a_comment(view, window, cx);
        view.add_label("bug".to_string(), window, cx);
    });
    cx.run_until_parked();

    let said = said(&workspace, cx);
    for message in [
        format!("octo/repo#2: Could not send the comment: {error}"),
        format!("octo/repo#2: {error:#}"),
    ] {
        assert!(
            said.contains(&notice(message.clone())),
            "{message}: {said:?}"
        );
    }
}

#[gpui::test]
async fn a_save_that_cannot_go_ahead_is_said_once_the_tab_is_closed(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());

    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    write_a_comment_and_an_edit(&view, cx);
    fake.edit_issue(&repository(), 2, |issue| {
        issue.updated_at = "2026-11-02T00:00:00Z".to_string();
    });
    close_the_tab_after(&workspace, view, cx, |view, _, cx| view.save_edit(cx));
    cx.run_until_parked();
    assert_eq!(
        said(&workspace, cx),
        [notice(
            "octo/repo#2: Not saved: someone changed this issue on GitHub after you started \
             editing."
                .to_string()
        )]
    );

    let view = open_detail(&workspace, fake.clone(), key(1), cx);
    write_a_comment_and_an_edit(&view, cx);
    let release = fake.hold_next_issue_read();
    view.update(cx, |view, cx| view.save_edit(cx));
    cx.run_until_parked();
    close_the_tab_after(&workspace, view, cx, |_, _, _| {});
    cx.update(|_, cx| end_test_session(cx));
    release.send(()).ok();
    cx.run_until_parked();
    let message = format!(
        "octo/repo#1: Could not save: {}",
        session_ended_message("issue")
    );
    let said = said(&workspace, cx);
    assert!(said.contains(&notice(message)), "{said:?}");
    assert!(fake.writes().is_empty(), "neither save went out");
}

/// The tab is there to show it, so it is said nowhere else.
#[gpui::test]
async fn a_failed_write_of_an_open_tab_is_said_in_the_tab_only(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    fake.set_failure(Some(GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    }));

    view.update_in(cx, |view, window, cx| {
        send_a_comment(view, window, cx);
        view.add_label("bug".to_string(), window, cx);
    });
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        assert!(view.comment_error().is_some());
        assert!(view.write_error().is_some());
    });
    assert!(said(&workspace, cx).is_empty());
}

/// Does `write` in the tab and, in the same turn, opens the issue again under
/// another sign-in: the tab waits for the answer, and only until then.
async fn a_tab_is_kept_while(
    cx: &mut TestAppContext,
    write: impl FnOnce(&mut IssueDetailView, &mut Window, &mut gpui::Context<IssueDetailView>),
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    let account = SessionAccount {
        login: "hubot".into(),
        token: None,
    };
    let session = SessionStamp::new(view.entity_id(), account);

    let again = workspace.update_in(cx, |workspace, window, cx| {
        view.update(cx, |view, cx| write(view, window, cx));
        end_test_session(cx);
        hold_session(view.entity_id(), session.clone(), cx);
        open_issue_detail(workspace, fake.clone(), session, key(2), window, cx)
    });
    assert_eq!(again, view, "the write is still on its way");
    cx.run_until_parked();
    assert_eq!(fake.writes().len(), 1, "{:?}", fake.writes());

    let again = reopen_under_a_new_sign_in(&workspace, &view, fake, cx);
    assert_ne!(again, view, "answered, nothing is waited for");
}

#[gpui::test]
async fn a_tab_whose_triage_write_is_on_its_way_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, window, cx| {
        view.add_label("bug".to_string(), window, cx)
    })
    .await;
}

#[gpui::test]
async fn a_tab_whose_sub_issue_write_is_on_its_way_is_not_replaced(cx: &mut TestAppContext) {
    a_tab_is_kept_while(cx, |view, _, cx| {
        view.add_sub_issue(fake_issue(1, "First"), cx)
    })
    .await;
}

#[gpui::test]
async fn what_a_closed_tabs_sub_issue_writes_could_not_do_is_said(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(fake());
    let too_deep = GithubError::Rejected {
        message: "Sub-issue would exceed the depth limit".to_string(),
    };
    let forbidden = GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    };

    let view = open_detail(&workspace, fake.clone(), key(2), cx);
    fake.set_failure(Some(too_deep.clone()));
    close_the_tab_after(&workspace, view, cx, |view, _, cx| {
        view.add_sub_issue(fake_issue(1, "First"), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        said(&workspace, cx),
        [notice(format!(
            "octo/repo#2: {}",
            sub_issue_write_error(&too_deep)
        ))]
    );

    fake.set_failure(None);
    let view = open_detail(&workspace, fake.clone(), key(1), cx);
    fake.set_failure(Some(forbidden.clone()));
    close_the_tab_after(&workspace, view, cx, |view, _, cx| {
        view.set_parent(fake_issue(2, "Second"), cx)
    });
    cx.run_until_parked();
    let message = format!("octo/repo#1: {forbidden:#}");
    let said = said(&workspace, cx);
    assert!(
        said.contains(&notice(message.clone())),
        "{message}: {said:?}"
    );
}

/// Sent again from the new tab without a word, a comment GitHub may have all
/// the same would be posted twice.
#[gpui::test]
async fn a_comment_that_may_have_been_posted_says_so_in_the_new_tab_too(cx: &mut TestAppContext) {
    let lost = GithubError::OutcomeUnknown {
        message: "no answer".to_string(),
    };
    let refused = GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    };
    for (failure, is_in_doubt) in [(lost, true), (refused, false)] {
        init(cx);
        let (workspace, cx) = workspace_window(cx).await;
        let fake = Arc::new(fake());
        let view = open_detail(&workspace, fake.clone(), key(2), cx);
        fake.set_failure(Some(failure));
        view.update_in(cx, send_a_comment);
        cx.run_until_parked();
        fake.set_failure(None);
        let shown = view.read_with(cx, |view, _| view.comment_error().map(str::to_string));
        assert!(shown.is_some());

        let again = reopen_under_a_new_sign_in(&workspace, &view, fake.clone(), cx);
        assert_ne!(again, view);
        assert_eq!(
            again.read_with(cx, |view, _| view.comment_error().map(str::to_string)),
            shown.filter(|_| is_in_doubt)
        );
    }
}

/// Only GitHub having the comment settles whether the lost first try posted
/// it.
#[gpui::test]
async fn a_comments_doubt_outlasts_a_retry_that_does_not_go_through(cx: &mut TestAppContext) {
    let refused = GithubError::Forbidden {
        message: "Resource not accessible".to_string(),
    };
    for retry_failure in [Some(refused), None] {
        init(cx);
        let (workspace, cx) = workspace_window(cx).await;
        let fake = Arc::new(fake());
        let view = open_detail(&workspace, fake.clone(), key(2), cx);
        let comment_error = |view: &Entity<IssueDetailView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.comment_error().map(str::to_string))
        };
        fake.set_failure(Some(GithubError::OutcomeUnknown {
            message: "no answer".to_string(),
        }));
        view.update_in(cx, send_a_comment);
        cx.run_until_parked();
        let warning = comment_error(&view, cx).expect("the reason is shown");
        fake.set_failure(retry_failure.clone());
        view.update_in(cx, send_a_comment);
        cx.run_until_parked();
        fake.set_failure(None);
        let is_sent = retry_failure.is_none();
        if is_sent {
            view.update_in(cx, |view, window, cx| {
                let editor = view.comment_editor(window, cx);
                editor.update(cx, |editor, cx| {
                    editor.set_text("Another thought", window, cx)
                });
            });
        }
        let shown = comment_error(&view, cx);

        let again = reopen_under_a_new_sign_in(&workspace, &view, fake.clone(), cx);
        assert_ne!(again, view);
        assert_eq!(
            comment_error(&again, cx),
            (!is_sent).then(|| warning.clone()),
            "sent: {is_sent}"
        );
        match shown {
            Some(shown) => {
                assert!(!is_sent, "{shown}");
                assert!(shown.contains("Resource not accessible"), "{shown}");
                assert!(shown.contains(&warning), "{shown}");
            }
            None => assert!(is_sent, "the reason is shown"),
        }
    }
}
