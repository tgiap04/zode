//! The agent session history: past conversations with Claude and Codex, for the
//! project this workspace has open.
//!
//! Split several ways for the usual reason — the rules, the layout, and the things
//! the rows do are separately readable and separately testable:
//!
//! - [`panel`] holds the state and the `Panel` impl.
//! - [`list`] turns sessions into rows: which project's, which order, which group.
//!   Its rules are pure functions with tests that need no window.
//! - [`view`] is what is listed: this project or every one, the filters and the
//!   headings; [`view_bar`] draws their controls.
//! - [`row`] draws one row (with [`panel_style`] for the pieces it shares), and [`actions`] is what its controls do.

mod actions;
mod list;
mod panel;
mod panel_style;
#[cfg(test)]
mod panel_tests;
mod row;
mod session_folder;
mod view;
mod view_bar;

pub use actions::{
    DeleteAll, DeleteTarget, PROJECT_SCOPE, ResumeRefusal, close_session_tabs_and_wait,
    delete_all_detail, delete_session, execute_session_deletion, notify_checkout_sessions_kept,
    plan_delete_all, resume_refusal, resume_refusal_on, resume_session,
    resume_session_with_prompts, sessions_in_project, stop_agent_tabs_and_wait,
};
pub use panel::AgentHistoryPanel;
pub(crate) use row::speaker;
