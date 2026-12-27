//! Drafts, auto-merge, the merge queue and stacks in a pull request's tab.

use std::sync::Arc;

use github::{
    AutoMerge, FakeGithubBackend, FakeWrite, GithubError, MergeMethod, MergeStateStatus, Mergeable,
    PullRequestDetails,
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use workspace::Workspace;

use super::pull_request_tests::{details, open};
use crate::github_view_session::{end_test_session, session_ended_message};
use crate::issues::issues_test_support::{init, repository, workspace_window};
use crate::pull_requests::{
    MergeAvailability, MergeDialog, MergeMode, MergePhase, PullRequestDetailView,
    merge_availability,
};

fn fake_with(details: PullRequestDetails) -> Arc<FakeGithubBackend> {
    Arc::new(FakeGithubBackend::new().with_pull_request_details(&repository(), details))
}

fn draft() -> PullRequestDetails {
    let mut details = details(7);
    details.pull_request.is_draft = true;
    details.merge_state_status = MergeStateStatus::Draft;
    details
}

/// Blocked by checks, with auto-merge on offer.
fn waiting_for_checks() -> PullRequestDetails {
    let mut details = details(7);
    details.merge_state_status = MergeStateStatus::Blocked;
    details.viewer_can_enable_auto_merge = true;
    details
}

fn with_queue() -> PullRequestDetails {
    let mut details = details(7);
    details.is_merge_queue_enabled = true;
    details
}

fn head() -> String {
    details(7).pull_request.head_ref_oid
}

fn lost() -> GithubError {
    GithubError::OutcomeUnknown {
        message: "no answer".to_string(),
    }
}

fn refused() -> GithubError {
    GithubError::Rejected {
        message: "Protected branch rules not configured".to_string(),
    }
}

fn act(
    view: &Entity<PullRequestDetailView>,
    cx: &mut VisualTestContext,
    action: fn(&mut PullRequestDetailView, &mut gpui::Context<PullRequestDetailView>),
) {
    view.update(cx, action);
    cx.run_until_parked();
}

fn shown<T>(
    view: &Entity<PullRequestDetailView>,
    cx: &mut VisualTestContext,
    read: impl FnOnce(&PullRequestDetails) -> T,
) -> T {
    view.read_with(cx, |view, _| {
        read(view.details().expect("the details were read"))
    })
}

fn lifecycle_error(
    view: &Entity<PullRequestDetailView>,
    cx: &mut VisualTestContext,
) -> Option<String> {
    view.read_with(cx, |view, _| view.lifecycle_error().map(str::to_string))
}

fn ask(
    view: &Entity<PullRequestDetailView>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<MergeDialog> {
    view.update_in(cx, |view, window, cx| view.request_merge(window, cx));
    cx.run_until_parked();
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<MergeDialog>(cx)
        })
        .expect("the dialog opened")
}

fn confirm(dialog: &Entity<MergeDialog>, cx: &mut VisualTestContext) -> MergePhase {
    dialog.update(cx, |dialog, cx| dialog.confirm(cx));
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| dialog.phase().clone())
}

#[gpui::test]
async fn a_draft_is_marked_ready_and_turned_back(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);

    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert!(!shown(&view, cx, |details| details.pull_request.is_draft));
    act(&view, cx, PullRequestDetailView::convert_to_draft);
    assert!(shown(&view, cx, |details| details.pull_request.is_draft));
    assert_eq!(
        fake.writes(),
        vec![
            FakeWrite::SetPullRequestDraft("PR_7".to_string(), false),
            FakeWrite::SetPullRequestDraft("PR_7".to_string(), true),
        ]
    );
}

#[gpui::test]
async fn who_may_not_edit_a_pull_request_sends_no_draft_change(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let mut details = draft();
    details.viewer_can_update = false;
    let fake = fake_with(details);
    let view = open(&workspace, fake.clone(), 7, cx);
    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes(), Vec::new());
}

#[gpui::test]
async fn a_refused_change_says_why_and_can_be_asked_again(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);
    fake.fail_next_lifecycle_write(refused());

    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    let error = lifecycle_error(&view, cx).expect("the refusal is shown");
    assert!(error.contains("Protected branch"), "{error}");
    assert!(shown(&view, cx, |details| details.pull_request.is_draft));

    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes().len(), 2);
    assert_eq!(lifecycle_error(&view, cx), None);
}

#[gpui::test]
async fn a_lost_answer_reads_the_pull_request_again_before_anything_else_is_sent(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);
    fake.fail_next_lifecycle_write_after_applying(lost());
    let release = fake.hold_next_pull_request_details();

    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    let error = lifecycle_error(&view, cx).expect("said to be unclear");
    assert!(error.contains("may already have applied"), "{error}");
    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes().len(), 1, "not sent again while unread");

    release.send(()).expect("the read is waiting");
    cx.run_until_parked();
    assert!(!shown(&view, cx, |details| details.pull_request.is_draft));
}

