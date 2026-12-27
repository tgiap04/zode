//! How a pull request's states read, in the list and in its tab.

use github::{
    CheckState, ChecksState, FileChange, PullRequest, PullRequestCheck, PullRequestState,
    ReviewDecision, ReviewState,
};
use i18n::{t, tr};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use ui::{Color, IconName};

use crate::detail_ui::Tone;
use crate::untrusted_text::reveal_hidden_characters;

/// ✓, ✗ or "running" for the combined checks.
pub fn checks_label(checks: ChecksState) -> (&'static str, Color) {
    match checks {
        ChecksState::Passing => ("✓", Color::Success),
        ChecksState::Failing => ("✗", Color::Error),
        ChecksState::Running => (t("running"), Color::Warning),
    }
}

pub fn check_label(state: CheckState) -> (&'static str, Color) {
    match state {
        CheckState::Passed => ("✓", Color::Success),
        CheckState::Failed => ("✗", Color::Error),
        CheckState::Running => (t("running"), Color::Warning),
        CheckState::Skipped => (t("skipped"), Color::Muted),
    }
}

pub fn review_decision_label(decision: ReviewDecision) -> (&'static str, Color) {
    match decision {
        ReviewDecision::Approved => (t("Approved"), Color::Success),
        ReviewDecision::ChangesRequested => (t("Changes requested"), Color::Error),
        ReviewDecision::ReviewRequired => (t("Review required"), Color::Warning),
    }
}

pub fn review_state_label(state: ReviewState) -> (&'static str, Color) {
    match state {
        ReviewState::Approved => (t("approved"), Color::Success),
        ReviewState::ChangesRequested => (t("requested changes"), Color::Error),
        ReviewState::Commented => (t("commented"), Color::Muted),
        ReviewState::Dismissed => (t("dismissed"), Color::Muted),
        ReviewState::Pending => (t("pending"), Color::Muted),
    }
}

pub fn state_label(pull_request: &PullRequest) -> (&'static str, Color) {
    match pull_request.state {
        PullRequestState::Open if pull_request.is_draft => (t("Draft"), Color::Muted),
        PullRequestState::Open => (t("Open"), Color::Success),
        PullRequestState::Closed => (t("Closed"), Color::Error),
        PullRequestState::Merged => (t("Merged"), Color::Accent),
    }
}

/// Open is green, a draft muted, merged purple and closed red.
pub fn pull_request_tone(pull_request: &PullRequest) -> Tone {
    match pull_request.state {
        PullRequestState::Open if pull_request.is_draft => Tone::Muted,
        PullRequestState::Open => Tone::Success,
        PullRequestState::Closed => Tone::Danger,
        PullRequestState::Merged => Tone::Merged,
    }
}

pub fn pull_request_icon(pull_request: &PullRequest) -> IconName {
    match pull_request.state {
        PullRequestState::Open => IconName::PullRequest,
        PullRequestState::Closed => IconName::XCircle,
        PullRequestState::Merged => IconName::GitBranch,
    }
}

/// What the pull request's own state lets its author or a maintainer do from
/// the tab. A merged pull request has no way back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateAction {
    Close,
    Reopen,
}

impl StateAction {
    pub fn of(pull_request: &PullRequest) -> Option<Self> {
        match pull_request.state {
            PullRequestState::Open => Some(Self::Close),
            PullRequestState::Closed => Some(Self::Reopen),
            PullRequestState::Merged => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Close => t("Close pull request"),
            Self::Reopen => t("Reopen"),
        }
    }
}

/// `3/3 checks`: those that passed over all of them. Nothing when there are
/// none.
pub fn checks_progress(checks: &[PullRequestCheck], total: u64) -> Option<String> {
    let total = total.max(checks.len() as u64);
    if total == 0 {
        return None;
    }
    let passed = checks
        .iter()
        .filter(|check| check.state == CheckState::Passed)
        .count();
    Some(tr!("{passed}/{total} checks", passed, total))
}

/// `41s`, `2m 41s`, `1h 02m`; nothing for a run that has not finished or
/// whose times do not read.
pub fn check_duration_label(check: &PullRequestCheck) -> Option<String> {
    let started = OffsetDateTime::parse(check.started_at.as_deref()?, &Rfc3339).ok()?;
    let completed = OffsetDateTime::parse(check.completed_at.as_deref()?, &Rfc3339).ok()?;
    let seconds = (completed - started).whole_seconds();
    if seconds < 0 {
        return None;
    }
    Some(match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    })
}

