//! Decides which agent sessions deleting a checkout would take, what the
//! confirmation says about it, and what has to be done before Git is told to
//! remove it, the same from the branch panel and from the worktree picker.
//! Nothing here removes anything -- that is kept apart, so that destructive
//! code can be reviewed separately from the rules that decide what it reaches.
//!
//! ## The rule that governs this file
//!
//! A worktree path is **never** mapped forward onto a provider's own store
//! directory. Claude's store directory is a lossy encoding of the cwd a
//! session ran in -- `/a/b-c` and `/a-b-c` both become `-a-b-c` (see
//! `agent_sessions::claude::ClaudeProvider`'s own doc) -- so a forward map
//! from "this worktree" to "that directory" can delete a *different*
//! project's transcripts, and nobody notices until they are gone. The only
//! safe route is the indexed sessions: each one's `cwd` was read out of its
//! own transcript, not guessed from a path, and `SessionSummary::is_within`
//! is a whole-component prefix match against that real value. Nothing below
//! ever builds a store path out of `worktree` itself -- every path a delete
//! could take comes from a session's own `Deletion`, resolved by its
//! provider.
//!
//! ## Nested worktrees
//!
//! `git worktree add <worktree>/inner` is legal, and `inner` survives the
//! removal of its parent. A plain prefix match against `worktree` alone
//! would sweep `inner`'s sessions too, so [`plan_session_deletion`] drops any
//! session that also falls within one of `other_live_worktrees` before it is
//! ever counted.
//!
//! A worktree merely sharing a name prefix (`/repo/wt-a` vs. `/repo/wt-ab`)
//! needs no such guard: `SessionSummary::is_within` compares whole path
//! components, so the two never match each other in the first place.
//!
//! ## Canonicalisation
//!
//! If a provider recorded a canonicalised cwd (`/private/var/...`) for a
//! worktree the caller passes as `/var/...`, the match misses and that
//! transcript survives the delete. That is the safe direction to fail in --
//! a leftover, not a loss -- so `worktree` and `other_live_worktrees` are
//! compared exactly as given, with no canonicalisation on either side.
//! Canonicalising `worktree` before the match would only widen what a
//! destructive operation can reach, which is the wrong direction to "fix"
//! this in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_sessions::{AgentKind, SessionIndex, SessionProvider};
use agent_ui::{BackgroundAgents, is_inside};
use anyhow::{Context as _, Result, anyhow, bail};
use git::{Oid, repository::Worktree as GitWorktree};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Entity, PromptButton, PromptLevel, SharedString,
    Task, WeakEntity, Window,
};
use i18n::{error_text, mark, t, tr, tr_message, tr_plural, translate};
use project::{Project, git_store::Repository};
use remote::same_remote_connection_identity;
use util::ResultExt as _;
use workspace::Workspace;
use workspace::pane::SaveIntent;

/// The scope sentence [`confirm_detail`] passes to `agent_ui::delete_all_detail`.
///
/// Not `agent_ui::PROJECT_SCOPE`: that sentence disclaims a search box the
/// session-history panel has and a checkout confirmation does not. A
/// checkout's scope is the worktree being removed, stated plainly instead.
const WORKTREE_SCOPE: &str = mark("Every session that ran in this worktree goes.");

/// Said before every removal: `git worktree remove` takes what Git ignores
/// without asking.
pub(crate) const IGNORED_FILES_GO: &str = mark(
    "Files Git ignores in a removed worktree, such as a copied .env or local databases, are \
     deleted with it.",
);

const AGENTS_ARE_STOPPED: &str =
    mark("Any agent still running in this worktree will be stopped first.");

/// Where a project's agent sessions are, which decides who may plan -- and
/// who carries out -- the deletion of a checkout's sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionsLiveOn {
    /// A local project's: this machine's stores, deleted here.
    ThisMachine,
    /// A project opened over a remote server: that host's stores, deleted
    /// there by agent and id.
    RemoteHost,
    /// A collaboration guest's: a collaborator's machine nothing here can ask.
    Elsewhere,
}

impl SessionsLiveOn {
    pub(crate) fn of(project: &project::Project) -> Self {
        if project.is_local() {
            Self::ThisMachine
        } else if project.is_via_remote_server() {
            Self::RemoteHost
        } else {
            Self::Elsewhere
        }
    }
}

/// The indexed sessions that ran inside `worktree` and inside none of
/// `other_live_worktrees` (the nested-worktree guard above).
fn sessions_in_checkout<'a>(
    index: &'a SessionIndex,
    worktree: &Path,
    other_live_worktrees: &'a [PathBuf],
) -> impl Iterator<Item = &'a agent_sessions::SessionSummary> {
    let roots = [worktree.to_path_buf()];
    index.sessions().iter().filter(move |session| {
        session.is_within(&roots) && !session.is_within(other_live_worktrees)
    })
}

/// Which indexed sessions deleting `worktree` would take.
///
/// Selects every session whose real `cwd` is within `worktree` and within
/// none of `other_live_worktrees` (the nested-worktree guard above), then
/// resolves what each one's own provider says a delete of it would take.
///
/// Providers are resolved once per [`AgentKind`] that actually appears in the
/// scoped sessions, not once per session: two of the four canonicalise a path
/// when asked, and a plan holding many sessions from one agent has no reason
/// to build a provider per row.
pub(crate) fn plan_session_deletion(
    index: &SessionIndex,
    worktree: &Path,
    other_live_worktrees: &[PathBuf],
) -> agent_ui::DeleteAll {
    let mut providers: HashMap<AgentKind, Arc<dyn SessionProvider>> = HashMap::new();
    let scoped =
        sessions_in_checkout(index, worktree, other_live_worktrees).filter_map(|session| {
            let provider = providers
                .entry(session.agent)
                .or_insert_with(|| agent_sessions::provider_for(session.agent));
            // A conversation opened over several folders is not this checkout's
            // alone, and removing the checkout does not take it.
            if provider.spans_several_folders(session) {
                return None;
            }
            let deletion = provider.deletion(session);
            Some((session, deletion))
        });
    agent_ui::plan_delete_all(scoped)
}

/// The sessions removing the checkout at `path` would take with it, from the
/// index of the host they live on.
///
/// A remote project's plan names its sessions and nothing else: this machine
/// has none of their files, and a path built here for one would be a local
/// path that merely spells the remote one. The host decides what goes when
/// the plan is carried out. A guest's plans nothing; the worktree itself is
/// still removed, by git.
pub(crate) fn checkout_session_plan(
    lives_on: SessionsLiveOn,
    index: Option<&agent_sessions::SessionIndex>,
    path: &Path,
    other_live_worktrees: &[PathBuf],
) -> agent_ui::DeleteAll {
    match (lives_on, index) {
        (SessionsLiveOn::ThisMachine, Some(index)) => {
            plan_session_deletion(index, path, other_live_worktrees)
        }
        // Whether an Antigravity conversation spans several folders is in the
        // host's store, which nothing here reads; one is not taken on a guess.
        (SessionsLiveOn::RemoteHost, Some(index)) => agent_ui::DeleteAll::on_host(
            sessions_in_checkout(index, path, other_live_worktrees)
                .filter(|session| !matches!(session.agent, AgentKind::Antigravity)),
        ),
        _ => agent_ui::DeleteAll {
            targets: Vec::new(),
            total_bytes: 0,
        },
    }
}

