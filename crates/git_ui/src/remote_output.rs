mod output_document;

pub(crate) use output_document::{OutputTone, output_header, output_highlights};

use git::repository::{Remote, RemoteCommandOutput};
use gpui::{Context, Entity};
use i18n::{t, tr, tr_plural};
use linkify::{LinkFinder, LinkKind};
use notifications::status_toast::StatusToast;
use ui::{Color, Icon, IconName, IconSize, SharedString};
use workspace::Workspace;

#[derive(Clone)]
pub enum RemoteAction {
    Fetch(Option<Remote>),
    Pull(Remote),
    Push(SharedString, Remote),
}

impl RemoteAction {
    pub fn name(&self) -> &'static str {
        match self {
            RemoteAction::Fetch(_) => "fetch",
            RemoteAction::Pull(_) => "pull",
            RemoteAction::Push(_, _) => "push",
        }
    }
}

pub enum SuccessStyle {
    Toast,
    ToastWithLog { output: RemoteCommandOutput },
    PushPrLink { text: String, link: String },
}

pub struct SuccessMessage {
    pub message: String,
    pub style: SuccessStyle,
}

pub fn format_output(action: &RemoteAction, output: RemoteCommandOutput) -> SuccessMessage {
    match action {
        RemoteAction::Fetch(remote) => {
            if output.stderr.is_empty() {
                SuccessMessage {
                    message: t("Fetch: Already up to date").into(),
                    style: SuccessStyle::Toast,
                }
            } else {
                let message = match remote {
                    Some(remote) => tr!("Synchronized with {remote}", remote = remote.name),
                    None => t("Synchronized with remotes").into(),
                };
                SuccessMessage {
                    message,
                    style: SuccessStyle::ToastWithLog { output },
                }
            }
        }
        RemoteAction::Pull(remote_ref) => {
            if output.stdout.ends_with("Already up to date.\n") {
                SuccessMessage {
                    message: t("Pull: Already up to date").into(),
                    style: SuccessStyle::Toast,
                }
            } else if output.stdout.starts_with("Updating") {
                let files_changed = files_changed_in_pull(&output.stdout);
                let message = if let Some(files_changed) = files_changed {
                    tr_plural!(
                        files_changed,
                        "Received {count} file change from {remote}",
                        "Received {count} file changes from {remote}",
                        remote = remote_ref.name
                    )
                } else {
                    tr!("Fast forwarded from {remote}", remote = remote_ref.name)
                };
                SuccessMessage {
                    message,
                    style: SuccessStyle::ToastWithLog { output },
                }
            } else if output.stdout.starts_with("Merge") {
                let files_changed = files_changed_in_pull(&output.stdout);
                let message = if let Some(files_changed) = files_changed {
                    tr_plural!(
                        files_changed,
                        "Merged {count} file change from {remote}",
                        "Merged {count} file changes from {remote}",
                        remote = remote_ref.name
                    )
                } else {
                    tr!("Merged from {remote}", remote = remote_ref.name)
                };
                SuccessMessage {
                    message,
                    style: SuccessStyle::ToastWithLog { output },
                }
            } else if output.stdout.contains("Successfully rebased") {
                SuccessMessage {
                    message: tr!(
                        "Successfully rebased from {remote}",
                        remote = remote_ref.name
                    ),
                    style: SuccessStyle::ToastWithLog { output },
                }
            } else {
                SuccessMessage {
                    message: tr!(
                        "Successfully pulled from {remote}",
                        remote = remote_ref.name
                    ),
                    style: SuccessStyle::ToastWithLog { output },
                }
            }
        }
        RemoteAction::Push(branch_name, remote_ref) => {
            let message = if output.stderr.ends_with("Everything up-to-date\n") {
                t("Push: Everything is up-to-date").to_string()
            } else {
                tr!(
                    "Pushed {branch} to {remote}",
                    branch = branch_name,
                    remote = remote_ref.name
                )
            };

            let style = if output.stderr.ends_with("Everything up-to-date\n") {
                Some(SuccessStyle::Toast)
            } else if output.stderr.contains("\nremote: ") {
                let pr_hints = [
                    ("Create a pull request", t("Create Pull Request")), // GitHub
                    ("Create pull request", t("Create Pull Request")),   // Bitbucket
                    ("create a merge request", t("Create Merge Request")), // GitLab
                    ("View merge request", t("View Merge Request")),     // GitLab
                ];
                pr_hints
                    .iter()
                    .find(|(indicator, _)| output.stderr.contains(indicator))
                    .and_then(|(_, mapped)| {
                        let finder = LinkFinder::new();

                        output
                            .stderr
                            .lines()
                            .filter(|line| line.trim_start().starts_with("remote:"))
                            .find_map(|line| {
                                finder
                                    .links(line)
                                    .find(|link| *link.kind() == LinkKind::Url)
                                    .map(|link| SuccessStyle::PushPrLink {
                                        text: mapped.to_string(),
                                        link: link.as_str().to_string(),
                                    })
                            })
                    })
            } else {
                None
            };
            SuccessMessage {
                message,
                style: style.unwrap_or(SuccessStyle::ToastWithLog { output }),
            }
        }
    }
}

