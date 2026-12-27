//! Merging a pull request, or leaving it to GitHub through auto-merge or a
//! merge queue, only from a dialog that names the account, the
//! repository, the pull request and the branch it lands on. On confirm the
//! pull request is read again and merged only if it is still the merge that
//! was shown: same head, same base, not a draft, and still mergeable with
//! the chosen method. The head branch is deleted only when it is ours to
//! delete and still at that commit.

use std::sync::Arc;

use github::{
    GithubBackend, GithubError, MergeMethod, MergeStateStatus, Mergeable, PullRequestDetails,
    PullRequestState, RepositoryVisibility,
};
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    WeakEntity, Window,
};
use i18n::{mark, t, tr};
use workspace::{DismissDecision, ModalView};

use crate::github_view::DetailKey;
use crate::github_view_session::{
    SessionStamp, is_live_session, report_if_revoked, session_ended_message,
};
use crate::pull_requests::pr_detail_view::PullRequestDetailView;
use crate::untrusted_text::reveal_hidden_characters;

/// Whether, and how, the pull request can be merged from Zode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeAvailability {
    Available(MergeOptions),
    /// It cannot be merged yet, but GitHub can be told to merge it once its
    /// requirements are met.
    WhenChecksPass {
        reason: &'static str,
        options: MergeOptions,
    },
    /// The base branch merges through a merge queue, which it can be added
    /// to.
    MergeQueue,
    /// It is in the merge queue already.
    Queued,
    /// GitHub is still working out whether it merges cleanly.
    Checking,
    /// Why it cannot be merged now.
    Unavailable(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOptions {
    /// Only what the repository allows, in GitHub's order.
    pub methods: Vec<MergeMethod>,
    /// "Delete the branch after merging" is offered.
    pub offers_branch_deletion: bool,
    /// The repository deletes merged head branches itself.
    pub github_deletes_branch: bool,
    /// "Merge when checks pass" is offered beside merging now.
    pub offers_auto_merge: bool,
}

/// What confirming the dialog asks GitHub to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMode {
    Now,
    WhenChecksPass,
    Queue,
}

pub fn merge_availability(details: &PullRequestDetails) -> MergeAvailability {
    let pull_request = &details.pull_request;
    if pull_request.state != PullRequestState::Open {
        return MergeAvailability::Unavailable(t("Only an open pull request can be merged."));
    }
    if details.is_in_merge_queue {
        return MergeAvailability::Queued;
    }
    if pull_request.is_draft || details.merge_state_status == MergeStateStatus::Draft {
        return MergeAvailability::Unavailable(t("A draft cannot be merged."));
    }
    if details.mergeable == Mergeable::Conflicting {
        return MergeAvailability::Unavailable(t("It has conflicts with the base branch."));
    }
    let offers_auto_merge = details.viewer_can_enable_auto_merge && details.auto_merge.is_none();
    let when_checks_pass = |reason: &'static str| {
        let methods = details.settings.allowed_methods();
        if !offers_auto_merge || methods.is_empty() {
            return MergeAvailability::Unavailable(reason);
        }
        MergeAvailability::WhenChecksPass {
            reason,
            options: MergeOptions {
                methods,
                offers_branch_deletion: false,
                github_deletes_branch: details.settings.delete_branch_on_merge,
                offers_auto_merge: false,
            },
        }
    };
    if details.is_merge_queue_enabled {
        // GitHub offers auto-merge here while the pull request is not ready
        // for the queue yet.
        return match when_checks_pass(t("This repository merges through a merge queue.")) {
            MergeAvailability::Unavailable(_) => MergeAvailability::MergeQueue,
            offered => offered,
        };
    }
    if details.mergeable == Mergeable::Unknown {
        return MergeAvailability::Checking;
    }
    // Blocked is what an admin could merge past; Zode never does.
    match details.merge_state_status {
        MergeStateStatus::Clean | MergeStateStatus::HasHooks | MergeStateStatus::Unstable => {}
        MergeStateStatus::Unknown => return MergeAvailability::Checking,
        MergeStateStatus::Blocked => {
            return when_checks_pass(t("Required reviews or checks are not satisfied."));
        }
        MergeStateStatus::Behind => {
            return when_checks_pass(t("The head branch is behind its base."));
        }
        MergeStateStatus::Dirty | MergeStateStatus::Draft => {
            return MergeAvailability::Unavailable(t("It cannot be merged cleanly."));
        }
    }
    let methods = details.settings.allowed_methods();
    if methods.is_empty() {
        return MergeAvailability::Unavailable(t("The repository allows no merge method."));
    }
    let head_is_ours = details.head_branch.as_ref().is_some_and(|head| {
        !head.is_protected
            && head.oid.as_deref() == Some(pull_request.head_ref_oid.as_str())
            && details.settings.default_branch.as_deref() != Some(head.name.as_str())
    });
    let github_deletes_branch = details.settings.delete_branch_on_merge;
    MergeAvailability::Available(MergeOptions {
        methods,
        offers_branch_deletion: !pull_request.is_cross_repository
            && details.viewer_can_delete_head_ref
            && head_is_ours
            && !github_deletes_branch,
        github_deletes_branch,
        offers_auto_merge,
    })
}