/// What removing the worktree does, for a deletion that reaches no sessions.
///
/// A worktree on a branch says so by name: the branch outlives the worktree
/// unless the reader takes it too, and a branch left behind is what makes
/// creating a worktree of the same name fail later.
fn checkout_removal_detail(label: &str, path: &Path, head: &CheckoutHead) -> String {
    let path = path.display();
    let removal = match head {
        CheckoutHead::Branch(branch) => tr!(
            "{label}\n\nThe worktree at {path} will be removed. Its branch {branch} stays unless you \
             delete it too; it is kept anyway while it holds commits not yet merged \
             into its upstream or the current branch.",
            label,
            path,
            branch
        ),
        CheckoutHead::DetachedAndHeld => tr!(
            "{label}\n\nThe worktree at {path} will be removed. No branch is checked out in it, \
             and no commit is lost with it.",
            label,
            path
        ),
        CheckoutHead::DetachedWithCommits {
            commit,
            count,
            problem,
            new_branch,
        } => {
            let problem = problem.as_deref().unwrap_or_default();
            let mut removal = match (count, commit) {
                (Some(count), Some(commit)) => tr_plural!(
                    *count,
                    "{label}\n\nThe worktree at {path} will be removed. No branch or tag holds the \
                     last commit up to {head}: it goes with it, and Git deletes it after a while.",
                    "{label}\n\nThe worktree at {path} will be removed. No branch or tag holds the \
                     last {count} commits up to {head}: they go with it, and Git deletes them \
                     after a while.",
                    label,
                    path,
                    head = short_commit(commit)
                ),
                (_, Some(commit)) => tr!(
                    "{label}\n\nThe worktree at {path} will be removed. Zode could not check \
                     whether a branch or tag holds its commits up to {head}{problem}: any that \
                     none holds go with it.",
                    label,
                    path,
                    head = short_commit(commit),
                    problem
                ),
                (_, None) => tr!(
                    "{label}\n\nThe worktree at {path} will be removed. Zode could not check \
                     whether a branch or tag holds its commits{problem}: any that none holds go \
                     with it.",
                    label,
                    path,
                    problem
                ),
            };
            if let Some(branch) = new_branch {
                removal.push_str("\n\n");
                removal.push_str(&tr!(
                    "Create Branch {branch} keeps them on a branch, then removes the worktree.",
                    branch
                ));
            }
            removal
        }
    };
    format!("{removal}\n\n{}", translate(IGNORED_FILES_GO))
}

fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// The confirmation body for deleting the checkout at `path` (labelled
/// `label`), standing on `head`, given what `plan` would additionally take and
/// how many agents are at work in it.
///
/// A non-empty plan appends `agent_ui::delete_all_detail` (which already
/// separates the recoverable trash count from opencode's unrecoverable
/// own-store count and reports the byte total, worded against
/// [`WORKTREE_SCOPE`]), and a running agent the line saying it is stopped,
/// whatever sessions go.
pub(crate) fn confirm_detail(
    label: &str,
    path: &Path,
    head: &CheckoutHead,
    plan: &agent_ui::DeleteAll,
    live_agents: usize,
) -> String {
    let mut detail = checkout_removal_detail(label, path, head);
    if !plan.is_empty() {
        let sessions = agent_ui::delete_all_detail(
            plan.trashed(),
            plan.commanded(),
            plan.total_bytes,
            translate(WORKTREE_SCOPE),
        );
        detail = format!("{detail}\n\n{sessions}");
    }
    if live_agents > 0 {
        detail = format!("{detail}\n\n{}", translate(AGENTS_ARE_STOPPED));
    }
    detail
}

const AGENT_DID_NOT_STOP: &str =
    mark("The worktree was not removed: an agent running in it did not stop.");

/// One value for each agent the host runs in `agents`' checkout, true when a
/// tab shows it.
pub(super) async fn kept_agents(
    agents: &BackgroundAgents,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<bool>> {
    let attached = cx.update(|_, cx| agents.attached(cx))?;
    attached.await.map_err(kept_agents_unreached)
}

fn kept_agents_unreached(error: anyhow::Error) -> anyhow::Error {
    anyhow!(tr_message!(
        "The worktree was not removed: the agents running in the background could not be \
         reached: {error}",
        error = format!("{error:#}")
    ))
}

/// What a button in the delete-worktree prompt takes besides the worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeleteChoice {
    pub(crate) take_sessions: bool,
    pub(crate) delete_branch: bool,
    pub(crate) keep_commits: bool,
}

/// What a checkout's HEAD stands on, which decides what the delete question
/// says about its commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CheckoutHead {
    Branch(String),
    /// Detached, with every commit held by something that stays.
    DetachedAndHeld,
    /// Detached, with commits that may go with the checkout.
    DetachedWithCommits {
        commit: Option<String>,
        /// `None` when it could not be counted.
        count: Option<usize>,
        problem: Option<String>,
        /// The branch offered to keep them on, which no branch is called yet.
        new_branch: Option<String>,
    },
}

impl CheckoutHead {
    /// The commit and the number of commits that would go with the checkout.
    /// The rest only words the question.
    fn at_stake(&self) -> Option<(Option<&str>, Option<usize>)> {
        match self {
            Self::DetachedWithCommits { commit, count, .. } => Some((commit.as_deref(), *count)),
            Self::Branch(_) | Self::DetachedAndHeld => None,
        }
    }
}

/// The prompt's buttons, each paired with what pressing it decides; `None` is
/// Cancel, always last.
///
/// One list rather than a label array and a separate index mapping, so the
/// button a reader presses and the thing it does cannot drift apart as routes
/// are added. With nothing to take besides the worktree, it is today's
/// `["Delete", "Cancel"]`. Each extra -- sessions, a branch -- adds the route
/// that takes it, and "Delete Worktree Only" stays so keeping both is never
/// reachable only through Cancel. A detached HEAD that alone holds commits adds
/// the route that puts them on a branch first.
pub(crate) fn confirm_choices(
    plan: &agent_ui::DeleteAll,
    head: &CheckoutHead,
) -> Vec<(SharedString, Option<DeleteChoice>)> {
    let has_branch = matches!(head, CheckoutHead::Branch(_));
    let worktree_only = DeleteChoice {
        take_sessions: false,
        delete_branch: false,
        keep_commits: false,
    };
    let with_sessions = DeleteChoice {
        take_sessions: true,
        ..worktree_only
    };
    let with_branch = DeleteChoice {
        delete_branch: true,
        ..worktree_only
    };
    let everything = DeleteChoice {
        take_sessions: true,
        delete_branch: true,
        ..worktree_only
    };
    let mut choices = match (plan.is_empty(), has_branch) {
        (true, false) => vec![(t("Delete"), Some(worktree_only))],
        (true, true) => vec![
            (t("Delete Worktree and Branch"), Some(with_branch)),
            (t("Delete Worktree Only"), Some(worktree_only)),
        ],
        (false, false) => vec![
            (t("Delete Worktree and Sessions"), Some(with_sessions)),
            (t("Delete Worktree Only"), Some(worktree_only)),
        ],
        (false, true) => vec![
            (t("Delete Worktree, Branch and Sessions"), Some(everything)),
            (t("Delete Worktree and Sessions"), Some(with_sessions)),
            (t("Delete Worktree and Branch"), Some(with_branch)),
            (t("Delete Worktree Only"), Some(worktree_only)),
        ],
    };
    choices.push((t("Cancel"), None));
    let mut choices: Vec<(SharedString, Option<DeleteChoice>)> = choices
        .into_iter()
        .map(|(label, choice)| (label.into(), choice))
        .collect();
    if let CheckoutHead::DetachedWithCommits {
        new_branch: Some(branch),
        ..
    } = head
    {
        let keep = DeleteChoice {
            keep_commits: true,
            ..worktree_only
        };
        choices.insert(
            0,
            (tr!("Create Branch {branch}", branch).into(), Some(keep)),
        );
    }
    choices
}