#[gpui::test]
async fn a_lost_answer_that_cannot_be_read_back_keeps_writes_off_until_it_is(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);
    fake.fail_next_lifecycle_write_after_applying(lost());
    let release = fake.hold_next_lifecycle_write();
    view.update(cx, |view, cx| view.mark_ready_for_review(cx));
    cx.run_until_parked();
    fake.set_failure(Some(GithubError::NotFound));
    release.send(()).expect("the write is waiting");
    cx.run_until_parked();

    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes().len(), 1, "the stale page offers nothing");

    fake.set_failure(None);
    act(&view, cx, PullRequestDetailView::reload);
    act(&view, cx, PullRequestDetailView::convert_to_draft);
    assert_eq!(fake.writes().len(), 2);
}

#[gpui::test]
async fn a_second_click_while_a_change_is_on_its_way_sends_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);
    let release = fake.hold_next_lifecycle_write();
    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    act(&view, cx, PullRequestDetailView::reload);
    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes().len(), 1);
    release.send(()).expect("the write is waiting");
    cx.run_until_parked();
}

#[test]
fn auto_merge_is_offered_only_where_github_offers_it() {
    let MergeAvailability::WhenChecksPass { reason, options } =
        merge_availability(&waiting_for_checks())
    else {
        panic!("blocked with auto-merge on offer");
    };
    assert_eq!(reason, "Required reviews or checks are not satisfied.");
    assert_eq!(options.methods.len(), 3);
    assert!(!options.offers_branch_deletion);

    let mut unstable = details(7);
    unstable.merge_state_status = MergeStateStatus::Unstable;
    unstable.viewer_can_enable_auto_merge = true;
    assert!(matches!(
        merge_availability(&unstable),
        MergeAvailability::Available(options) if options.offers_auto_merge
    ));

    let mut already_on = waiting_for_checks();
    already_on.auto_merge = Some(AutoMerge {
        method: Some(MergeMethod::Merge),
        enabled_by: None,
    });
    assert!(matches!(
        merge_availability(&already_on),
        MergeAvailability::Unavailable(_)
    ));

    let mut conflicting = waiting_for_checks();
    conflicting.mergeable = Mergeable::Conflicting;
    assert!(matches!(
        merge_availability(&conflicting),
        MergeAvailability::Unavailable(_)
    ));

    let mut queued_draft = with_queue();
    queued_draft.pull_request.is_draft = true;
    assert!(matches!(
        merge_availability(&queued_draft),
        MergeAvailability::Unavailable(_)
    ));
}

#[gpui::test]
async fn auto_merge_is_turned_on_at_the_head_shown_and_off_again(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(waiting_for_checks());
    let view = open(&workspace, fake.clone(), 7, cx);
    let dialog = ask(&view, &workspace, cx);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.mode()),
        MergeMode::WhenChecksPass
    );
    assert_eq!(fake.writes(), Vec::new(), "asking sends nothing");
    dialog.update(cx, |dialog, cx| {
        dialog.set_when_checks_pass(false, cx);
        dialog.set_method(MergeMethod::Squash, cx);
    });
    assert_eq!(confirm(&dialog, cx), MergePhase::AutoMergeEnabled);
    assert_eq!(
        shown(&view, cx, |details| details.auto_merge.clone()),
        Some(AutoMerge {
            method: Some(MergeMethod::Squash),
            enabled_by: Some("octocat".to_string())
        })
    );

    act(&view, cx, PullRequestDetailView::turn_off_auto_merge);
    assert_eq!(shown(&view, cx, |details| details.auto_merge.clone()), None);
    assert_eq!(
        fake.writes(),
        vec![
            FakeWrite::EnableAutoMerge("PR_7".to_string(), MergeMethod::Squash, head()),
            FakeWrite::DisableAutoMerge("PR_7".to_string()),
        ]
    );
}

#[gpui::test]
async fn a_mergeable_pull_request_can_still_be_left_to_merge_when_checks_pass(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let mut unstable = details(7);
    unstable.merge_state_status = MergeStateStatus::Unstable;
    unstable.viewer_can_enable_auto_merge = true;
    let fake = fake_with(unstable);
    let view = open(&workspace, fake.clone(), 7, cx);
    let dialog = ask(&view, &workspace, cx);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.mode()),
        MergeMode::Now
    );
    dialog.update(cx, |dialog, cx| {
        dialog.set_delete_branch(true, cx);
        dialog.set_when_checks_pass(true, cx);
    });
    assert_eq!(confirm(&dialog, cx), MergePhase::AutoMergeEnabled);
    assert_eq!(
        fake.writes(),
        vec![FakeWrite::EnableAutoMerge(
            "PR_7".to_string(),
            MergeMethod::Merge,
            head()
        )],
        "nothing is merged or deleted now"
    );
}