/// What the dialog opens to do with the pull request, and with which
/// choices; `None` when there is nothing to confirm.
pub(crate) fn merge_request(details: &PullRequestDetails) -> Option<(MergeMode, MergeOptions)> {
    match merge_availability(details) {
        MergeAvailability::Available(options) => Some((MergeMode::Now, options)),
        MergeAvailability::WhenChecksPass { options, .. } => {
            Some((MergeMode::WhenChecksPass, options))
        }
        MergeAvailability::MergeQueue => Some((
            MergeMode::Queue,
            MergeOptions {
                methods: details.settings.allowed_methods(),
                offers_branch_deletion: false,
                github_deletes_branch: details.settings.delete_branch_on_merge,
                offers_auto_merge: false,
            },
        )),
        MergeAvailability::Queued
        | MergeAvailability::Checking
        | MergeAvailability::Unavailable(_) => None,
    }
}

/// Whether the pull request, read again, can still be asked what was
/// confirmed, and then whether its head branch may still be deleted; or,
/// when it is no longer what was shown, why.
fn recheck(
    shown: &PullRequestDetails,
    current: &PullRequestDetails,
    method: MergeMethod,
    mode: MergeMode,
) -> Result<bool, MergePhase> {
    let (shown, now) = (&shown.pull_request, &current.pull_request);
    if now.head_ref_oid != shown.head_ref_oid {
        return Err(MergePhase::HeadChanged);
    }
    let changed = |reason: String| Err(MergePhase::NoLongerMergeable(reason));
    if now.base_ref_name != shown.base_ref_name {
        return changed(tr!(
            "it now targets {branch} instead of {previous}.",
            branch = reveal_hidden_characters(&now.base_ref_name),
            previous = reveal_hidden_characters(&shown.base_ref_name)
        ));
    }
    if now.is_draft != shown.is_draft {
        return changed(t("it was turned back into a draft.").to_string());
    }
    let not_allowed = || {
        tr!(
            "the repository no longer allows “{method}”.",
            method = method.label()
        )
    };
    match (mode, merge_availability(current)) {
        (_, MergeAvailability::Unavailable(reason)) => changed(reason.to_lowercase()),
        (_, MergeAvailability::Queued) => changed(t("it is already in the merge queue.").into()),
        (_, MergeAvailability::Checking) => {
            changed(t("GitHub is checking again whether it can merge.").into())
        }
        (MergeMode::Queue, MergeAvailability::MergeQueue) => Ok(false),
        (MergeMode::Queue, MergeAvailability::WhenChecksPass { .. }) => {
            changed(t("it is not ready for the merge queue any more.").into())
        }
        (MergeMode::Queue, MergeAvailability::Available(_)) => {
            changed(t("it no longer merges through a merge queue.").into())
        }
        (MergeMode::WhenChecksPass, MergeAvailability::MergeQueue) => {
            changed(t("it can be added to the merge queue now.").into())
        }
        (_, MergeAvailability::MergeQueue) => {
            changed(t("it now merges through a merge queue.").into())
        }
        (MergeMode::Now, MergeAvailability::WhenChecksPass { reason, .. }) => {
            changed(reason.to_lowercase())
        }
        (MergeMode::Now, MergeAvailability::Available(options)) => {
            if options.methods.contains(&method) {
                Ok(options.offers_branch_deletion)
            } else {
                changed(not_allowed())
            }
        }
        (MergeMode::WhenChecksPass, MergeAvailability::Available(options))
            if !options.offers_auto_merge =>
        {
            changed(t("GitHub no longer offers auto-merge for it.").into())
        }
        (
            MergeMode::WhenChecksPass,
            MergeAvailability::Available(options)
            | MergeAvailability::WhenChecksPass { options, .. },
        ) => {
            if options.methods.contains(&method) {
                Ok(false)
            } else {
                changed(not_allowed())
            }
        }
    }
}