/// The buttons of a prompt from its choices, the last of which is always Cancel.
/// Escape takes the button that is marked so, whatever language it is written in.
pub(crate) fn prompt_buttons<Label: Clone + Into<SharedString>, Choice>(
    choices: &[(Label, Choice)],
) -> Vec<PromptButton> {
    let last = choices.len().saturating_sub(1);
    choices
        .iter()
        .enumerate()
        .map(|(index, (label, _))| {
            if index == last {
                PromptButton::cancel(label.clone())
            } else {
                PromptButton::new(label.clone())
            }
        })
        .collect()
}

/// Reads the prompt's answer against the very list it was built from. A
/// dismissed prompt, or an index past the end, is Cancel.
pub(crate) fn choice_for(
    choices: &[(SharedString, Option<DeleteChoice>)],
    answer: Option<usize>,
) -> Option<DeleteChoice> {
    answer
        .and_then(|index| choices.get(index))
        .and_then(|(_, choice)| *choice)
}

/// A delete of one checkout, from the question to the moment Git is told to
/// remove it.
pub(crate) struct PendingDelete {
    pub(crate) repository: Entity<Repository>,
    pub(crate) project: Entity<Project>,
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    /// The branch in the list the delete was asked from, for a checkout Git
    /// does not list.
    pub(crate) listed_branch: Option<String>,
    pub(crate) other_live_worktrees: Vec<PathBuf>,
    pub(crate) plan: agent_ui::DeleteAll,
}

/// What the user agreed to, and what the checkout stood on when they did.
pub(crate) struct Agreed {
    pub(crate) choice: DeleteChoice,
    pub(crate) head: CheckoutHead,
}

impl PendingDelete {
    /// Asks whether to delete the checkout, and makes the branch when that is
    /// the answer. `None` for Cancel.
    pub(crate) async fn ask(&self, cx: &mut AsyncWindowContext) -> Result<Option<Agreed>> {
        // What was last asked about, whether it said agents would be stopped,
        // and the answer.
        let mut answered: Option<(CheckoutHead, bool, DeleteChoice)> = None;
        loop {
            let head = self.head(cx).await;
            let live_agents = self.live_agents(cx).await?;
            // Asked again when commits were made, or an agent started, while
            // the question was open.
            if let Some((asked, warned, choice)) = answered.take()
                && asked == head
                && (warned || live_agents == 0)
            {
                return Ok(Some(Agreed { choice, head }));
            }
            let detail = confirm_detail(&self.label, &self.path, &head, &self.plan, live_agents);
            let choices = confirm_choices(&self.plan, &head);
            let prompt = cx.update(|window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    t("Delete this worktree?"),
                    Some(&detail),
                    &prompt_buttons(&choices),
                    cx,
                )
            })?;
            let Some(choice) = choice_for(&choices, prompt.await.ok()) else {
                return Ok(None);
            };
            if choice.keep_commits
                && let CheckoutHead::DetachedWithCommits {
                    commit: Some(commit),
                    new_branch: Some(branch),
                    ..
                } = &head
            {
                // The name was free when the question was put, which can be
                // hours ago, and `update_ref` moves a branch that has it.
                let branches = self
                    .repository
                    .update(cx, |repository, _| repository.branches())
                    .await??;
                if branches.iter().any(|existing| existing.name() == branch) {
                    bail!(tr_message!(
                        "The worktree was not removed: a branch called {branch} was made while \
                         the question was open. Remove the worktree again.",
                        branch
                    ));
                }
                let is_local = cx.update(|_, cx| self.project.read(cx).is_local())?;
                self.repository
                    .update(cx, |repository, _| {
                        let ref_name = format!("refs/heads/{branch}");
                        if is_local {
                            // An old value of zeros: only if there is no such ref,
                            // whoever may have made one since the list was read.
                            let no_ref = "0".repeat(commit.len());
                            repository.update_ref_from(ref_name, commit.clone(), no_ref)
                        } else {
                            // The request to a remote host carries no old value.
                            repository.update_ref(ref_name, commit.clone())
                        }
                    })
                    .await??;
                let now = self.head(cx).await;
                let moved_on = matches!(
                    &now,
                    CheckoutHead::DetachedWithCommits { commit: now, .. }
                        if now.as_ref() != Some(commit)
                );
                if !moved_on {
                    return Ok(Some(Agreed { choice, head: now }));
                }
                continue;
            }
            answered = Some((head, live_agents > 0, choice));
        }
    }

    /// What has to happen between the delete tasks and Git: the agents in the
    /// checkout are ended, and what was committed until then is looked at.
    pub(crate) async fn make_way(
        &self,
        agreed: &Agreed,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let tabs = cx.update(|_, cx| {
            agent_tabs_rooted_in(&self.project, &self.path, &self.other_live_worktrees, cx)
        })?;
        let background = cx.update(|_, cx| self.background_agents(cx))?;
        let has_kept_agents = match &background {
            Some(agents) => !kept_agents(agents, cx).await?.is_empty(),
            None => false,
        };
        if !tabs.is_empty() || has_kept_agents || agreed.choice.take_sessions {
            // Ending them for a removal Git refuses would gain nothing.
            let checked = self
                .repository
                .update(cx, |repository, _| {
                    repository.check_worktree_removal(self.path.clone())
                })
                .await?;
            match checked {
                Ok(Some(refusal)) => bail!(refusal),
                Ok(None) => {}
                Err(error) => log::warn!(
                    "could not check whether Git would remove {}: {error:#}",
                    self.path.display()
                ),
            }
            let targets: &[agent_ui::DeleteTarget] = if agreed.choice.take_sessions {
                &self.plan.targets
            } else {
                &[]
            };
            let exited = cx.update(|_, cx| stop_agents_and_wait(&tabs, targets, cx))?;
            if !exited.await {
                bail!(AGENT_DID_NOT_STOP);
            }
            // Those with no tab left to stop them.
            if let Some(background) = &background {
                let ended = cx.update(|_, cx| background.end(cx))?;
                if !ended.await.map_err(kept_agents_unreached)? {
                    bail!(AGENT_DID_NOT_STOP);
                }
            }
        }
        let head = self.head(cx).await;
        if let Some(at_stake) = head.at_stake()
            && agreed.head.at_stake() != Some(at_stake)
        {
            bail!(mark(
                "The worktree was not removed: its HEAD moved while it was being deleted. Delete \
                 it again."
            ));
        }
        Ok(())
    }

    /// How many agents the question is to say will be stopped: those at work
    /// in a tab, and those kept running with none.
    async fn live_agents(&self, cx: &mut AsyncWindowContext) -> Result<usize> {
        let working = cx.update(|_, cx| {
            agent_tabs_rooted_in(&self.project, &self.path, &self.other_live_worktrees, cx)
                .iter()
                .filter(|(_, view)| view.read(cx).is_working(cx))
                .count()
        })?;
        let without_a_tab = match cx.update(|_, cx| self.background_agents(cx))? {
            // The delete itself refuses, and says why, while they cannot be asked.
            Some(agents) => kept_agents(&agents, cx)
                .await
                .log_err()
                .unwrap_or_default()
                .iter()
                .filter(|shown| !**shown)
                .count(),
            None => 0,
        };
        Ok(working + without_a_tab)
    }

    /// The agents the agent host runs in the checkout, which are of this machine.
    fn background_agents(&self, cx: &App) -> Option<BackgroundAgents> {
        self.project
            .read(cx)
            .is_local()
            .then(|| BackgroundAgents::in_checkout(self.path.clone(), &self.other_live_worktrees))
    }

    /// Asked of Git each time: the list the delete was asked from can be behind
    /// what an agent has done since.
    async fn head(&self, cx: &mut AsyncWindowContext) -> CheckoutHead {
        let listed = self
            .repository
            .update(cx, |repository, _| repository.worktrees())
            .await
            .map_err(anyhow::Error::from)
            .and_then(|worktrees| worktrees);
        let unchecked = |problem: Option<String>| CheckoutHead::DetachedWithCommits {
            commit: None,
            count: None,
            problem,
            new_branch: None,
        };
        let worktrees = match listed {
            Ok(worktrees) => worktrees,
            Err(error) => return unchecked(Some(format!(" ({})", error_text(&error)))),
        };
        let Some(worktree) = worktrees.iter().find(|worktree| worktree.path == self.path) else {
            return self
                .listed_branch
                .clone()
                .map_or_else(|| unchecked(None), CheckoutHead::Branch);
        };
        if let Some(branch) = worktree.branch_name() {
            return CheckoutHead::Branch(branch.to_string());
        }
        let commit = worktree.sha.to_string();
        let (count, problem) = match self.commits_held_only_here(&worktrees, cx).await {
            Ok(Some(0)) => return CheckoutHead::DetachedAndHeld,
            Ok(count) => (count, None),
            Err(error) => (None, Some(format!(" ({})", error_text(&error)))),
        };
        let new_branch = self.free_branch_name(&commit, cx).await;
        CheckoutHead::DetachedWithCommits {
            commit: Some(commit),
            count,
            problem,
            new_branch,
        }
    }

    /// How many commits only the checkout's own HEAD holds. `None` where it
    /// cannot be counted: the checkout is on another machine.
    async fn commits_held_only_here(
        &self,
        worktrees: &[GitWorktree],
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<usize>> {
        let Some(fs) = self.project.read_with(cx, |project, _| {
            project.is_local().then(|| project.fs().clone())
        }) else {
            return Ok(None);
        };
        // What another checkout stands on does not go with this one.
        let others = || {
            worktrees
                .iter()
                .filter(|worktree| worktree.path != self.path)
        };
        let elsewhere: Oid = others()
            .find(|worktree| worktree.is_main)
            .or_else(|| others().next())
            .context("no other checkout to compare with")?
            .sha
            .parse()?;
        cx.background_spawn(commits_left_behind_in(fs, self.path.clone(), elsewhere))
            .await
            .map(Some)
    }

    /// A branch name for `commit` that no branch has yet, `None` when the
    /// branches cannot be read: an existing one is never moved.
    async fn free_branch_name(&self, commit: &str, cx: &mut AsyncWindowContext) -> Option<String> {
        let branches = self
            .repository
            .update(cx, |repository, _| repository.branches())
            .await
            .log_err()?
            .log_err()?;
        let taken: HashSet<&str> = branches.iter().map(|branch| branch.name()).collect();
        let name = format!("detached-{}", short_commit(commit));
        std::iter::once(name.clone())
            .chain((2..).map(|number| format!("{name}-{number}")))
            .find(|candidate| !taken.contains(candidate.as_str()))
    }
}

