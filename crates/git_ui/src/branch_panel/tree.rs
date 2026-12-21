//! Flattening the panel's contents into one list of rows.
//!
//! The tree is built by a plain function rather than rendered recursively, for
//! two reasons. `uniform_list` needs to know its length up front to virtualise,
//! and a pure `Vec<TreeRow>` can be asserted against in a test without standing
//! up a window. Everything about *what* the panel shows is decided here;
//! `render_tree` only decides how a row looks.

use std::sync::Arc;

use agent_sessions::SubagentSummary;
use git::repository::{Branch, Worktree as GitWorktree};
use gpui::{App, SharedString};
use project::git_store::RepositoryId;

/// Identifies a collapsible row. Kept separate from [`TreeRow`] because the
/// expanded set outlives any particular build: rows are rebuilt on every change,
/// the set of what the user opened is not.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum RowKey {
    Repo(RepositoryId),
    /// The agents that have run in one worktree, keyed by its path.
    ///
    /// By path and not by branch: a worktree created here starts detached, and
    /// two repositories can both have a `main`. The path is what a checkout
    /// actually is.
    WorktreeAgents(RepositoryId, Arc<std::path::Path>),
    /// The agents that ran in this workspace but in no checkout.
    LooseAgents,
    /// A repository's list of local branches no checkout has out.
    Branches(RepositoryId),
    /// The agents that ran on one of those branches, by its name.
    BranchAgents(RepositoryId, SharedString),
}

impl RowKey {
    /// `None` for the one row that belongs to no repository.
    pub(crate) fn repository_id(&self) -> Option<RepositoryId> {
        match self {
            RowKey::Repo(id)
            | RowKey::WorktreeAgents(id, _)
            | RowKey::Branches(id)
            | RowKey::BranchAgents(id, _) => Some(*id),
            RowKey::LooseAgents => None,
        }
    }

    /// Whether the panel keeps this row's open state itself rather than in the
    /// shared record, and which way round it starts.
    ///
    /// The branch rows are kept here: a branch list is rebuilt from git on
    /// every change and its names come and go, so the record -- written to
    /// disk and shared between windows -- would only collect names of branches
    /// long deleted.
    pub(crate) fn kept_by_panel(&self) -> Option<bool> {
        match self {
            RowKey::Branches(_) => Some(true),
            RowKey::BranchAgents(..) | RowKey::LooseAgents => Some(false),
            RowKey::Repo(_) | RowKey::WorktreeAgents(..) => None,
        }
    }
}

/// One line in the panel. `depth` is indentation only -- the parent/child
/// relationship is already resolved by the time a row exists.
#[derive(Clone, Debug)]
pub(crate) enum TreeRow {
    Repo {
        id: RepositoryId,
        name: SharedString,
        current_branch: Option<SharedString>,
        expanded: bool,
    },
    /// One checkout of the repository: the main one, or a linked worktree.
    ///
    /// The panel's only row type below the repository. There are no sections
    /// any more -- branches, remotes, stashes and tags each have their own
    /// picker, and a tree of five collapsible groups was five things to read
    /// before finding the one that matters: which checkout am I in, and what is
    /// running there.
    Worktree {
        id: RepositoryId,
        worktree: GitWorktree,
        /// The agents that have run in this checkout. Carried by the row rather
        /// than emitted as rows of their own, so the card's border encloses
        /// them.
        agents: Arc<[AgentEntry]>,
        expanded: bool,
    },
    /// Shown when a repository has no checkout to list, which should not happen
    /// -- `git worktree list` always names the main one. Without this the panel
    /// would go blank instead of saying something is wrong.
    Empty { label: SharedString },
    /// The heading over a repository's local branches that no checkout has
    /// out: the ones a switch can move this window's checkout to.
    Branches {
        id: RepositoryId,
        count: usize,
        expanded: bool,
    },
    /// One of those branches, with the agents that ran on it.
    ///
    /// A finished session is drawn here rather than under the checkout it ran
    /// in when it recorded this branch: the checkout has since moved on, and
    /// the branch is where that work lives.
    Branch {
        id: RepositoryId,
        branch: Branch,
        agents: Arc<[AgentEntry]>,
        expanded: bool,
    },
    /// Agents of this workspace that ran in no checkout of any repository: a
    /// folder outside git, or one beside the repository rather than in it.
    /// Without this row they ran here and the panel never said so.
    LooseAgents {
        agents: Arc<[AgentEntry]>,
        expanded: bool,
    },
}

