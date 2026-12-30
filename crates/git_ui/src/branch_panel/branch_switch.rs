//! Moving the checkout this window stands in to another local branch, and
//! starting an agent or a terminal on one.
//!
//! One checkout has one branch out at a time, and the agents running in it
//! read and write its files. So nothing here changes those files under a live
//! agent without asking, and starting something on another branch while the
//! checkout is busy -- uncommitted changes, or an agent at work -- gives it a
//! worktree of its own instead of switching at all.

use std::path::Path;

use anyhow::Context as _;
use git::{
    Oid,
    repository::{RepoPath, Worktree},
    stash::StashEntry,
};
use gpui::{AsyncApp, Entity, Window};
use i18n::{mark, t, tr, tr_message, tr_plural, translate};
use project::git_store::{Repository, RepositoryId};
use ui::prelude::*;
use util::ResultExt as _;

use crate::branch_panel::data::checkout_containing;
use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::tree::all_checkouts;

/// What to start on a branch once it is checked out somewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartOnBranch {
    /// An agent, by its id.
    Agent(String),
    Terminal,
}

/// How a switch treats the checkout's uncommitted changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carry {
    /// Plain `git switch`: git carries changes that do not clash with the
    /// branch, and refuses the switch when one would be overwritten.
    Git,
    /// Stash the changes, then switch: they wait in the stash for the branch
    /// they were made on.
    Stash,
    /// Stash, switch, then pop on the new branch: the changes move across even
    /// where plain `git switch` would refuse.
    BringAlong,
}

/// The paths with changes git tracks: edits, staged files, conflicts.
///
/// Untracked files are left out. `git switch` takes them along untouched and
/// refuses only the rare one the branch also has, so asking about them would
/// ask on nearly every switch in a repository with build output lying around
/// -- and stashing them would sweep that output into the stash, where a pop
/// onto a branch tracking the same path fails halfway.
fn tracked_changes(repo: &Entity<Repository>, cx: &App) -> Vec<RepoPath> {
    repo.read(cx)
        .cached_status()
        .filter(|entry| !entry.status.is_untracked() && !entry.status.is_ignored())
        .map(|entry| entry.repo_path)
        .collect()
}

fn has_tracked_changes(repo: &Entity<Repository>, cx: &App) -> bool {
    !tracked_changes(repo, cx).is_empty()
}

/// The message a stash made by leaving `branch` carries. Only an entry with
/// it is offered back on return: a stash the user made by hand on that
/// branch is theirs to apply, not this panel's.
pub(crate) fn switch_stash_message(branch: &str) -> String {
    format!("zode: switched away from {branch}")
}

fn is_switch_stash_for(entry: &StashEntry, branch: &str) -> bool {
    entry.branch.as_deref() == Some(branch) && entry.message == switch_stash_message(branch)
}

/// Stashes `paths` under `message`, returning the new entry's oid -- or
/// `None` when git made none, as it does, successfully, when the paths turn
/// out to match HEAD.
///
/// Told apart by reading the list before and after rather than trusting the
/// push: popping `stash@{0}` after a push that made nothing would apply
/// whatever older stash was on top, into a checkout it was never meant for.
/// A remote repository cannot read the list fresh, so there this fails before
/// anything is stashed.
pub(crate) async fn stash_tracked(
    repo: &Entity<Repository>,
    paths: Vec<RepoPath>,
    message: String,
    cx: &mut AsyncApp,
) -> anyhow::Result<Option<Oid>> {
    // `git stash push` with no paths stashes everything: never send that.
    if paths.is_empty() {
        return Ok(None);
    }
    let before = repo
        .update(cx, |repo, _| repo.load_stash_entries())
        .await??;
    repo.update(cx, |repo, cx| {
        repo.stash_entries_with_message(paths, message.clone(), cx)
    })
    .await?;
    let after = repo
        .update(cx, |repo, _| repo.load_stash_entries())
        .await?
        .with_context(|| {
            format!(
                "the changes were stashed as \"{message}\", but the stash could not be read back; they are still there"
            )
        })?;
    Ok(after
        .entries
        .iter()
        .find(|entry| entry.index == 0)
        .filter(|entry| !before.entries.iter().any(|old| old.oid == entry.oid))
        .map(|entry| entry.oid))
}