/// How a write that failed is told: refused, or perhaps done all the same.
fn failed(error: GithubError) -> MergePhase {
    if error.may_have_been_applied() {
        MergePhase::Unclear(format!("{error:#}"))
    } else {
        MergePhase::Failed(format!("{error:#}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePhase {
    Confirming,
    Merging,
    Merged {
        /// What became of the head branch, when its deletion was asked for.
        branch_note: Option<String>,
    },
    /// GitHub will merge it once its requirements are met.
    AutoMergeEnabled,
    AddedToQueue,
    /// The answer was lost: it may or may not have been done.
    Unclear(String),
    /// Someone pushed since the dialog opened: nothing was merged.
    HeadChanged,
    /// Read again, the pull request is no longer what was confirmed (its
    /// base, draft state or mergeability changed): nothing was merged.
    NoLongerMergeable(String),
    Failed(String),
}

pub struct MergeDialog {
    pub(crate) key: DetailKey,
    pub(crate) login: SharedString,
    backend: Arc<dyn GithubBackend>,
    pub(crate) details: PullRequestDetails,
    pub(crate) options: MergeOptions,
    pub(crate) method: MergeMethod,
    pub(crate) mode: MergeMode,
    pub(crate) delete_branch: bool,
    pub(crate) phase: MergePhase,
    pub(crate) visibility: Option<RepositoryVisibility>,
    /// Why the repository's visibility could not be read; the merge waits
    /// for it.
    pub(crate) visibility_error: Option<String>,
    detail: WeakEntity<PullRequestDetailView>,
    pub(crate) focus_handle: FocusHandle,
    /// The sign-in the dialog was opened under; a later one is not this
    /// backend's account.
    session: SessionStamp,
    visibility_task: Option<Task<()>>,
    merge_task: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for MergeDialog {}

impl Focusable for MergeDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for MergeDialog {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(self.phase != MergePhase::Merging)
    }
}

impl MergeDialog {
    pub(crate) fn new(
        key: DetailKey,
        login: SharedString,
        backend: Arc<dyn GithubBackend>,
        details: PullRequestDetails,
        mode: MergeMode,
        options: MergeOptions,
        detail: WeakEntity<PullRequestDetailView>,
        session: SessionStamp,
        cx: &mut Context<Self>,
    ) -> Self {
        let method = options
            .methods
            .first()
            .copied()
            .unwrap_or(MergeMethod::Merge);
        let mut dialog = Self {
            key,
            login,
            backend,
            details,
            options,
            method,
            mode,
            delete_branch: false,
            phase: MergePhase::Confirming,
            visibility: None,
            visibility_error: None,
            detail,
            focus_handle: cx.focus_handle(),
            session,
            visibility_task: None,
            merge_task: None,
        };
        dialog.read_visibility(cx);
        dialog
    }

    /// The merge waits for the visibility, so a failure is shown with a
    /// retry rather than leaving the button disabled for good.
    fn read_visibility(&mut self, cx: &mut Context<Self>) {
        self.visibility_error = None;
        let backend = self.backend.clone();
        let repository = self.key.repository.clone();
        self.visibility_task = Some(cx.spawn(async move |this, cx| {
            let visibility = backend.repository_visibility(&repository).await;
            this.update(cx, |this, cx| {
                match visibility {
                    Ok(visibility) => this.visibility = Some(visibility),
                    Err(error) => {
                        report_if_revoked(&error, &this.session, cx);
                        this.visibility_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn phase(&self) -> &MergePhase {
        &self.phase
    }

    pub fn visibility_error(&self) -> Option<&str> {
        self.visibility_error.as_deref()
    }

    pub fn retry_visibility(&mut self, cx: &mut Context<Self>) {
        if self.visibility.is_none() {
            self.read_visibility(cx);
            cx.notify();
        }
    }

    pub fn mode(&self) -> MergeMode {
        self.mode
    }

    /// Chooses between merging now and leaving it to GitHub, where both are
    /// offered.
    pub fn set_when_checks_pass(&mut self, wait: bool, cx: &mut Context<Self>) {
        if self.options.offers_auto_merge {
            self.mode = if wait {
                MergeMode::WhenChecksPass
            } else {
                MergeMode::Now
            };
            cx.notify();
        }
    }

    pub fn options(&self) -> &MergeOptions {
        &self.options
    }

    pub fn set_method(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        if self.options.methods.contains(&method) {
            self.method = method;
            cx.notify();
        }
    }

    pub fn set_delete_branch(&mut self, delete: bool, cx: &mut Context<Self>) {
        self.delete_branch = delete && self.options.offers_branch_deletion;
        cx.notify();
    }

    /// Reads the pull request again first and sends nothing unless it is
    /// still the merge the dialog showed (see [`recheck`]).
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        // The dialog names the repository it merges in, public or private;
        // nothing is sent before that has been read.
        if self.phase != MergePhase::Confirming || self.visibility.is_none() {
            return;
        }
        if !is_live_session(&self.session, cx) {
            self.phase = MergePhase::Failed(session_ended_message(mark("pull request")));
            cx.notify();
            return;
        }
        self.phase = MergePhase::Merging;
        let backend = self.backend.clone();
        let key = self.key.clone();
        let shown = self.details.clone();
        let shown_head = shown.pull_request.head_ref_oid.clone();
        let pull_request_id = shown.pull_request.id.clone();
        let method = self.method;
        let mode = self.mode;
        let session = self.session.clone();
        let delete = (self.delete_branch && mode == MergeMode::Now).then(|| {
            (
                self.details.settings.repository_node_id.clone(),
                self.details.pull_request.head_ref_name.clone(),
            )
        });
        self.merge_task = Some(cx.spawn(async move |this, cx| {
            let current = backend
                .pull_request_details(&key.repository, key.number)
                .await;
            let phase = match current.map(|current| recheck(&shown, &current, method, mode)) {
                Err(error) => {
                    cx.update(|cx| report_if_revoked(&error, &session, cx));
                    MergePhase::Failed(tr!("Could not read it again: {error}", error))
                }
                Ok(Err(changed)) => changed,
                // A sign-out may land while the pull request is read again.
                Ok(Ok(_)) if !cx.update(|cx| is_live_session(&session, cx)) => {
                    MergePhase::Failed(session_ended_message(mark("pull request")))
                }
                Ok(Ok(may_delete)) => {
                    let delete = delete.filter(|_| may_delete);
                    let sent = match mode {
                        MergeMode::Now => {
                            backend
                                .merge_pull_request(pull_request_id, method, shown_head.clone())
                                .await
                        }
                        MergeMode::WhenChecksPass => {
                            backend
                                .enable_auto_merge(pull_request_id, method, shown_head.clone())
                                .await
                        }
                        MergeMode::Queue => {
                            backend
                                .enqueue_pull_request(pull_request_id, shown_head.clone())
                                .await
                        }
                    };
                    match sent {
                        Err(error) => {
                            cx.update(|cx| report_if_revoked(&error, &session, cx));
                            failed(error)
                        }
                        Ok(()) if mode == MergeMode::WhenChecksPass => MergePhase::AutoMergeEnabled,
                        Ok(()) if mode == MergeMode::Queue => MergePhase::AddedToQueue,
                        Ok(()) => MergePhase::Merged {
                            branch_note: match delete {
                                None => None,
                                Some((_, branch))
                                    if !cx.update(|cx| is_live_session(&session, cx)) =>
                                {
                                    Some(tr!(
                                        "Merged, but {branch} was kept. {reason}",
                                        branch,
                                        reason = session_ended_message(mark("pull request"))
                                    ))
                                }
                                Some((repository_id, branch)) => Some(
                                    match backend
                                        .delete_branch_at(repository_id, branch.clone(), shown_head)
                                        .await
                                    {
                                        Ok(()) => tr!("Deleted {branch}.", branch),
                                        Err(error) => {
                                            cx.update(|cx| report_if_revoked(&error, &session, cx));
                                            tr!(
                                                "Merged, but {branch} was kept: {error}",
                                                branch,
                                                error
                                            )
                                        }
                                    },
                                ),
                            },
                        },
                    }
                }
            };
            this.update(cx, |this, cx| {
                let unclear = matches!(phase, MergePhase::Unclear(_));
                this.phase = phase;
                if let Some(detail) = this.detail.upgrade() {
                    detail.update(cx, |detail, cx| {
                        if unclear {
                            detail.note_unread_outcome(cx);
                        }
                        detail.reload(cx)
                    });
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Before the merge is sent this sends nothing; while it is on its way
    /// the dialog stays.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.phase != MergePhase::Merging {
            cx.emit(DismissEvent);
        }
    }
}