/// One agent of a checkout.
///
/// Two kinds and not one list: a CLI still running is what someone juggling
/// several worktrees is looking for, and burying it among finished transcripts
/// would be the same as not showing it.
///
/// Neither variant carries a `SessionSummary`. It holds four `String`s and two
/// `PathBuf`s, and the row needs a label -- the rest is fetched by id at click
/// time, which happens once, rather than copied on every rebuild.
#[derive(Clone, Debug)]
pub(crate) enum AgentEntry {
    /// A tab open in this window.
    ///
    /// Open, not running: `HideStrategy::Never` keeps a tab after its CLI
    /// exits, and a tab opened a moment ago has not started one yet. Whether
    /// it is working is [`AgentEntry::activity`]'s question, not this
    /// variant's -- which is what lets New Agent put a row here the instant it
    /// is pressed.
    Open {
        label: SharedString,
        /// The agent's builtin id, for its vendor mark and colour.
        agent: SharedString,
        view: gpui::WeakEntity<agent_ui::AgentView>,
        details: SessionDetails,
    },
    Past {
        label: SharedString,
        agent: SharedString,
        id: std::sync::Arc<str>,
        updated_at: std::time::SystemTime,
        details: SessionDetails,
    },
}

/// What an agent's mark reports.
///
/// Three states rather than two because "the tab is open" and "the agent is
/// working" are different facts, and a reader scanning the panel for something
/// to pick up needs them apart: an agent that has answered is the one waiting
/// for them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AgentActivity {
    /// No live session -- a past transcript, or a tab whose CLI has exited.
    Gone,
    /// The CLI is alive and quiet: it has answered, or has not been asked yet.
    Ready,
    /// Producing a response right now.
    Responding,
    /// A permission dialog is waiting on the user.
    AwaitingApproval,
    /// A turn finished while the tab was out of view, and nobody has looked.
    Unread,
}

/// What a session's row shows beside its name, taken from its summary when
/// the tree is built so that drawing never scans the index.
///
/// Every field is optional: a tab that has not written a transcript yet has
/// none of them, and the row leaves the slot empty rather than inventing text.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SessionDetails {
    pub preview: Option<SharedString>,
    pub model: Option<SharedString>,
    pub updated_at: Option<std::time::SystemTime>,
}

impl SessionDetails {
    pub(crate) fn from_summary(summary: &agent_sessions::SessionSummary) -> Self {
        let text = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| SharedString::from(value.to_string()))
        };
        Self {
            preview: text(&summary.preview),
            model: summary.model.as_deref().and_then(text),
            updated_at: Some(summary.updated_at),
        }
    }
}

/// What a live tab reports, read at render.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AgentSignals {
    pub working: bool,
    pub responding: bool,
    pub a_subagent_is_running: bool,
    pub awaiting_approval: bool,
    pub unread: bool,
}

/// The mark for a tab that still exists.
///
/// Split out because the case worth pinning is the quiet one: a tab whose CLI
/// has exited is still an open tab, and reporting it as ready would send
/// someone to a session that ended.
pub(crate) fn activity_for(signals: AgentSignals) -> AgentActivity {
    if !signals.working {
        return AgentActivity::Gone;
    }
    // A dialog stops the agent on the user whatever else is going on, so it
    // is the one fact the row must not hide.
    if signals.awaiting_approval {
        return AgentActivity::AwaitingApproval;
    }
    match (signals.responding, signals.a_subagent_is_running) {
        // The work belongs to the subagent, and the row beneath this one is
        // already saying so. Both spinning would claim two things are being
        // produced when there is one -- the pty carries a subagent's output as
        // the session's own, so the session's mark cannot tell them apart and
        // must give way to the row that can.
        (_, true) => AgentActivity::Ready,
        (true, false) => AgentActivity::Responding,
        (false, false) if signals.unread => AgentActivity::Unread,
        (false, false) => AgentActivity::Ready,
    }
}

/// What an open agent tab is doing now.
pub(crate) fn tab_activity(view: &agent_ui::AgentView, cx: &gpui::App) -> AgentActivity {
    // `is_answering` and not `is_responding`: the tab's mark is the settled
    // one, and a panel drawing the raw value beside it would disagree with
    // it several times inside every reply.
    activity_for(AgentSignals {
        working: view.is_working(cx),
        responding: view.is_answering(),
        a_subagent_is_running: view.any_subagent_running(),
        awaiting_approval: view.awaiting_approval(),
        unread: view.has_unread_turn(),
    })
}