/// What git's `CONFLICT` lines name: the path of a content conflict, or the
/// whole description of any other kind, which puts the path in prose.
fn conflicted_paths(git_output: &str) -> Vec<&str> {
    git_output
        .lines()
        .filter(|line| line.starts_with("CONFLICT"))
        .filter_map(|line| {
            line.split_once("Merge conflict in ")
                .or_else(|| line.split_once("): "))
                .map(|(_, conflict)| conflict.trim())
        })
        .collect()
}

/// Puts the stash entry `oid` back, wherever in the list it is now, with
/// what was staged staged again, and only then drops it.
///
/// Applied and dropped rather than popped: a pop that conflicts leaves both
/// the markers and the entry, and the caller could not tell that from a
/// clean pop that failed to drop.
pub(crate) async fn restore_stash(
    repo: &Entity<Repository>,
    oid: Oid,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    let index_of = |stash: &git::stash::GitStash| {
        stash
            .entries
            .iter()
            .find(|entry| entry.oid == oid)
            .map(|entry| entry.index)
            .context(mark("the stash entry is no longer there"))
    };
    let stash = repo
        .update(cx, |repo, _| repo.load_stash_entries())
        .await??;
    let index = index_of(&stash)?;
    let applied = repo
        .update(cx, |repo, _| repo.stash_apply_restoring_index(index))
        .await?;
    if let Err(error) = applied {
        let output = format!("{error:#}");
        let conflicts = conflicted_paths(&output);
        if conflicts.is_empty() {
            return Err(error.context(mark(
                "the changes did not apply; they are kept in the stash",
            )));
        }
        anyhow::bail!(tr_message!(
            "the changes conflict with what is checked out in {files}. Those files now hold conflict markers to resolve; the changes are also kept in the stash.",
            files = conflicts.join(", ")
        ));
    }
    // Read again: a stash made or dropped elsewhere meanwhile moves the index.
    let stash = repo
        .update(cx, |repo, _| repo.load_stash_entries())
        .await??;
    let index = index_of(&stash)?;
    repo.update(cx, |repo, cx| repo.stash_drop(Some(index), cx))
        .await?
        .context(mark(
            "the changes were restored, but their stash entry could not be dropped",
        ))
}

/// What to ask before a switch, and the answers offered, in button order.
#[derive(Debug, PartialEq, Eq)]
struct SwitchQuestion {
    title: &'static str,
    detail: String,
    choices: Vec<(&'static str, Option<Carry>)>,
}

const OPEN_IN_NEW_WORKTREE: &str = mark("Open in New Worktree");

/// The question for a switch to `branch`, or `None` when there is nothing to
/// ask. `can_stash` is false in a remote repository: its stash list cannot be
/// read fresh, so a stash made there could not be found again to pop.
fn switch_question(
    branch: &str,
    live_agents: usize,
    dirty: bool,
    can_stash: bool,
) -> Option<SwitchQuestion> {
    if live_agents == 0 && !dirty {
        return None;
    }
    if live_agents == 0 && can_stash {
        return Some(SwitchQuestion {
            title: t("This checkout has uncommitted changes"),
            detail: tr!(
                "Stash & Switch keeps them in the stash for this branch, and offers them back when you return to it. Bring Changes Along moves them to {branch}. A new worktree for {branch} leaves this checkout as it is.",
                branch
            ),
            choices: vec![
                (t("Stash & Switch"), Some(Carry::Stash)),
                (t("Bring Changes Along"), Some(Carry::BringAlong)),
                (translate(OPEN_IN_NEW_WORKTREE), None),
                (t("Cancel"), None),
            ],
        });
    }
    if live_agents == 0 {
        return Some(SwitchQuestion {
            title: t("This checkout has uncommitted changes"),
            detail: tr!(
                "Switching carries them to {branch} where git can; git refuses the switch if one would be overwritten. Stashing is not available in a remote project. A new worktree for {branch} leaves this checkout as it is.",
                branch
            ),
            choices: vec![
                (t("Switch"), Some(Carry::Git)),
                (translate(OPEN_IN_NEW_WORKTREE), None),
                (t("Cancel"), None),
            ],
        });
    }
    let agents = match live_agents {
        1 => t("An agent is running in this checkout.").to_string(),
        live => tr_plural!(
            live,
            "{count} agent is running in this checkout.",
            "{count} agents are running in this checkout."
        ),
    };
    let changes = if dirty {
        t(
            "Uncommitted changes go with the switch where git can carry them; git refuses one that would overwrite them. Stashing is off while agents run: it would take their edits away mid-task.",
        )
    } else {
        ""
    };
    Some(SwitchQuestion {
        title: t("Switch branch while agents are running?"),
        detail: [
            agents.as_str(),
            " ",
            t(
                "Switching changes the files under them mid-task: they keep running, but what they read and write from then on is the other branch's.",
            ),
            if changes.is_empty() { "" } else { " " },
            changes,
            "\n\n",
            t("A new worktree for the branch leaves them undisturbed."),
        ]
        .concat(),
        choices: vec![
            (t("Switch Anyway"), Some(Carry::Git)),
            (translate(OPEN_IN_NEW_WORKTREE), None),
            (t("Cancel"), None),
        ],
    })
}

impl BranchPanel {
    /// Whether this panel's repositories are on this machine. Stashing for a
    /// switch needs the stash list read fresh, which a remote one cannot do.
    fn can_stash_for_switch(&self, cx: &App) -> bool {
        self.git_store(cx)
            .is_some_and(|git_store| git_store.read(cx).is_local())
    }