/// The count from git's diffstat summary, `N file(s) changed, ...`. It is not
/// always the last line: `create mode` and `delete mode` lines follow it. With
/// `merge.stat` off there is no summary at all, and `None` is the answer.
fn files_changed_in_pull(stdout: &str) -> Option<u32> {
    stdout.lines().rev().find_map(|line| {
        let mut words = line.split_whitespace();
        let count = words.next()?.parse().ok()?;
        let noun = words.next()?;
        let verb = words.next()?;
        (matches!(noun, "file" | "files") && verb.starts_with("changed")).then_some(count)
    })
}

/// The quiet line under a fetch toast: which branch moved and how many refs are new. `None` when
/// the log has nothing of either, so the toast stays one line.
pub fn sync_detail(stderr: &str) -> Option<String> {
    let mut updated = Vec::new();
    let mut new_branches = 0usize;
    let mut new_tags = 0usize;

    for line in stderr.lines() {
        let Some((source_part, destination)) = line.split_once("->") else {
            continue;
        };
        if line.contains("[new branch]") {
            new_branches += 1;
        } else if line.contains("[new tag]") {
            new_tags += 1;
        } else if source_part.contains("..") {
            // `abc1234..def5678  main  -> origin/main`, or `+ abc...def` for a forced update.
            let source = source_part.split_whitespace().last();
            let destination = destination.split_whitespace().next();
            if let (Some(source), Some(destination)) = (source, destination) {
                updated.push(format!("{source} ← {destination}"));
            }
        }
    }

    let mut parts = Vec::new();
    match updated.len() {
        0 => {}
        1 => parts.push(updated.remove(0)),
        count => parts.push(tr!("{count} refs updated", count)),
    }
    if new_branches > 0 {
        parts.push(tr_plural!(
            new_branches,
            "{count} new branch",
            "{count} new branches"
        ));
    }
    if new_tags > 0 {
        parts.push(tr_plural!(new_tags, "{count} new tag", "{count} new tags"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn the_fetch_detail_names_the_moved_branch_and_counts_new_refs() {
        let stderr = indoc! {"
            From github.com:foo/bar
             * [new branch]      feature-a -> origin/feature-a
             * [new branch]      feature-b -> origin/feature-b
               abc1234..def5678  main      -> origin/main
        "};

        assert_eq!(
            sync_detail(stderr).as_deref(),
            Some("main ← origin/main · 2 new branches")
        );
    }

    #[test]
    fn the_fetch_detail_handles_each_kind_of_news_alone() {
        assert_eq!(
            sync_detail(" * [new branch]      x -> origin/x\n").as_deref(),
            Some("1 new branch")
        );
        assert_eq!(
            sync_detail("   abc1234..def5678  main -> origin/main\n").as_deref(),
            Some("main ← origin/main")
        );
        assert_eq!(
            sync_detail(" + abc1234...def5678 main -> origin/main  (forced update)\n").as_deref(),
            Some("main ← origin/main")
        );
        assert_eq!(
            sync_detail(" * [new tag]         v1 -> v1\n").as_deref(),
            Some("1 new tag")
        );
        assert_eq!(
            sync_detail(
                "   abc1234..def5678  main -> origin/main\n   1111111..2222222  dev -> origin/dev\n"
            )
            .as_deref(),
            Some("2 refs updated")
        );
    }

    #[test]
    fn the_fetch_detail_is_absent_when_there_is_no_news() {
        assert_eq!(sync_detail(""), None);
        assert_eq!(sync_detail("From github.com:foo/bar\n"), None);
        assert_eq!(sync_detail("fatal: unrelated output\n"), None);
    }

    #[test]
    fn test_push_new_branch_pull_request() {
        let action = RemoteAction::Push(
            SharedString::new_static("test_branch"),
            Remote {
                name: SharedString::new_static("test_remote"),
            },
        );

        let output = RemoteCommandOutput {
            stdout: String::new(),
            stderr: indoc! { "
                Total 0 (delta 0), reused 0 (delta 0), pack-reused 0 (from 0)
                remote:
                remote: Create a pull request for 'test' on GitHub by visiting:
                remote:      https://example.com/test/test/pull/new/test
                remote:
                To example.com:test/test.git
                 * [new branch]      test -> test
                "}
            .to_string(),
            ..Default::default()
        };

        let msg = format_output(&action, output);

        if let SuccessStyle::PushPrLink { text: hint, link } = &msg.style {
            assert_eq!(hint, "Create Pull Request");
            assert_eq!(link, "https://example.com/test/test/pull/new/test");
        } else {
            panic!("Expected PushPrLink variant");
        }
    }

    #[test]
    fn test_push_new_branch_merge_request() {
        let action = RemoteAction::Push(
            SharedString::new_static("test_branch"),
            Remote {
                name: SharedString::new_static("test_remote"),
            },
        );

        let output = RemoteCommandOutput {
            stdout: String::new(),
            stderr: indoc! {"
                Total 0 (delta 0), reused 0 (delta 0), pack-reused 0 (from 0)
                remote:
                remote: To create a merge request for test, visit:
                remote:   https://example.com/test/test/-/merge_requests/new?merge_request%5Bsource_branch%5D=test
                remote:
                To example.com:test/test.git
                 * [new branch]      test -> test
                "}
            .to_string(),
            ..Default::default()
        };

        let msg = format_output(&action, output);

        if let SuccessStyle::PushPrLink { text, link } = &msg.style {
            assert_eq!(text, "Create Merge Request");
            assert_eq!(
                link,
                "https://example.com/test/test/-/merge_requests/new?merge_request%5Bsource_branch%5D=test"
            );
        } else {
            panic!("Expected PushPrLink variant");
        }
    }

    #[test]
    fn test_push_branch_existing_merge_request() {
        let action = RemoteAction::Push(
            SharedString::new_static("test_branch"),
            Remote {
                name: SharedString::new_static("test_remote"),
            },
        );

        let output = RemoteCommandOutput {
            stdout: String::new(),
            // Simulate an extraneous link that should not be found in top 3 lines
            stderr: indoc! {"
                ** WARNING: connection is not using a post-quantum key exchange algorithm.
                ** This session may be vulnerable to \"store now, decrypt later\" attacks.
                ** The server may need to be upgraded. See https://openssh.com/pq.html
                Total 0 (delta 0), reused 0 (delta 0), pack-reused 0 (from 0)
                remote:
                remote: View merge request for test:
                remote:    https://example.com/test/test/-/merge_requests/99999
                remote:
                To example.com:test/test.git
                    + 80bd3c83be...e03d499d2e test -> test
                "}
            .to_string(),
            ..Default::default()
        };

        let msg = format_output(&action, output);

        if let SuccessStyle::PushPrLink { text, link } = &msg.style {
            assert_eq!(text, "View Merge Request");
            assert_eq!(link, "https://example.com/test/test/-/merge_requests/99999");
        } else {
            panic!("Expected PushPrLink variant");
        }
    }

    #[test]
    fn a_toast_with_nothing_to_report_shows_a_check_and_one_with_news_a_branch() {
        let output = || RemoteCommandOutput {
            stdout: String::new(),
            stderr: String::new(),
            ..Default::default()
        };
        assert_eq!(
            toast_icon(&SuccessStyle::Toast),
            (IconName::Check, Color::Success)
        );
        assert_eq!(
            toast_icon(&SuccessStyle::ToastWithLog { output: output() }),
            (IconName::GitBranch, Color::Accent)
        );
        assert_eq!(
            toast_icon(&SuccessStyle::PushPrLink {
                text: String::new(),
                link: String::new()
            }),
            (IconName::GitBranch, Color::Accent)
        );
    }

    fn pull_message(stdout: &str) -> String {
        let action = RemoteAction::Pull(Remote {
            name: SharedString::new_static("origin"),
        });
        let output = RemoteCommandOutput {
            stdout: stdout.to_string(),
            ..Default::default()
        };
        format_output(&action, output).message
    }

    /// Git prints `create mode`, `delete mode` and `rename` lines after the
    /// diffstat summary, so the summary is not always the last line.
    #[test]
    fn a_pull_counts_files_from_the_summary_line_wherever_it_is() {
        assert_eq!(
            pull_message(indoc! {"
                Updating abc1234..def5678
                Fast-forward
                 src/a.rs | 2 +-
                 src/b.rs | 1 +
                 2 files changed, 2 insertions(+), 1 deletion(-)
                 create mode 100644 src/b.rs
            "}),
            "Received 2 file changes from origin"
        );
        assert_eq!(
            pull_message(indoc! {"
                Merge made by the 'ort' strategy.
                 src/a.rs | 2 +-
                 1 file changed, 1 insertion(+), 1 deletion(-)
                 delete mode 100644 src/old.rs
            "}),
            "Merged 1 file change from origin"
        );
        assert_eq!(
            pull_message(
                "Updating abc1234..def5678\r\nFast-forward\r\n src/a.rs | 2 +-\r\n 1 file changed, 1 insertion(+), 1 deletion(-)\r\n"
            ),
            "Received 1 file change from origin"
        );
    }

    /// With `merge.stat` off there is no summary to read. That is not an error: the generic message stands.
    #[test]
    fn a_pull_without_a_summary_line_falls_back_to_the_generic_message() {
        assert_eq!(
            pull_message("Updating abc1234..def5678\nFast-forward\n"),
            "Fast forwarded from origin"
        );
        assert_eq!(
            pull_message("Merge made by the 'ort' strategy.\n"),
            "Merged from origin"
        );
    }

    #[test]
    fn test_push_new_branch_no_link() {
        let action = RemoteAction::Push(
            SharedString::new_static("test_branch"),
            Remote {
                name: SharedString::new_static("test_remote"),
            },
        );

        let output = RemoteCommandOutput {
            stdout: String::new(),
            stderr: indoc! { "
                To http://example.com/test/test.git
                 * [new branch]      test -> test
                ",
            }
            .to_string(),
            ..Default::default()
        };

        let msg = format_output(&action, output);

        if let SuccessStyle::ToastWithLog { output } = &msg.style {
            assert_eq!(
                output.stderr,
                "To http://example.com/test/test.git\n * [new branch]      test -> test\n"
            );
        } else {
            panic!("Expected ToastWithLog variant");
        }
    }
}

/// The glyph and colour a result's toast carries: a check in the success colour when there was
/// nothing to do, the branch glyph in the accent when something moved.
fn toast_icon(style: &SuccessStyle) -> (IconName, Color) {
    match style {
        SuccessStyle::Toast => (IconName::Check, Color::Success),
        SuccessStyle::ToastWithLog { .. } | SuccessStyle::PushPrLink { .. } => {
            (IconName::GitBranch, Color::Accent)
        }
    }
}

/// Raises the status toast that reports what a fetch, pull or push actually
/// did. Shared by the git panel and the branch panel so the two never disagree
/// about how a push result reads. `repository_name` is the repository the command ran in, which
/// may no longer be the active one by the time it finishes; `None` leaves the name out of the log.
pub(crate) fn show_remote_output<T: 'static>(
    workspace: Entity<Workspace>,
    action: RemoteAction,
    info: RemoteCommandOutput,
    repository_name: Option<SharedString>,
    cx: &mut Context<T>,
) {
    workspace.update(cx, |workspace, cx| {
        let SuccessMessage { message, style } = format_output(&action, info);
        let workspace_weak = cx.weak_entity();
        let operation = action.name();
        let detail = match (&action, &style) {
            (RemoteAction::Fetch(_), SuccessStyle::ToastWithLog { output }) => {
                sync_detail(&output.stderr)
            }
            _ => None,
        };
        let status_toast = StatusToast::new(
            message,
            cx,
            move |this: StatusToast, _cx: &mut Context<StatusToast>| -> StatusToast {
                use SuccessStyle::*;
                let (icon_name, icon_color) = toast_icon(&style);
                let this = this.icon(Icon::new(icon_name).size(IconSize::Small).color(icon_color));
                let this = match detail {
                    Some(detail) => this.subtitle(detail),
                    None => this,
                };
                match style {
                    Toast => this,
                    ToastWithLog { output } => this.action(t("View Log"), move |window, cx| {
                        let header = output_header(
                            operation,
                            repository_name.as_ref().map(SharedString::as_str),
                            &output,
                        );
                        let body =
                            format!("stdout:\n{}\nstderr:\n{}", output.stdout, output.stderr);
                        workspace_weak
                            .update(cx, move |workspace, cx| {
                                crate::git_panel::open_output(
                                    operation, header, workspace, &body, window, cx,
                                )
                            })
                            .ok();
                    }),
                    PushPrLink { text, link } => {
                        this.action(text, move |_, cx: &mut gpui::App| cx.open_url(&link))
                    }
                }
                .dismiss_button(true)
            },
        );
        workspace.toggle_status_toast(status_toast, cx)
    });
}