/// The first twelve characters of a commit id, hidden characters shown.
pub fn short_oid(oid: &str) -> String {
    reveal_hidden_characters(oid.get(..12).unwrap_or(oid)).into_owned()
}

pub fn file_change_label(change: FileChange) -> &'static str {
    match change {
        FileChange::Added => "added",
        FileChange::Changed => "changed",
        FileChange::Copied => "copied",
        FileChange::Deleted => "deleted",
        FileChange::Modified => "modified",
        FileChange::Renamed => "renamed",
    }
}

/// `head → base`, with hidden characters shown: both names are chosen by
/// whoever opened the pull request.
pub fn branches_label(pull_request: &PullRequest) -> String {
    format!(
        "{} → {}",
        reveal_hidden_characters(&pull_request.head_ref_name),
        reveal_hidden_characters(&pull_request.base_ref_name)
    )
}

pub fn login_label(login: Option<&str>) -> String {
    login.map_or(t("a deleted account").to_string(), |login| {
        format!("@{}", reveal_hidden_characters(login))
    })
}

#[cfg(test)]
mod tests {
    use github::fake_pull_request;

    use super::*;

    fn check(
        state: CheckState,
        started: Option<&str>,
        completed: Option<&str>,
    ) -> PullRequestCheck {
        PullRequestCheck {
            name: "build".to_string(),
            state,
            url: None,
            started_at: started.map(str::to_string),
            completed_at: completed.map(str::to_string),
        }
    }

    #[test]
    fn each_state_has_its_own_tone() {
        let mut pull_request = fake_pull_request(1, "A");
        assert_eq!(pull_request_tone(&pull_request), Tone::Success);
        pull_request.is_draft = true;
        assert_eq!(pull_request_tone(&pull_request), Tone::Muted);
        pull_request.is_draft = false;
        pull_request.state = PullRequestState::Closed;
        assert_eq!(pull_request_tone(&pull_request), Tone::Danger);
        pull_request.state = PullRequestState::Merged;
        assert_eq!(pull_request_tone(&pull_request), Tone::Merged);
    }

    #[test]
    fn only_an_unmerged_pull_request_can_change_state() {
        let mut pull_request = fake_pull_request(1, "A");
        assert_eq!(StateAction::of(&pull_request), Some(StateAction::Close));
        pull_request.state = PullRequestState::Closed;
        assert_eq!(StateAction::of(&pull_request), Some(StateAction::Reopen));
        pull_request.state = PullRequestState::Merged;
        assert_eq!(StateAction::of(&pull_request), None);
    }

    #[test]
    fn a_duration_reads_in_seconds_minutes_or_hours() {
        let run = |seconds: &str| {
            check_duration_label(&check(
                CheckState::Passed,
                Some("2026-08-01T10:00:00Z"),
                Some(seconds),
            ))
        };
        assert_eq!(run("2026-08-01T10:00:41Z").as_deref(), Some("41s"));
        assert_eq!(run("2026-08-01T10:02:41Z").as_deref(), Some("2m 41s"));
        assert_eq!(run("2026-08-01T11:02:00Z").as_deref(), Some("1h 02m"));
        assert_eq!(run("2026-08-01T09:00:00Z"), None, "a run cannot end first");
        assert_eq!(run("later"), None);
        assert_eq!(
            check_duration_label(&check(
                CheckState::Running,
                Some("2026-08-01T10:00:00Z"),
                None
            )),
            None
        );
    }

    #[test]
    fn progress_counts_passed_over_all_checks() {
        let checks = [
            check(CheckState::Passed, None, None),
            check(CheckState::Failed, None, None),
        ];
        assert_eq!(checks_progress(&checks, 2).as_deref(), Some("1/2 checks"));
        assert_eq!(
            checks_progress(&checks, 150).as_deref(),
            Some("1/150 checks")
        );
        assert_eq!(checks_progress(&[], 0), None);
    }

    #[test]
    fn commit_ids_are_shortened() {
        assert_eq!(short_oid("abc"), "abc");
        assert_eq!(short_oid("0123456789abcdef"), "0123456789ab");
    }
}
