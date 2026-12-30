//! The worktree panel: every checkout of the current project's repositories,
//! and the agents that have run in each of them.
//!
//! It began as a tree of branches, remotes, stashes and tags. Those each have
//! their own picker, and five collapsible groups turned out to be five things
//! to read before finding the one that matters: which checkout am I in, and
//! what is running there. So the tree is gone and the list is checkouts.
//!
//! The rail draws this panel's button on its own, straight off `Panel::icon` --
//! see `sidebar::Sidebar::render_rail_panels`. Nothing in the `sidebar` crate
//! knows this panel exists, and nothing there needs to.
//!
//! The panel never runs a git command. `RepositorySnapshot` already carries the
//! branch list, worktrees and stashes, and the git store announces every change
//! to them -- so this is a pure reader, and a closed panel costs nothing.

mod base_field;
mod branch_menu;
mod branch_remote;
mod branch_switch;
pub(crate) mod checkout_deletion;
mod checkout_menu;
mod checkout_notes;
pub(crate) mod checkout_state;
mod context_menu;
mod create_remote_repo;
mod create_repo_modal;
mod create_worktree_modal;
mod data;
mod folder_choice;
mod lifecycle;
mod listening_ports;
mod panel;
pub(crate) mod pull_requests;
mod remote;
mod render;
mod render_tree;
mod settings;
mod stale_worktrees;
mod state;
mod tree;

pub use branch_switch::live_agents_in_repository;
pub use checkout_notes::linked_issue;
pub use create_worktree_modal::create_worktree_for_issue;
pub use panel::{BranchPanel, Toggle, ToggleFocus, register};
pub use settings::BranchPanelSettings;
pub(crate) use tree::{AgentActivity, tab_activity};