#[gpui::test]
async fn a_refused_or_unanswered_auto_merge_says_which_it_is(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(waiting_for_checks());
    let view = open(&workspace, fake.clone(), 7, cx);

    fake.fail_next_lifecycle_write(refused());
    let dialog = ask(&view, &workspace, cx);
    assert!(matches!(confirm(&dialog, cx), MergePhase::Failed(_)));
    dialog.update(cx, |dialog, cx| dialog.cancel(cx));
    cx.run_until_parked();

    fake.fail_next_lifecycle_write_after_applying(lost());
    let dialog = ask(&view, &workspace, cx);
    assert!(matches!(confirm(&dialog, cx), MergePhase::Unclear(_)));
    assert!(
        shown(&view, cx, |details| details.auto_merge.is_some()),
        "the tab read it again"
    );
}

#[gpui::test]
async fn a_head_that_moved_gets_no_auto_merge_and_no_queue_place(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    for details in [waiting_for_checks(), with_queue()] {
        let fake = fake_with(details);
        let view = open(&workspace, fake.clone(), 7, cx);
        let dialog = ask(&view, &workspace, cx);
        fake.push_to_pull_request(&repository(), 7, "pushed");
        assert_eq!(confirm(&dialog, cx), MergePhase::HeadChanged);
        assert_eq!(fake.writes(), Vec::new());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.hide_modal(window, cx);
            if let Some(item) = workspace.active_item(cx) {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.remove_item(item.item_id(), false, false, window, cx)
                });
            }
        });
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_pull_request_joins_the_merge_queue_shows_its_place_and_leaves(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(with_queue());
    let view = open(&workspace, fake.clone(), 7, cx);
    let dialog = ask(&view, &workspace, cx);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.mode()),
        MergeMode::Queue
    );
    assert_eq!(fake.writes(), Vec::new(), "asking sends nothing");
    assert_eq!(confirm(&dialog, cx), MergePhase::AddedToQueue);
    assert_eq!(
        shown(&view, cx, |details| details
            .merge_queue_entry
            .as_ref()
            .map(|entry| entry.position)),
        Some(1)
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.merge_availability()),
        Some(MergeAvailability::Queued)
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("github-pr-queue-remove").is_some());

    act(&view, cx, PullRequestDetailView::remove_from_merge_queue);
    assert!(!shown(&view, cx, |details| details.is_in_merge_queue));
    assert_eq!(
        fake.writes(),
        vec![
            FakeWrite::EnqueuePullRequest("PR_7".to_string(), head()),
            FakeWrite::DequeuePullRequest("PR_7".to_string()),
        ]
    );
}

fn on_branches(number: u64, head_branch: &str, base_branch: &str) -> PullRequestDetails {
    let mut details = details(number);
    details.pull_request.head_ref_name = head_branch.to_string();
    details.pull_request.base_ref_name = base_branch.to_string();
    details
}

fn stacked_numbers(
    view: &Entity<PullRequestDetailView>,
    cx: &mut VisualTestContext,
) -> Option<(Vec<u64>, Vec<u64>)> {
    view.read_with(cx, |view, _| {
        view.stack().map(|stack| {
            (
                stack.below.iter().map(|entry| entry.number).collect(),
                stack.above.iter().map(|entry| entry.number).collect(),
            )
        })
    })
}

#[gpui::test]
async fn a_stacked_pull_request_names_its_neighbours(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = Arc::new(
        FakeGithubBackend::new()
            .with_pull_request_details(&repository(), on_branches(1, "one", "main"))
            .with_pull_request_details(&repository(), on_branches(2, "two", "one"))
            .with_pull_request_details(&repository(), on_branches(3, "three", "two"))
            .with_pull_request_details(&repository(), on_branches(4, "main", "release")),
    );
    let middle = open(&workspace, fake.clone(), 2, cx);
    assert_eq!(stacked_numbers(&middle, cx), Some((vec![1], vec![3])));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("github-pr-stack").is_some());

    // A pull request from the default branch to the base is not what the
    // bottom of a stack is built on.
    let bottom = open(&workspace, fake, 1, cx);
    assert_eq!(stacked_numbers(&bottom, cx), Some((vec![], vec![2])));
}

#[gpui::test]
async fn an_ended_session_changes_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(draft());
    let view = open(&workspace, fake.clone(), 7, cx);
    cx.update(|_, cx| end_test_session(cx));
    act(&view, cx, PullRequestDetailView::mark_ready_for_review);
    assert_eq!(fake.writes(), Vec::new());
    assert_eq!(
        lifecycle_error(&view, cx),
        Some(session_ended_message("pull request"))
    );
}

#[gpui::test]
async fn a_queue_place_github_refuses_is_said_in_the_dialog(cx: &mut TestAppContext) {
    init(cx);
    let (workspace, cx) = workspace_window(cx).await;
    let fake = fake_with(with_queue());
    let view = open(&workspace, fake.clone(), 7, cx);
    fake.fail_next_lifecycle_write(refused());
    let dialog = ask(&view, &workspace, cx);
    assert!(matches!(confirm(&dialog, cx), MergePhase::Failed(_)));
    assert!(!shown(&view, cx, |details| details.is_in_merge_queue));
}