    /// Switches the checkout this window stands in to `branch`, asking first
    /// when that checkout has uncommitted changes or a live agent.
    ///
    /// Stashing is offered only with no agent running: it takes every changed
    /// file back to HEAD for a moment, and an agent mid-task would find its
    /// edits gone. The tabs are never closed or restarted -- only files change.
    pub(crate) fn switch_branch(
        &mut self,
        id: RepositoryId,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching {
            return;
        }
        let Some(repo) = self.repository(id, cx) else {
            return;
        };
        let live = self.live_agents_in_this_checkout(id, cx);
        let dirty = has_tracked_changes(&repo, cx);
        let Some(question) = switch_question(&branch, live, dirty, self.can_stash_for_switch(cx))
        else {
            self.run_switch(id, repo, branch, Carry::Git, None, window, cx);
            return;
        };

        let buttons = super::checkout_deletion::prompt_buttons(&question.choices);
        let worktree_answer = question
            .choices
            .iter()
            .position(|(label, _)| *label == translate(OPEN_IN_NEW_WORKTREE));
        let carries = question
            .choices
            .iter()
            .map(|(_, carry)| *carry)
            .collect::<Vec<_>>();
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            question.title,
            Some(&question.detail),
            &buttons,
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            let Some(answer) = prompt.await.ok() else {
                return;
            };
            panel
                .update_in(cx, |panel, window, cx| {
                    if Some(answer) == worktree_answer {
                        panel.open_branch_in_new_worktree(id, branch, None, window, cx);
                    } else if let Some(Some(carry)) = carries.get(answer) {
                        panel.run_switch(id, repo, branch, *carry, None, window, cx);
                    }
                })
                .log_err();
        })
        .detach();
    }

    /// Starts an agent or a terminal on `branch`.
    ///
    /// A checkout with nothing in flight just switches, then starts it. One
    /// with uncommitted changes or a live agent is left alone: the branch gets
    /// a worktree of its own, and the start happens there.
    pub(crate) fn start_on_branch(
        &mut self,
        id: RepositoryId,
        branch: String,
        start: StartOnBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching {
            return;
        }
        let Some(repo) = self.repository(id, cx) else {
            return;
        };
        let busy = self.live_agents_in_this_checkout(id, cx) > 0 || has_tracked_changes(&repo, cx);
        if busy {
            self.open_branch_in_new_worktree(id, branch, Some(start), window, cx);
        } else {
            self.run_switch(id, repo, branch, Carry::Git, Some(start), window, cx);
        }
    }

    fn run_switch(
        &mut self,
        id: RepositoryId,
        repo: Entity<Repository>,
        branch: String,
        carry: Carry,
        start: Option<StartOnBranch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching {
            return;
        }
        let stashes = carry != Carry::Git;
        let action = format!("Switch to {branch}");
        // Checked again here, not only when the question was asked: an agent
        // started while the prompt was up would have its edits stashed away.
        if stashes && self.live_agents_in_this_checkout(id, cx) > 0 {
            let refusal = gpui::Task::ready(Err(anyhow::anyhow!(mark(
                "an agent started in this checkout while you were deciding; stashing now would take its edits away. Nothing was changed."
            ))));
            self.report_failure(refusal, action, window, cx);
            return;
        }
        if stashes && !self.can_stash_for_switch(cx) {
            let refusal = gpui::Task::ready(Err(anyhow::anyhow!(mark(
                "stashing for a switch is not available in a remote project. Nothing was changed."
            ))));
            self.report_failure(refusal, action, window, cx);
            return;
        }
        let workspace = self.workspace.clone();
        let checkout_path = self
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.path.to_path_buf());
        let tracked = tracked_changes(&repo, cx);
        let leaving = repo
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        let stash_message = switch_stash_message(leaving.as_deref().unwrap_or(t("(no branch)")));
        // By oid, not index: the index moves whenever a stash is made or
        // dropped, here or anywhere else, before the offer is answered.
        let waiting = repo
            .read(cx)
            .cached_stash()
            .entries
            .iter()
            .find(|entry| is_switch_stash_for(entry, &branch))
            .map(|entry| entry.oid);
        self.switching = true;
        cx.notify();
        let switch = cx.spawn_in(window, async move |panel, cx| {
            let stashed = if stashes {
                stash_tracked(&repo, tracked, stash_message, cx).await?
            } else {
                None
            };
            if let Err(error) =
                crate::branch_service::checkout(repo.clone(), branch.clone(), cx).await
            {
                if let Some(oid) = stashed {
                    // Back where they were: the switch did not happen, so the
                    // changes belong in this checkout, not in the stash.
                    restore_stash(&repo, oid, cx).await.context(mark(
                        "the switch failed, and putting the changes back failed too",
                    ))?;
                }
                return Err(error);
            }
            if carry == Carry::BringAlong
                && let Some(oid) = stashed
            {
                restore_stash(&repo, oid, cx).await.with_context(|| {
                    format!("switched to {branch}, but bringing the changes along failed")
                })?;
            }
            // Before anything is started: restoring rewrites files, and an
            // agent started first would see them change under it. Changes
            // brought along are on the branch already, so nothing is offered
            // over them.
            if carry != Carry::BringAlong
                && let Some(oid) = waiting
            {
                let prompt = panel.update_in(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Info,
                        &tr!("Restore the changes stashed on {branch}?", branch),
                        Some(t("They were stashed when this checkout left the branch.")),
                        &[
                            gpui::PromptButton::new(t("Restore")),
                            gpui::PromptButton::new(t("Not Now")),
                        ],
                        cx,
                    )
                })?;
                if prompt.await.ok() == Some(0) {
                    restore_stash(&repo, oid, cx)
                        .await
                        .context(mark("restoring the stashed changes failed"))?;
                }
            }
            // The stash and the switch rewrote files; a file event may come
            // late (or not at all on some platforms), and the next switch
            // decides from this status whether the checkout is clean.
            repo.update(cx, |repo, cx| repo.rescan_and_wait(cx)).await;
            // Only once git has switched: started before, it would begin its
            // work on the branch being left.
            if let Some(start) = start {
                workspace.update_in(cx, |workspace, window, cx| match start {
                    StartOnBranch::Agent(agent) => {
                        agent_ui::AgentView::open_tracked(
                            workspace,
                            &agent,
                            Default::default(),
                            window,
                            cx,
                        );
                    }
                    StartOnBranch::Terminal => {
                        terminal_view::TerminalView::deploy(
                            workspace,
                            &workspace::NewCenterTerminal {
                                working_directory: checkout_path,
                                local: false,
                            },
                            window,
                            cx,
                        );
                    }
                })?;
            }
            anyhow::Ok(())
        });
        // Cleared whichever way the switch ends, failures included: a flag
        // left set would ignore every switch after.
        let task = cx.spawn(async move |panel, cx| {
            let result = switch.await;
            panel
                .update(cx, |panel, cx| {
                    panel.switching = false;
                    cx.notify();
                })
                .log_err();
            result
        });
        self.report_failure(task, action, window, cx);
    }

    /// Agents with a live CLI in the checkout this window has `id` open at.
    ///
    /// Asked of the tabs as they are at the click, not of the rows: a tab opened
    /// since the last rebuild is not in them yet, and missing it would switch
    /// the files under a running agent without asking. Matched to a checkout by
    /// the rule its card uses, `checkout_containing`.
    pub(crate) fn live_agents_in_this_checkout(&self, id: RepositoryId, cx: &App) -> usize {
        let Some(repo) = self.repos.iter().find(|repo| repo.id == id) else {
            return 0;
        };
        live_agents_in_checkout(&repo.path, &repo.worktrees, cx)
    }
}

