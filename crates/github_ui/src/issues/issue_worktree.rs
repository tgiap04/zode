//! A worktree to work on an issue in, asked for from its row or its tab.

use git_ui::branch_panel::create_worktree_for_issue;
use github::{Issue, check_log_tail::clean_text};
use gpui::{App, Window};
use i18n::tr;
use workspace::{Toast, Workspace, notifications::NotificationId};
use zode_actions::{IssueReference, WorktreeIssue};

use crate::github_markdown::issue_page;
use crate::github_view::DetailKey;
use crate::pull_requests::find_checkout_target;

pub(crate) fn worktree_issue(key: &DetailKey, issue: &Issue) -> WorktreeIssue {
    WorktreeIssue {
        reference: IssueReference::GitHub {
            repository: key.repository.to_string(),
            number: key.number,
        },
        title: clean_text(&issue.title),
        url: issue_page(key),
        body: issue.body.clone().unwrap_or_default(),
    }
}

/// Opens the form that makes it, over the window's project. Says so when the
/// project has no checkout of the issue's repository to make it from.
pub(crate) fn create_worktree(key: &DetailKey, issue: &Issue, window: &mut Window, cx: &mut App) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let issue = worktree_issue(key, issue);
    let repository = key.repository.clone();
    workspace.update(cx, |workspace, cx| {
        let target = find_checkout_target(workspace.project().read(cx), &repository, cx);
        match target {
            Some((checkout, _)) => {
                create_worktree_for_issue(workspace, &checkout, issue, window, cx)
            }
            None => {
                struct NoCheckout;
                workspace.show_toast(
                    Toast::new(
                        NotificationId::unique::<NoCheckout>(),
                        tr!(
                            "This project has no folder of {repository}. Open one to make a \
                             worktree for the issue.",
                            repository
                        ),
                    ),
                    cx,
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use fs::FakeFs;
    use github::fake_issue;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use util::path;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::issues::issues_test_support::{init, repository};

    fn key() -> DetailKey {
        DetailKey {
            repository: repository(),
            number: 12,
        }
    }

    #[test]
    fn the_title_is_cleaned_and_the_text_goes_along() {
        let mut issue = fake_issue(12, "Login\u{202e} fails\u{1b}[31m");
        issue.body = Some("Steps".to_string());
        let issue = worktree_issue(&key(), &issue);
        assert_eq!(issue.reference.place(), "octo/repo");
        assert_eq!(issue.url, "https://github.com/octo/repo/issues/12");
        assert_eq!(issue.body, "Steps");
        assert!(issue.title.starts_with("Login") && !issue.title.contains('\u{1b}'));
    }

    #[gpui::test]
    async fn the_form_opens_only_with_a_checkout_of_the_repository(cx: &mut TestAppContext) {
        for (remote, opens) in [
            ("https://github.com/octo/repo.git", true),
            ("https://github.com/someone/else.git", false),
        ] {
            init(cx);
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/project"), json!({ ".git": {}, "a.rs": "" }))
                .await;
            fs.set_remote_for_repo(Path::new(path!("/project/.git")), "origin", remote);
            let project = Project::test(fs, [Path::new(path!("/project"))], cx).await;
            let (multi_workspace, cx) =
                cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
            let workspace = multi_workspace
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
            cx.run_until_parked();
            cx.update(|window, cx| {
                create_worktree(&key(), &fake_issue(12, "Login fails"), window, cx)
            });
            cx.run_until_parked();
            let is_open = workspace.update_in(cx, |workspace, window, cx| {
                workspace.has_active_modal(window, cx)
            });
            assert_eq!(is_open, opens, "{remote}");
        }
    }
}