/// Asked of a repository opened on the checkout itself: the project holds none
/// for it, and another checkout's would answer about its own HEAD.
async fn commits_left_behind_in(
    fs: Arc<dyn fs::Fs>,
    checkout: PathBuf,
    elsewhere: Oid,
) -> Result<usize> {
    let repository = fs.open_repo(&checkout.join(".git"), Some(Path::new("git")))?;
    repository.commits_left_behind(elsewhere).await
}

/// Every agent tab of any window of `project`'s machine whose agent is in
/// `worktree` and not in a worktree nested inside it, running or not.
pub(crate) fn agent_tabs_rooted_in(
    project: &Entity<Project>,
    worktree: &Path,
    other_live_worktrees: &[PathBuf],
    cx: &App,
) -> Vec<(Entity<Workspace>, Entity<agent_ui::AgentView>)> {
    let nested: Vec<&PathBuf> = other_live_worktrees
        .iter()
        .filter(|other| is_inside(other, worktree))
        .collect();
    agent_ui::all_agent_tabs(cx)
        .into_iter()
        .filter_map(|view| {
            let workspace = view.read(cx).workspace().upgrade()?;
            let is_there = is_on_same_machine(project, workspace.read(cx).project(), cx)
                && is_agent_in(&view, workspace.read(cx), worktree, &nested, cx);
            is_there.then_some((workspace, view))
        })
        .collect()
}

/// Whether a path names the same folder for both projects.
pub(super) fn is_on_same_machine(
    project: &Entity<Project>,
    other: &Entity<Project>,
    cx: &App,
) -> bool {
    if project == other {
        return true;
    }
    let (project, other) = (project.read(cx), other.read(cx));
    // A guest's folders are on a collaborator's machine, whichever that is.
    !project.is_via_collab()
        && !other.is_via_collab()
        && same_remote_connection_identity(
            project.remote_connection_options(cx).as_ref(),
            other.remote_connection_options(cx).as_ref(),
        )
}

/// Whether the agent of `view` is in `checkout` and not in a checkout nested in
/// it, by where its process is or where it was started. A tab with no process
/// tells neither, and counts for its workspace's folders.
fn is_agent_in(
    view: &Entity<agent_ui::AgentView>,
    workspace: &Workspace,
    checkout: &Path,
    nested: &[&PathBuf],
    cx: &App,
) -> bool {
    let terminal = view
        .read(cx)
        .terminal()
        .map(|terminal| terminal.read(cx).terminal().read(cx));
    let mut folders: Vec<PathBuf> = terminal
        .into_iter()
        .flat_map(|terminal| {
            let started_in = terminal
                .task()
                .and_then(|task| task.spawned_task.cwd.clone());
            [terminal.working_directory(), started_in]
        })
        .flatten()
        .filter(|folder| !folder.as_os_str().is_empty())
        .collect();
    if folders.is_empty() {
        folders = workspace
            .root_paths(cx)
            .iter()
            .map(|root| root.to_path_buf())
            .collect();
    }
    folders.iter().any(|folder| {
        is_inside(folder, checkout) && !nested.iter().any(|other| is_inside(folder, other))
    })
}

/// Every agent tab this window can reach that is running in `worktree`,
/// paired with the workspace that owns it -- `Workspace::pane_for` is
/// per-workspace, so [`close_agent_tabs`] needs to know which workspace's
/// panes to search, not just which view to close.
///
/// A tab counts by where its agent is, as [`is_agent_in`] tells it, and only
/// on the machine of `panel_workspace`'s project, whose checkout this is. The
/// workspaces walked come from two sources, de-duplicated by entity:
/// `panel_workspace` (the workspace the branch panel itself belongs to) and
/// whatever `other_reachable_workspaces` the caller
/// passes -- in practice `MultiWorkspace::retained_workspaces()`, the
/// checkouts this window has open but is not currently showing.
///
/// That list comes in as a parameter instead of being derived here from a
/// `Window`, because it cannot be: reaching a `MultiWorkspace` through
/// `WindowHandle::read`/`::update` fails ("window not found") for the very
/// window a caller is already inside, and holding `&Window` at all means
/// being there. A caller with `&MultiWorkspace` already in hand -- from its
/// own `window_handle.update(cx, ...)` inside a spawned task, the way
/// `worktree_service.rs` reaches `MultiWorkspace` -- already has
/// `retained_workspaces()` for free and just passes it through.
///
/// Two tab populations are deliberately left unreached here, not silently
/// approximated: other windows (`cx.windows()` could reach them, but closing
/// tabs in a window the user is not looking at promises more than a checkout
/// menu ever has), and floating-pane tabs (`Workspace::items_of_type` walks
/// `self.panes`; a `FloatingPane` owns its pane outside that list).
pub(crate) fn agent_tabs_in(
    worktree: &Path,
    panel_workspace: &WeakEntity<Workspace>,
    other_reachable_workspaces: &[Entity<Workspace>],
    cx: &App,
) -> Vec<(Entity<Workspace>, Entity<agent_ui::AgentView>)> {
    let Some(panel_workspace) = panel_workspace.upgrade() else {
        return Vec::new();
    };
    let project = panel_workspace.read(cx).project();

    let mut seen = HashSet::with_capacity(other_reachable_workspaces.len() + 1);
    let mut tabs = Vec::new();
    for workspace in std::iter::once(&panel_workspace).chain(other_reachable_workspaces) {
        if !seen.insert(workspace.entity_id())
            || !is_on_same_machine(project, workspace.read(cx).project(), cx)
        {
            continue;
        }
        for view in workspace.read(cx).items_of_type::<agent_ui::AgentView>(cx) {
            if is_agent_in(&view, workspace.read(cx), worktree, &[], cx) {
                tabs.push((workspace.clone(), view));
            }
        }
    }
    tabs
}