impl AgentEntry {
    /// Asked at render for an open tab, for the reason [`Self::activity`] is:
    /// renaming a tab changes what it is called while nothing else about the
    /// row changes, so the copy taken when the tree was built is stale the
    /// moment the user commits the rename. A transcript's title cannot change
    /// under us, so a past row keeps the label it was built with.
    ///
    /// Falls back to the stored label when the view is gone: the row still has
    /// to say something, and what the tab was called last is the truest thing
    /// left to say.
    pub(crate) fn label(&self, cx: &gpui::App) -> SharedString {
        match self {
            AgentEntry::Open { view, .. } => view
                .upgrade()
                .map(|view| view.read(cx).tab_label())
                .unwrap_or_else(|| self.stored_label().clone()),
            AgentEntry::Past { .. } => self.stored_label().clone(),
        }
    }

    /// The label captured when the tree was built.
    ///
    /// What a row should *draw* is [`Self::label`] -- this one can be stale for
    /// an open tab. It is the fallback when the view is gone, and what the
    /// window-free tree tests assert on.
    pub(crate) fn stored_label(&self) -> &SharedString {
        match self {
            AgentEntry::Open { label, .. } | AgentEntry::Past { label, .. } => label,
        }
    }

    pub(crate) fn agent(&self) -> &SharedString {
        match self {
            AgentEntry::Open { agent, .. } | AgentEntry::Past { agent, .. } => agent,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        matches!(self, AgentEntry::Open { .. })
    }

    /// Asked at render, never cached: this changes while nothing else about
    /// the row does, so a copy taken when the tree was built would be stale
    /// before it was drawn.
    pub(crate) fn activity(&self, cx: &gpui::App) -> AgentActivity {
        let AgentEntry::Open { view, .. } = self else {
            return AgentActivity::Gone;
        };
        // A tab outlives its process by design, so an upgrade that succeeds
        // still proves nothing about the CLI.
        let Some(view) = view.upgrade() else {
            return AgentActivity::Gone;
        };
        tab_activity(view.read(cx), cx)
    }

    /// The subagents running under this row's session, newest first.
    ///
    /// Only an open tab has any: a session with no tab has no CLI alive to be
    /// running them.
    pub(crate) fn running_subagents(&self, cx: &App) -> Vec<SubagentSummary> {
        match self {
            AgentEntry::Open { view, .. } => view
                .upgrade()
                .map(|view| view.read(cx).running_subagents(cx).cloned().collect())
                .unwrap_or_default(),
            AgentEntry::Past { .. } => Vec::new(),
        }
    }

    pub(crate) fn updated_at(&self) -> Option<std::time::SystemTime> {
        match self {
            AgentEntry::Open { details, .. } => details.updated_at,
            AgentEntry::Past { updated_at, .. } => Some(*updated_at),
        }
    }

    pub(crate) fn details(&self) -> &SessionDetails {
        match self {
            AgentEntry::Open { details, .. } | AgentEntry::Past { details, .. } => details,
        }
    }
}

impl TreeRow {
    /// The key to toggle when this row is clicked, or `None` when there is
    /// nothing to open.
    pub(crate) fn toggle_key(&self) -> Option<RowKey> {
        match self {
            TreeRow::Repo { id, .. } => Some(RowKey::Repo(*id)),
            // Only when there is something to show. A disclosure that opens on
            // nothing reads as a broken control.
            TreeRow::Worktree {
                id,
                worktree,
                agents,
                ..
            } if !agents.is_empty() => Some(RowKey::WorktreeAgents(
                *id,
                Arc::from(worktree.path.as_path()),
            )),
            TreeRow::LooseAgents { agents, .. } if !agents.is_empty() => Some(RowKey::LooseAgents),
            TreeRow::Branches { id, .. } => Some(RowKey::Branches(*id)),
            TreeRow::Branch {
                id, branch, agents, ..
            } if !agents.is_empty() => {
                Some(RowKey::BranchAgents(*id, branch.name().to_string().into()))
            }
            _ => None,
        }
    }
}

/// Everything the panel knows about one repository, read straight off
/// `RepositorySnapshot`. No git command is run to fill this in -- the git store
/// already maintains every field and tells us when one changes.
#[derive(Clone, Debug)]
pub(crate) struct RepoData {
    pub(crate) id: RepositoryId,
    /// Where *this workspace* has the repository open -- the checkout the
    /// reader is standing in, which is what `work_directory_abs_path` means
    /// (`git_store.rs`, where `linked_worktrees` is built by filtering this
    /// path back out of `git worktree list`).
    pub(crate) path: Arc<std::path::Path>,
    /// The repository itself, the same seen from every one of its checkouts
    /// (`RepositorySnapshot::original_repo_abs_path`). What the persisted
    /// record is keyed by.
    ///
    /// Not `path`, though `path` survives a restart just as well. A checkout
    /// switch opens a *second* workspace at a *second* directory, so a key
    /// built from `path` names the checkout the reader happened to be standing
    /// in rather than the repository the row belongs to -- and every row
    /// silently re-keys itself the moment they switch. `order_checkouts` had
    /// already been bitten by the same asymmetry (see `all_checkouts` below,
    /// "a path is the same seen from anywhere"); this is that lesson applied to
    /// what goes on disk.
    pub(crate) anchor: Arc<std::path::Path>,
    pub(crate) name: SharedString,
    pub(crate) current_branch: Option<SharedString>,
    /// Already run through `branch_service::process_branches`, so a remote ref
    /// that a local branch tracks has been folded away.
    pub(crate) branches: Vec<Branch>,
    /// The local branches no checkout has out, most recent first: the ones the
    /// panel offers to switch to.
    pub(crate) local_branches: Vec<Branch>,
    /// Finished agents per entry of `local_branches`, by branch name.
    pub(crate) branch_agents: collections::HashMap<SharedString, Arc<[AgentEntry]>>,
    /// Agents per checkout, keyed by the worktree's own path and gathered once
    /// per rebuild so `build_rows` stays a pure function of its input.
    pub(crate) agents: collections::HashMap<Arc<std::path::Path>, std::sync::Arc<[AgentEntry]>>,
    /// Every checkout of this repository. `git worktree list` names the main
    /// one too, so this is the whole list rather than only the linked ones --
    /// `GitWorktree::is_main` tells them apart.
    pub(crate) worktrees: Arc<[GitWorktree]>,
}

/// Every checkout of a repository, the one this window is in first.
///
/// `RepositorySnapshot::linked_worktrees` deliberately leaves out the checkout
/// the repository is open at (`git_store.rs`, where it filters on
/// `wt.path != work_directory_abs_path`) -- "linked" means "other than this
/// one" in git's own vocabulary. A panel that listed only that would show every
/// checkout except the one you are looking at, and clicking the only card would
/// bounce you between two one-item lists.
///
/// So the current one is rebuilt here from what the snapshot does carry.
///
/// **`is_main` is inferred, not read.** The flag rides on each entry, but the
/// current entry never reaches us to carry it. Exactly one checkout of a
/// repository is the main one, so if none of the others claims it, this is it.
pub(crate) fn all_checkouts(
    work_directory: &std::path::Path,
    current_branch: Option<&Branch>,
    head_sha: Option<SharedString>,
    linked: &[GitWorktree],
) -> Vec<GitWorktree> {
    let here = GitWorktree {
        path: work_directory.to_path_buf(),
        ref_name: current_branch.map(|branch| branch.ref_name.clone()),
        sha: head_sha.unwrap_or_default(),
        is_main: !linked.iter().any(|worktree| worktree.is_main),
        is_bare: false,
        is_prunable: false,
    };

    let mut checkouts = Vec::with_capacity(linked.len() + 1);
    checkouts.push(here);
    checkouts.extend(linked.iter().cloned());
    // The main checkout first, then the rest by path.
    //
    // By path and not by the order git listed them, because that order is not
    // the same from every checkout: `linked_worktrees` omits the one you are
    // standing in, and this function puts it back at the front. Standing in the
    // last of three therefore produced a different middle order than standing
    // in the first -- so every card moved when you switched, which is exactly
    // what the ordering was supposed to stop. A path is the same seen from
    // anywhere.
    checkouts
        .sort_by(|left, right| (!left.is_main, &left.path).cmp(&(!right.is_main, &right.path)));
    checkouts
}

/// Applies the reader's own ordering: pinned checkouts first, then whatever
/// order they dragged things into, then the natural order for anything they
/// have never touched.
///
/// Stable throughout, so a checkout nobody has an opinion about keeps the place
/// `all_checkouts` gave it.
pub(crate) fn order_checkouts(
    mut checkouts: Vec<GitWorktree>,
    pinned: &collections::HashSet<std::path::PathBuf>,
    manual: &[std::path::PathBuf],
) -> Vec<GitWorktree> {
    checkouts.sort_by_key(|checkout| {
        let position = manual
            .iter()
            .position(|path| path == &checkout.path)
            .unwrap_or(usize::MAX);
        (!pinned.contains(&checkout.path), position)
    });
    checkouts
}

/// A worktree reads best by its branch; the directory name is the fallback for a
/// detached one.
pub(crate) fn worktree_label(worktree: &GitWorktree) -> String {
    worktree
        .ref_name
        .as_ref()
        .map(|ref_name| {
            ref_name
                .strip_prefix("refs/heads/")
                .unwrap_or(ref_name.as_ref())
                .to_string()
        })
        .unwrap_or_else(|| {
            worktree
                .path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| worktree.path.display().to_string())
        })
}

mod build;
#[cfg(test)]
mod tests;

pub(crate) use build::build_rows;
