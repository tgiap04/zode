//! Changing where a pull request stands (closed, draft, auto-merge, merge
//! queue) and reading the pull requests stacked around it.

use github::{PullRequestDetails, PullRequestStack, PullRequestState};
use gpui::{Context, Window};
use i18n::{mark, t, tr};
use workspace::Workspace;

use super::{PullRequestDetailView, open_pull_request_detail};
use crate::github_view::DetailKey;
use crate::github_view_session::session_ended_message;
use crate::pull_requests::pr_labels::StateAction;

/// Where a change asked for from the tab is. Nothing else is sent until the
/// tab has read the pull request again, so what it offers is never older than
/// the last change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StateChange {
    #[default]
    Idle,
    Sending,
    /// Sent, or its answer lost: the page shown may be out of date.
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Close,
    Reopen,
    Ready,
    ConvertToDraft,
    DisableAutoMerge,
    Dequeue,
}

impl Change {
    fn is_offered(self, details: &PullRequestDetails) -> bool {
        let pull_request = &details.pull_request;
        let open = pull_request.state == PullRequestState::Open;
        match self {
            Self::Close => StateAction::of(pull_request) == Some(StateAction::Close),
            Self::Reopen => StateAction::of(pull_request) == Some(StateAction::Reopen),
            Self::Ready => open && pull_request.is_draft && details.viewer_can_update,
            Self::ConvertToDraft => {
                open && !pull_request.is_draft
                    && details.viewer_can_update
                    && !details.is_in_merge_queue
            }
            Self::DisableAutoMerge => {
                open && details.auto_merge.is_some() && details.viewer_can_disable_auto_merge
            }
            Self::Dequeue => open && details.is_in_merge_queue,
        }
    }

    fn failure(self) -> &'static str {
        match self {
            Self::Close => t("close the pull request"),
            Self::Reopen => t("reopen the pull request"),
            Self::Ready => t("mark it ready for review"),
            Self::ConvertToDraft => t("turn it into a draft"),
            Self::DisableAutoMerge => t("turn off auto-merge"),
            Self::Dequeue => t("remove it from the merge queue"),
        }
    }
}

impl PullRequestDetailView {
    pub(crate) fn is_changing(&self) -> bool {
        self.state_change != StateChange::Idle
    }

    pub(crate) fn offers(&self, change: Change) -> bool {
        self.details
            .as_ref()
            .is_some_and(|details| change.is_offered(details))
    }

    /// Why the last change asked for from the header or the merge card did
    /// not happen, or may not have.
    pub fn lifecycle_error(&self) -> Option<&str> {
        self.lifecycle_error.as_deref()
    }

    pub fn close_pull_request(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::Close, cx);
    }

    pub fn reopen_pull_request(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::Reopen, cx);
    }

    pub fn mark_ready_for_review(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::Ready, cx);
    }

    pub fn convert_to_draft(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::ConvertToDraft, cx);
    }

    pub fn turn_off_auto_merge(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::DisableAutoMerge, cx);
    }

    pub fn remove_from_merge_queue(&mut self, cx: &mut Context<Self>) {
        self.change_state(Change::Dequeue, cx);
    }

    /// A write's answer was lost: nothing else is sent until a read lands.
    pub(crate) fn note_unread_outcome(&mut self, cx: &mut Context<Self>) {
        self.state_change = StateChange::Unread;
        cx.notify();
    }

    /// Sends one change through the token's write queue, when the pull
    /// request is in a state that offers it and the session is still the one
    /// this tab was opened under. The tab shows the new state only once
    /// GitHub has answered and the pull request is read again.
    fn change_state(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(details) = &self.details else {
            return;
        };
        if self.is_changing() || !change.is_offered(details) {
            return;
        }
        let is_state_action = matches!(change, Change::Close | Change::Reopen);
        self.state_error = None;
        self.lifecycle_error = None;
        if self.session_ended(cx) {
            self.set_change_error(is_state_action, session_ended_message(mark("pull request")));
            cx.notify();
            return;
        }
        let id = details.pull_request.id.clone();
        self.state_change = StateChange::Sending;
        let backend = self.backend.clone();
        let write = match change {
            Change::Close => backend.close_pull_request(id),
            Change::Reopen => backend.reopen_pull_request(id),
            Change::Ready => backend.set_pull_request_draft(id, false),
            Change::ConvertToDraft => backend.set_pull_request_draft(id, true),
            Change::DisableAutoMerge => backend.disable_auto_merge(id),
            Change::Dequeue => backend.dequeue_pull_request(id),
        };
        self.state_task = Some(cx.spawn(async move |this, cx| {
            let done = write.await;
            this.update(cx, |this, cx| {
                let read_again = match done {
                    Ok(()) => true,
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.set_change_error(
                            is_state_action,
                            tr!(
                                "Could not {failure}: {error}",
                                failure = change.failure(),
                                error
                            ),
                        );
                        error.may_have_been_applied()
                    }
                };
                if read_again {
                    this.state_change = StateChange::Unread;
                    this.reload_details(cx);
                } else {
                    this.state_change = StateChange::Idle;
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set_change_error(&mut self, is_state_action: bool, error: String) {
        if is_state_action {
            self.state_error = Some(error);
        } else {
            self.lifecycle_error = Some(error);
        }
    }

    pub fn stack(&self) -> Option<&PullRequestStack> {
        self.stack.as_ref()
    }

    /// Reads the pull requests around this one, in one request. A branch
    /// that is the repository's default one, or a fork's, links nothing.
    pub(crate) fn reload_stack(&mut self, cx: &mut Context<Self>) {
        let Some(details) = &self.details else {
            return;
        };
        let pull_request = &details.pull_request;
        let default_branch = details.settings.default_branch.as_deref();
        let number = pull_request.number;
        let head = pull_request.head_ref_name.clone();
        let base = pull_request.base_ref_name.clone();
        let has_below = default_branch != Some(base.as_str());
        let has_above = !pull_request.is_cross_repository && default_branch != Some(head.as_str());
        if !has_below && !has_above {
            self.stack = None;
            self.stack_error = None;
            self.stack_task = None;
            return;
        }
        let read = self
            .backend
            .pull_request_stack(&self.key.repository, head, base);
        // Replacing the task drops an older read before it can land.
        self.stack_task = Some(cx.spawn(async move |this, cx| {
            let stack = read.await;
            this.update(cx, |this, cx| {
                match stack {
                    Ok(mut stack) => {
                        if !has_below {
                            stack.below.clear();
                            stack.more_below = false;
                        }
                        if !has_above {
                            stack.above.clear();
                            stack.more_above = false;
                        }
                        stack.below.retain(|entry| entry.number != number);
                        stack.above.retain(|entry| entry.number != number);
                        this.stack = Some(stack);
                        this.stack_error = None;
                    }
                    Err(error) => {
                        this.note_error(&error, cx);
                        this.stack = None;
                        this.stack_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Opens a pull request of the stack in a tab of its own, once the click
    /// that asked for it is over.
    pub(crate) fn open_stacked(
        &mut self,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let key = DetailKey {
            repository: self.key.repository.clone(),
            number,
        };
        let backend = self.backend.clone();
        let session = self.session.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                open_pull_request_detail(workspace, backend, session, key, window, cx);
            });
        });
    }
}