/// Ends the agents of every tab [`agent_tabs_in`] found and of every tab
/// running one of `targets` wherever it is, and resolves `true` once all of
/// them have exited, `false` when one outlived the wait. Taken before the
/// tabs close, so a closing tab does not answer its CLI's exit with a shell.
pub(crate) fn stop_agents_and_wait(
    tabs: &[(Entity<Workspace>, Entity<agent_ui::AgentView>)],
    targets: &[agent_ui::DeleteTarget],
    cx: &mut App,
) -> Task<bool> {
    let views: Vec<_> = tabs.iter().map(|(_, view)| view.clone()).collect();
    let in_checkout = agent_ui::stop_agent_tabs_and_wait(&views, cx);
    let running_targets = agent_ui::close_session_tabs_and_wait(
        targets.iter().map(|target| (target.agent, &target.id)),
        cx,
    );
    cx.background_executor()
        .spawn(async move { in_checkout.await & running_targets.await })
}

/// Closes every tab [`agent_tabs_in`] found, which is enough to kill its CLI:
/// `AgentView` does not override `Item::is_dirty`, so `SaveIntent::Skip` fires
/// no save prompt here -- an agent tab has nothing to save, and a prompt would
/// stack a second modal on the one the user just answered to get here.
/// Dropping the closed tab's `TerminalView` then runs `Drop for Terminal`,
/// which asks the CLI to shut down and kills it if that does not land in time.
///
/// Runs as its own spawned task rather than against a `Window` the caller
/// might already be inside: a caller holding `panel_workspace` (or the
/// window's `MultiWorkspace`) leased and updating one of these same
/// workspaces synchronously is exactly the abort this codebase has hit
/// before (`split_for_drop`, `show_error_toast`). Spawning gives each
/// workspace's `update_in` its own later turn, once nothing above it is
/// mid-update.
pub(crate) fn close_agent_tabs(
    tabs: Vec<(Entity<Workspace>, Entity<agent_ui::AgentView>)>,
    window: &Window,
    cx: &App,
) -> Task<()> {
    window.spawn(cx, async move |cx| {
        let mut closing = Vec::with_capacity(tabs.len());
        for (workspace, view) in tabs {
            let item_id = view.entity_id();
            let pane_close = workspace.update_in(cx, |workspace, window, cx| {
                workspace.pane_for(&view).map(|pane| {
                    pane.update(cx, |pane, cx| {
                        pane.close_item_by_id(item_id, SaveIntent::Skip, window, cx)
                    })
                })
            });
            match pane_close {
                Ok(Some(task)) => closing.push(task),
                Ok(None) => {}
                Err(err) => {
                    log::error!("failed to reach an agent tab's workspace to close it: {err:#}")
                }
            }
        }
        for close in closing {
            close.await.log_err();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_in(cwd: &str) -> agent_sessions::SessionSummary {
        let cwd = PathBuf::from(cwd);
        agent_sessions::SessionSummary {
            id: std::sync::Arc::from("a"),
            agent: agent_sessions::AgentKind::Claude,
            title: "a".to_string(),
            preview: String::new(),
            preview_speaker: None,
            log_path: Some(cwd.join("a.jsonl")),
            cwd,
            branch: None,
            model: None,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            log_bytes: 1024,
        }
    }

    #[test]
    fn escape_finds_the_cancel_button_in_any_language() {
        let _language = i18n::set_language_for_test("vi");
        let plan = checkout_session_plan(
            SessionsLiveOn::ThisMachine,
            None,
            Path::new("/repo/wt-a"),
            &[],
        );
        let choices = confirm_choices(&plan, &on_branch("feature"));
        let buttons = prompt_buttons(&choices);
        let cancels: Vec<bool> = buttons.iter().map(PromptButton::is_cancel).collect();
        assert_eq!(cancels, [false, false, true]);
        assert_eq!(buttons[2].label().as_ref(), "Huỷ");
    }

    /// The index is the host's, so a remote checkout's sessions are planned
    /// -- by agent and id only, nested worktrees still guarded -- for the host
    /// to delete. Nothing in the plan names a path on this machine.
    #[test]
    fn removing_a_remote_checkout_plans_its_sessions_for_the_host() {
        let index = agent_sessions::SessionIndex::new(vec![
            SessionSummary {
                id: Arc::from("outer"),
                ..session_in("/home/me/repo/wt")
            },
            SessionSummary {
                id: Arc::from("inner"),
                ..session_in("/home/me/repo/wt/inner")
            },
        ]);
        let checkout = Path::new("/home/me/repo/wt");
        let nested = [PathBuf::from("/home/me/repo/wt/inner")];

        let plan =
            checkout_session_plan(SessionsLiveOn::RemoteHost, Some(&index), checkout, &nested);

        let planned: Vec<&str> = plan
            .targets
            .iter()
            .map(|target| target.id.as_ref())
            .collect();
        assert_eq!(planned, vec!["outer"]);
        assert!(
            plan.targets.iter().all(agent_ui::DeleteTarget::is_on_host),
            "a remote target carries no path or command of this machine's"
        );
        assert_eq!(
            plan.trashed(),
            1,
            "the host moves its transcript to its trash"
        );
        assert_eq!(plan.total_bytes, 1024);
    }

    #[test]
    fn a_guest_checkout_plans_no_session_deletion() {
        let index = agent_sessions::SessionIndex::new(vec![session_in("/home/me/repo/wt")]);
        let checkout = Path::new("/home/me/repo/wt");

        let local = checkout_session_plan(SessionsLiveOn::ThisMachine, Some(&index), checkout, &[]);
        assert_eq!(
            local.count(),
            1,
            "the fixture must be one a local plan takes"
        );

        let guest = checkout_session_plan(SessionsLiveOn::Elsewhere, Some(&index), checkout, &[]);
        assert!(
            guest.is_empty(),
            "sessions on a collaborator's machine are nobody's here to delete"
        );
    }

    use agent_sessions::SessionSummary;
    use gpui::TestAppContext;
    use std::time::SystemTime;

    async fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = util::command::new_command("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(arguments)
            .current_dir(directory)
            .output()
            .await
            .expect("running git");
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Against Git itself: the fake answers with a number it was handed.
    #[gpui::test]
    async fn a_detached_worktrees_own_commits_are_counted_by_git(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("a temporary directory");
        let main = directory.path().join("main");
        let tree = directory.path().join("tree");
        std::fs::create_dir(&main).expect("the main checkout");
        git(&main, &["init", "-q"]).await;
        git(&main, &["commit", "-q", "--allow-empty", "-m", "first"]).await;
        let address = tree.to_string_lossy().into_owned();
        git(&main, &["worktree", "add", "-q", "--detach", &address]).await;
        let elsewhere: Oid = git(&main, &["rev-parse", "HEAD"])
            .await
            .parse()
            .expect("a commit");
        let fs: Arc<dyn fs::Fs> = Arc::new(fs::RealFs::new(None, cx.executor()));

        let at_first = commits_left_behind_in(fs.clone(), tree.clone(), elsewhere).await;
        assert_eq!(at_first.expect("counted"), 0);

        git(&tree, &["commit", "-q", "--allow-empty", "-m", "only here"]).await;
        git(&tree, &["commit", "-q", "--allow-empty", "-m", "and here"]).await;
        let with_commits = commits_left_behind_in(fs, tree.clone(), elsewhere).await;
        assert_eq!(with_commits.expect("counted"), 2);
    }

    /// A Claude session: `deletion()` reports `Trash` only when `log_path` is
    /// set, `Nothing` otherwise -- so this builder controls that shape by
    /// giving each session a log path under its own `cwd`.
    fn claude_session(id: &str, cwd: &str) -> SessionSummary {
        let cwd = PathBuf::from(cwd);
        let log_path = cwd.join(format!("{id}.jsonl"));
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Claude,
            title: id.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd,
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: Some(log_path),
            log_bytes: 1024,
        }
    }

    /// An opencode session: `deletion()` always reports `Command` -- opencode
    /// has no file of its own this editor can trash.
    fn opencode_session(id: &str, cwd: &str) -> SessionSummary {
        SessionSummary {
            agent: AgentKind::OpenCode,
            ..claude_session(id, cwd)
        }
    }

    #[test]
    fn a_session_inside_the_worktree_is_taken() {
        let index = SessionIndex::new(vec![claude_session("a", "/repo/wt-a")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        assert_eq!(plan.count(), 1);
        assert_eq!(plan.targets[0].id.as_ref(), "a");
    }

    #[test]
    fn a_session_in_a_nested_live_worktree_is_not_taken() {
        let index = SessionIndex::new(vec![
            claude_session("outer", "/repo/wt-a"),
            claude_session("inner", "/repo/wt-a/inner"),
        ]);
        let other_live = [PathBuf::from("/repo/wt-a/inner")];
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &other_live);
        assert_eq!(plan.count(), 1);
        assert_eq!(plan.targets[0].id.as_ref(), "outer");
    }

    #[test]
    fn a_sibling_worktree_sharing_a_name_prefix_is_untouched() {
        let index = SessionIndex::new(vec![claude_session("sibling", "/repo/wt-ab")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        assert!(plan.is_empty());
    }

    #[test]
    fn a_worktree_with_no_sessions_produces_an_empty_plan() {
        let index = SessionIndex::new(vec![claude_session("elsewhere", "/repo/other")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        assert!(plan.is_empty());
    }

    #[test]
    fn a_worktree_with_no_sessions_keeps_todays_prompt_exactly() {
        let plan = agent_ui::DeleteAll {
            targets: Vec::new(),
            total_bytes: 0,
        };
        let detail = detail_for(&CheckoutHead::DetachedAndHeld, &plan, 0);
        assert_eq!(
            detail,
            format!(
                "wt-a\n\nThe worktree at /repo/wt-a will be removed. No branch is checked out \
                 in it, and no commit is lost with it.\n\n{IGNORED}"
            )
        );
        assert_eq!(
            labels(&confirm_choices(&plan, &CheckoutHead::DetachedAndHeld)),
            ["Delete", "Cancel"]
        );
    }

    const IGNORED: &str = "Files Git ignores in a removed worktree, such as a copied .env or \
                           local databases, are deleted with it.";
    const STOPPED_FIRST: &str = "Any agent still running in this worktree will be stopped first.";

    fn on_branch(branch: &str) -> CheckoutHead {
        CheckoutHead::Branch(branch.to_string())
    }

    fn detached_with(count: Option<usize>, commit: Option<&str>) -> CheckoutHead {
        CheckoutHead::DetachedWithCommits {
            commit: commit.map(str::to_string),
            count,
            problem: None,
            new_branch: commit.map(|_| "detached-abc1234".to_string()),
        }
    }

    fn detail_for(head: &CheckoutHead, plan: &agent_ui::DeleteAll, live_agents: usize) -> String {
        confirm_detail("wt-a", Path::new("/repo/wt-a"), head, plan, live_agents)
    }

    fn no_sessions() -> agent_ui::DeleteAll {
        agent_ui::DeleteAll {
            targets: Vec::new(),
            total_bytes: 0,
        }
    }

    #[test]
    fn a_branch_keeps_its_wording_and_ignored_files_are_said_to_go() {
        let detail = detail_for(&on_branch("feature"), &no_sessions(), 0);
        assert_eq!(
            detail,
            format!(
                "wt-a\n\nThe worktree at /repo/wt-a will be removed. Its branch feature stays \
                 unless you delete it too; it is kept anyway while it holds commits not yet \
                 merged into its upstream or the current branch.\n\n{IGNORED}"
            )
        );
    }

    #[test]
    fn commits_only_a_detached_head_holds_are_named_and_offered_a_branch() {
        let head = detached_with(Some(2), Some("abc1234def"));
        let detail = detail_for(&head, &no_sessions(), 0);
        assert!(
            detail.contains("No branch or tag holds the last 2 commits up to abc1234:"),
            "{detail}"
        );
        assert!(!detail.contains("commits stay"), "{detail}");
        assert!(
            detail.contains("Create Branch detached-abc1234 keeps them on a branch"),
            "{detail}"
        );
        assert!(detail.contains(IGNORED), "{detail}");

        let choices = confirm_choices(&no_sessions(), &head);
        assert_eq!(
            labels(&choices),
            ["Create Branch detached-abc1234", "Delete", "Cancel"]
        );
        assert_eq!(
            choice_for(&choices, Some(0)),
            Some(DeleteChoice {
                take_sessions: false,
                delete_branch: false,
                keep_commits: true,
            })
        );
    }

    #[test]
    fn one_commit_is_said_as_one() {
        let detail = detail_for(
            &detached_with(Some(1), Some("abc1234def")),
            &no_sessions(),
            0,
        );
        assert!(
            detail.contains("No branch or tag holds the last commit up to abc1234:"),
            "{detail}"
        );
    }

    #[test]
    fn commits_that_cannot_be_counted_are_not_said_to_stay() {
        let head = detached_with(None, Some("abc1234def"));
        let detail = detail_for(&head, &no_sessions(), 0);
        assert!(detail.contains("could not check"), "{detail}");
        assert!(detail.contains("up to abc1234"), "{detail}");
        assert_eq!(
            labels(&confirm_choices(&no_sessions(), &head))[0],
            "Create Branch detached-abc1234"
        );

        let nameless = detached_with(None, None);
        let detail = detail_for(&nameless, &no_sessions(), 0);
        assert!(detail.contains("could not check"), "{detail}");
        assert!(!detail.contains("Create Branch"), "{detail}");
        assert_eq!(
            labels(&confirm_choices(&no_sessions(), &nameless)),
            ["Delete", "Cancel"],
            "there is no commit to make a branch at"
        );
    }

    /// The sentence follows the agents that run, not the sessions that go.
    #[test]
    fn a_running_agent_is_said_to_be_stopped_whatever_sessions_go() {
        let index = SessionIndex::new(vec![claude_session("a", "/repo/wt-a")]);
        let with_sessions = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        for plan in [no_sessions(), with_sessions] {
            let running = detail_for(&on_branch("feature"), &plan, 1);
            assert!(running.contains(STOPPED_FIRST), "{running}");
            let idle = detail_for(&on_branch("feature"), &plan, 0);
            assert!(!idle.contains("agent"), "{idle}");
        }
    }

    fn labels(choices: &[(SharedString, Option<DeleteChoice>)]) -> Vec<&str> {
        choices.iter().map(|(label, _)| label.as_ref()).collect()
    }

    /// A worktree on a branch names it, and offers to take it: without that
    /// route a deleted worktree's branch stays behind and blocks creating a
    /// worktree of the same name again.
    #[test]
    fn a_worktree_on_a_branch_offers_to_delete_it() {
        let plan = agent_ui::DeleteAll {
            targets: Vec::new(),
            total_bytes: 0,
        };
        let detail = detail_for(&on_branch("feature"), &plan, 0);
        assert!(detail.contains("Its branch feature stays unless you delete it too"));

        let choices = confirm_choices(&plan, &on_branch("feature"));
        assert_eq!(
            labels(&choices),
            [
                "Delete Worktree and Branch",
                "Delete Worktree Only",
                "Cancel"
            ]
        );
        assert_eq!(
            choice_for(&choices, Some(0)),
            Some(DeleteChoice {
                take_sessions: false,
                delete_branch: true,
                keep_commits: false
            })
        );
        assert_eq!(
            choice_for(&choices, Some(1)),
            Some(DeleteChoice {
                take_sessions: false,
                delete_branch: false,
                keep_commits: false
            })
        );
        assert_eq!(choice_for(&choices, Some(2)), None);
        assert_eq!(choice_for(&choices, None), None);
    }

    /// With sessions and a branch both in play, every combination that keeps
    /// something is still one press away, and each button does what it says.
    #[test]
    fn sessions_and_a_branch_each_keep_their_own_route() {
        let index = SessionIndex::new(vec![claude_session("a", "/repo/wt-a")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        let choices = confirm_choices(&plan, &on_branch("feature"));
        for (label, choice) in &choices {
            let Some(choice) = choice else {
                assert_eq!(label.as_ref(), "Cancel");
                continue;
            };
            assert_eq!(
                label.contains("Sessions"),
                choice.take_sessions,
                "{label} must take sessions exactly when it says so"
            );
            assert_eq!(
                label.contains("Branch"),
                choice.delete_branch,
                "{label} must take the branch exactly when it says so"
            );
        }
        assert_eq!(
            choices.last().map(|(label, _)| label.as_ref()),
            Some("Cancel")
        );
    }

    #[test]
    fn a_plan_holding_only_trashed_sessions_says_they_are_recoverable() {
        let index = SessionIndex::new(vec![claude_session("a", "/repo/wt-a")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        let detail = detail_for(&CheckoutHead::DetachedAndHeld, &plan, 0);
        assert!(detail.contains("will move to the trash"));
        assert!(detail.contains("can be recovered from there"));
        assert!(detail.contains(WORKTREE_SCOPE));
        assert!(!detail.contains("cannot be undone"));
    }

    #[test]
    fn a_plan_holding_an_opencode_session_says_it_cannot_be_undone() {
        let index = SessionIndex::new(vec![opencode_session("a", "/repo/wt-a")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        let detail = detail_for(&CheckoutHead::DetachedAndHeld, &plan, 0);
        assert!(detail.contains("their agents' own"));
        assert!(detail.contains("This cannot be undone."));
        assert!(detail.contains(WORKTREE_SCOPE));
    }

    #[test]
    fn a_mixed_plan_names_both_the_trashed_and_the_commanded_counts() {
        let index = SessionIndex::new(vec![
            claude_session("trashed", "/repo/wt-a"),
            opencode_session("commanded", "/repo/wt-a"),
        ]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        let detail = detail_for(&CheckoutHead::DetachedAndHeld, &plan, 0);
        assert!(detail.contains("1 session will move to the trash"));
        assert!(detail.contains("1 session will be deleted from their"));
        assert!(detail.contains("This cannot be undone."));
        assert!(detail.contains(WORKTREE_SCOPE));
    }

    #[test]
    fn the_prompt_names_the_byte_total_and_the_count() {
        let index = SessionIndex::new(vec![
            claude_session("a", "/repo/wt-a"),
            claude_session("b", "/repo/wt-a"),
        ]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        assert_eq!(plan.total_bytes, 2048);
        let detail = detail_for(&CheckoutHead::DetachedAndHeld, &plan, 0);
        assert!(detail.contains("2 sessions will move to the trash (2 KB)"));
    }

    #[test]
    fn the_buttons_offer_a_worktree_only_route_when_sessions_exist() {
        let index = SessionIndex::new(vec![claude_session("a", "/repo/wt-a")]);
        let plan = plan_session_deletion(&index, Path::new("/repo/wt-a"), &[]);
        assert_eq!(
            labels(&confirm_choices(&plan, &CheckoutHead::DetachedAndHeld)),
            [
                "Delete Worktree and Sessions",
                "Delete Worktree Only",
                "Cancel"
            ]
        );
    }
}

/// Processes with nothing behind them: the test says when they exit, and sees
/// whether they were told to.
#[cfg(test)]
pub(crate) mod fakes {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use futures::channel::mpsc::{UnboundedReceiver, unbounded};
    use gpui::{AppContext as _, Entity, VisualTestContext};
    use terminal::terminal_settings::{AlternateScroll, CursorShape};
    use terminal_view::TerminalView;
    use workspace::Workspace;

    pub(crate) struct FakeProcess {
        terminal: Entity<terminal::Terminal>,
        commands: UnboundedReceiver<terminal::RemoteTerminalCommand>,
    }

    impl FakeProcess {
        pub(crate) fn was_told_to_stop(&mut self) -> bool {
            let mut stopped = false;
            while let Ok(command) = self.commands.try_recv() {
                stopped |= matches!(command, terminal::RemoteTerminalCommand::Close);
            }
            stopped
        }

        pub(crate) fn exit(&self, cx: &mut VisualTestContext) {
            self.terminal.update(cx, |terminal, cx| {
                terminal.remote_process_exited(Some(0), cx)
            });
            cx.run_until_parked();
            // The wait for an exit looks again on a timer.
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
        }
    }

    /// A terminal not yet shown anywhere, running `task` when there is one.
    /// `directory` is where its process works on this machine; without one it
    /// is a terminal of a remote host, which cannot be asked.
    fn terminal_in(
        workspace: &Entity<Workspace>,
        directory: Option<&Path>,
        task: Option<task::SpawnInTerminal>,
        cx: &mut VisualTestContext,
    ) -> (Entity<TerminalView>, FakeProcess) {
        let (commands, received) = unbounded();
        let directory = directory.map(PathBuf::from);
        workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().downgrade();
            let weak_workspace = workspace.weak_handle();
            let (completion_tx, completion_rx) = smol::channel::unbounded();
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_remote_backed(
                    commands,
                    terminal::RemoteBackedOptions {
                        task: task.map(|spawned_task| terminal::TaskState {
                            status: terminal::TaskStatus::Running,
                            completion_rx,
                            spawned_task,
                        }),
                        completion_tx: Some(completion_tx),
                        title_override: None,
                        local_process: directory.map(|directory| terminal::LocalProcess {
                            working_directory: Some(directory),
                            ..Default::default()
                        }),
                    },
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    util::paths::PathStyle::local(),
                )
                .expect("a terminal with nothing behind it builds")
                .subscribe(cx)
            });
            let process = FakeProcess {
                terminal: terminal.clone(),
                commands: received,
            };
            let view =
                cx.new(|cx| TerminalView::new(terminal, weak_workspace, None, project, window, cx));
            (view, process)
        })
    }

    fn show_terminal(
        workspace: &Entity<Workspace>,
        view: Entity<TerminalView>,
        cx: &mut VisualTestContext,
    ) {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(view), None, false, window, cx);
        });
        cx.run_until_parked();
    }

    /// A terminal tab of `workspace` with a shell-like process in `directory`.
    pub(crate) fn open_terminal(
        workspace: &Entity<Workspace>,
        directory: &Path,
        cx: &mut VisualTestContext,
    ) -> FakeProcess {
        let task = Some(task::SpawnInTerminal::default());
        let (view, process) = terminal_in(workspace, Some(directory), task, cx);
        show_terminal(workspace, view, cx);
        process
    }

    /// A terminal tab of `workspace` on a remote host: a shell Zode started in
    /// no folder it named, or `task`.
    pub(crate) fn open_remote_terminal(
        workspace: &Entity<Workspace>,
        task: Option<task::SpawnInTerminal>,
        cx: &mut VisualTestContext,
    ) -> FakeProcess {
        let process = open_mirror(workspace, task, cx);
        process.terminal.update(cx, |terminal, _| {
            terminal.set_started_on_host(None);
        });
        process
    }

    /// A terminal tab of `workspace` with a shell Zode started in `folder` of a
    /// remote host.
    pub(crate) fn open_remote_shell_in(
        workspace: &Entity<Workspace>,
        folder: &Path,
        cx: &mut VisualTestContext,
    ) -> FakeProcess {
        let process = open_mirror(workspace, None, cx);
        process.terminal.update(cx, |terminal, _| {
            terminal.set_started_on_host(Some(folder.to_path_buf()));
        });
        process
    }

    /// A terminal tab of `workspace` showing a terminal of another computer.
    pub(crate) fn open_mirror(
        workspace: &Entity<Workspace>,
        task: Option<task::SpawnInTerminal>,
        cx: &mut VisualTestContext,
    ) -> FakeProcess {
        let (view, process) = terminal_in(workspace, None, task, cx);
        show_terminal(workspace, view, cx);
        process
    }

    /// An agent tab at work in a window of its own on `project`.
    pub(crate) fn live_agent_over(
        project: Entity<project::Project>,
        directory: Option<&Path>,
        task: task::SpawnInTerminal,
        cx: &mut VisualTestContext,
    ) -> (Entity<Workspace>, FakeProcess) {
        let (workspace, other) = cx
            .cx
            .add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let (view, process) = terminal_in(&workspace, directory, Some(task), other);
        let tab = workspace.update_in(other, |workspace, window, cx| {
            let project = workspace.project().clone();
            let weak_workspace = workspace.weak_handle();
            let tab = cx.new(|cx| {
                agent_ui::AgentView::test_new(
                    project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    zode_actions::agent::AgentViewMode::Terminal,
                    project,
                    weak_workspace,
                    agent_ui::SessionOrigin::new(agent_ui::SessionIntent::Untracked, None),
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
            tab
        });
        tab.update(other, |tab, cx| tab.simulate_terminal(view, cx));
        other.run_until_parked();
        (workspace, process)
    }

    /// An agent at work in a window of its own on `checkout`.
    pub(crate) async fn live_agent_in(
        fs: Arc<fs::FakeFs>,
        checkout: &Path,
        cx: &mut VisualTestContext,
    ) -> FakeProcess {
        let project = project::Project::test(fs, [checkout], &mut cx.cx).await;
        live_agent_over(project, Some(checkout), Default::default(), cx).1
    }
}

/// [`agent_tabs_in`] and [`close_agent_tabs`] need a real `Workspace` (they
/// read `root_paths` and walk panes), so these run as `gpui::test`s rather
/// than the plain `#[test]`s above. No test starts a real agent CLI --
/// `AgentView::open_tracked` builds the tab and returns; there is no agent
/// binary in a test environment for `AgentView::new`'s own `start` to find,
/// so the tab lands in an errored state deterministically rather than
/// spawning a real pty. What is asserted is the tab's presence and its
/// removal, not anything about a process.
#[cfg(test)]
mod agent_tab_tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;
    use workspace::MultiWorkspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            // Its own in-memory database, per test -- otherwise every test in
            // this binary shares the process-wide fallback and the ones that
            // write agent-view rows in parallel intermittently lose the table
            // lock.
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    async fn workspace_rooted_at<'a>(
        cx: &'a mut TestAppContext,
        root: &str,
    ) -> (Entity<Workspace>, &'a mut gpui::VisualTestContext) {
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(root, json!({ "file.txt": "contents" }))
            .await;
        let project = project::Project::test(fs, [root.as_ref()], cx).await;
        cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx))
    }

    async fn open_agent_tab(workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext) {
        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn tabs_in_the_removed_checkout_are_closed(cx: &mut TestAppContext) {
        init_test(cx);
        let (workspace, cx) = workspace_rooted_at(cx, "/repo/wt-a").await;
        open_agent_tab(&workspace, cx).await;
        open_agent_tab(&workspace, cx).await;

        let worktree = Path::new("/repo/wt-a");
        let panel_workspace = workspace.downgrade();
        let tabs = workspace.read_with(cx, |_workspace, cx| {
            agent_tabs_in(worktree, &panel_workspace, &[], cx)
        });
        assert_eq!(tabs.len(), 2, "both open tabs belong to this checkout");

        let close = workspace.update_in(cx, |_workspace, window, cx| {
            close_agent_tabs(tabs, window, cx)
        });
        close.await;
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(
                workspace.items_of_type::<agent_ui::AgentView>(cx).count(),
                0,
                "closing an agent tab has to remove it, not merely stop tracking it"
            );
        });
    }

    #[gpui::test]
    async fn tabs_in_another_checkout_are_left_alone(cx: &mut TestAppContext) {
        init_test(cx);
        let (workspace, cx) = workspace_rooted_at(cx, "/repo/wt-b").await;
        open_agent_tab(&workspace, cx).await;

        let worktree = Path::new("/repo/wt-a");
        let panel_workspace = workspace.downgrade();
        let tabs = workspace.read_with(cx, |_workspace, cx| {
            agent_tabs_in(worktree, &panel_workspace, &[], cx)
        });
        assert!(
            tabs.is_empty(),
            "a tab rooted outside the removed worktree must not be collected"
        );
    }

    /// The panel's own workspace (`workspace_b`) is rooted elsewhere; the tab
    /// only turns up through the `other_reachable_workspaces` a caller passes
    /// in -- in production, `MultiWorkspace::retained_workspaces()`, read by
    /// whoever already holds `&MultiWorkspace`, never re-derived by this
    /// function itself. See `agent_tabs_in`'s own doc for why it cannot
    /// re-derive that list from a `Window`.
    #[gpui::test]
    async fn a_retained_workspace_in_this_window_is_covered(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree("/repo/wt-a", json!({ "file.txt": "contents" }))
            .await;
        fs.insert_tree("/repo/wt-b", json!({ "file.txt": "contents" }))
            .await;
        let project_a = project::Project::test(fs.clone(), ["/repo/wt-a".as_ref()], cx).await;
        let project_b = project::Project::test(fs.clone(), ["/repo/wt-b".as_ref()], cx).await;

        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| MultiWorkspace::test_new(project_a.clone(), window, cx));

        let workspace_a =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        open_agent_tab(&workspace_a, cx).await;

        // Retains `workspace_a` before a second workspace activates, the way
        // switching checkouts does -- so it survives in `retained_workspaces`
        // rather than being torn down when `workspace_b` becomes active.
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.test_enable_background_retention(cx);
        });
        let workspace_b = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.test_add_workspace(project_b.clone(), window, cx)
        });
        cx.run_until_parked();

        let retained = multi_workspace.read_with(cx, |multi_workspace, _| {
            multi_workspace.retained_workspaces().to_vec()
        });

        let worktree = Path::new("/repo/wt-a");
        let panel_workspace = workspace_b.downgrade();
        let tabs = workspace_b.read_with(cx, |_workspace_b, cx| {
            agent_tabs_in(worktree, &panel_workspace, &retained, cx)
        });
        assert_eq!(
            tabs.len(),
            1,
            "the tab lives in a retained workspace, not the panel's own"
        );
        assert_eq!(tabs[0].0.entity_id(), workspace_a.entity_id());
    }

    #[gpui::test]
    async fn closing_no_tabs_is_not_an_error(cx: &mut TestAppContext) {
        init_test(cx);
        let (workspace, cx) = workspace_rooted_at(cx, "/repo/wt-a").await;

        let close = workspace.update_in(cx, |_workspace, window, cx| {
            close_agent_tabs(Vec::new(), window, cx)
        });
        close.await;
    }
}