/// `live_agents_in_this_checkout` for a view that has a repository and not the
/// panel's rows, such as the commit graph. Must not be called from inside an
/// update of an agent tab or of a workspace.
pub fn live_agents_in_repository(repository: &Repository, cx: &App) -> usize {
    let checkouts = all_checkouts(
        &repository.work_directory_abs_path,
        None,
        None,
        &repository.linked_worktrees,
    );
    live_agents_in_checkout(&repository.work_directory_abs_path, &checkouts, cx)
}

fn live_agents_in_checkout(path: &Path, checkouts: &[Worktree], cx: &App) -> usize {
    agent_ui::all_agent_tabs(cx)
        .iter()
        .filter(|view| {
            let tab = view.read(cx);
            tab.is_working(cx)
                && tab.workspace().upgrade().is_some_and(|workspace| {
                    let roots = workspace.read(cx).root_paths(cx);
                    checkout_containing(checkouts, &roots)
                        .is_some_and(|checkout| checkout.path.as_path() == path)
                })
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::{Carry, conflicted_paths, switch_question};

    fn carries(branch: &str, live: usize, dirty: bool, can_stash: bool) -> Vec<Option<Carry>> {
        switch_question(branch, live, dirty, can_stash)
            .map(|question| {
                question
                    .choices
                    .into_iter()
                    .map(|(_, carry)| carry)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_clean_idle_checkout_switches_without_asking() {
        assert_eq!(switch_question("feature", 0, false, true), None);
        assert_eq!(switch_question("feature", 0, false, false), None);
    }

    /// A remote repository cannot read its stash fresh, so a stash made there
    /// could not be found again to pop: it is never offered.
    #[test]
    fn a_remote_repository_is_never_offered_a_stash() {
        for (live, dirty) in [(0, true), (1, true), (2, false)] {
            let offered = carries("feature", live, dirty, false);
            assert!(
                !offered.is_empty(),
                "asked for {live} agents, dirty {dirty}"
            );
            assert!(
                offered
                    .iter()
                    .all(|carry| !matches!(carry, Some(Carry::Stash | Carry::BringAlong))),
                "{offered:?}"
            );
        }
    }

    #[test]
    fn a_local_dirty_idle_checkout_is_offered_both_stashes() {
        let offered = carries("feature", 0, true, true);
        assert!(offered.contains(&Some(Carry::Stash)));
        assert!(offered.contains(&Some(Carry::BringAlong)));
    }

    #[test]
    fn running_agents_are_never_offered_a_stash() {
        let offered = carries("feature", 1, true, true);
        assert_eq!(offered, vec![Some(Carry::Git), None, None]);
    }

    #[test]
    fn conflicts_are_read_from_git_output() {
        let output = "Failed to apply stash:\nAuto-merging src/main.rs\nCONFLICT (content): Merge conflict in src/main.rs\nCONFLICT (content): Merge conflict in a b/c.rs\n";
        assert_eq!(conflicted_paths(output), vec!["src/main.rs", "a b/c.rs"]);
        assert_eq!(
            conflicted_paths(
                "CONFLICT (modify/delete): gone.rs deleted in Updated upstream and modified in Stashed changes."
            ),
            vec!["gone.rs deleted in Updated upstream and modified in Stashed changes."]
        );
        assert!(conflicted_paths("error: Your local changes would be overwritten").is_empty());
    }
}
