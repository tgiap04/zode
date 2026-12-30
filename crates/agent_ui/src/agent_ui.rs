//! The agent, as a tab in the editor's panes.
//!
//! An agent here is a **terminal session and nothing else**: the agent's own
//! CLI already has an interface, so this crate's job is to give it a tab, a
//! name, and a way back to it.

mod account_launch;
mod actions;
mod activity_feed;
mod agent_attention;
mod agent_browser_env;
mod agent_browser_launch;
mod agent_browser_mcp;
mod agent_hooks;
mod agent_hooks_launch;
mod agent_roster;
mod agent_tabs;
mod agent_view;
mod agents_settings;
mod automations;
mod checkout_notes;
pub mod cli_control;
mod cli_versions;
mod first_prompt;
mod hibernation;
mod hosted;
mod manager;
mod missing_binary;
mod orchestration;
mod permission_bypass;
pub mod prompt_to_agent;
mod selection_to_agent;
mod session_handoff;
mod session_history;
mod session_names;
mod session_store;
mod skill_sources;
mod sleep_check;
mod subagent_transcript;
pub mod subagents;
mod turn_tracker;

pub use actions::*;
pub use agent_roster::{
    AgentMark, agent_color, agent_icon, agent_marks, agent_to_start, agent_working_color,
    configured_agent_id,
};
pub use agent_tabs::{agent_process_ids, all_agent_tabs, go_to_tab, observe_tabs};
pub use agent_view::{
    AgentView, AgentViewEvent, RESPONDING_WINDOW, RESPONDING_WRITES, SessionIntent, SessionOrigin,
    agent_can_skip_prompts, responding_at,
};
pub use checkout_notes::{
    CheckoutNotes, CheckoutNotesStore, LinkedIssue, MAX_NOTE_CHARACTERS, WorkStatus,
};
pub use hosted::{BackgroundAgents, is_inside};
pub use permission_bypass::{BypassHost, PermissionBypassStore};
pub use session_handoff::{continue_in_agent, open_with_draft};
pub use session_history::{
    AgentHistoryPanel, DeleteAll, DeleteTarget, PROJECT_SCOPE, ResumeRefusal,
    close_session_tabs_and_wait, delete_all_detail, delete_session, execute_session_deletion,
    notify_checkout_sessions_kept, plan_delete_all, resume_refusal, resume_refusal_on,
    resume_session, resume_session_with_prompts, sessions_in_project, stop_agent_tabs_and_wait,
};
pub use session_names::SessionNames;
#[cfg(any(test, feature = "test-support"))]
pub use session_store::assign_remote_host_for_test;
pub use session_store::{ProjectSessionSource, SessionStore, project_session_source};
pub use turn_tracker::TurnEvent;

use gpui::{App, AppContext as _, Context, Window};
use i18n::t;
use project::AgentId;
use workspace::Workspace;
use zode_actions::agent::{NewAgent, OpenAgent, ToggleAgent};

/// Starts the timer that runs the user's automations. Apart from [`init`],
/// which tests call: this one reads the user's own list and acts on it.
pub fn start_automations(cx: &mut App) {
    automations::init(cx);
}

pub fn init(cx: &mut App) {
    account_launch::separate::list_their_sessions();
    // What a Zode that was killed left of its agents' MCP config, keys and all.
    cx.background_spawn(async {
        agent_browser_launch::delete_abandoned_config_directories(&std::env::temp_dir())
    })
    .detach();

    // The agent is an item of the editor's panes, so the workspace's own
    // item-restore machinery is what brings a tab back — the same path an editor,
    // a terminal or an image view comes home by.
    workspace::register_serializable_item::<AgentView>(cx);

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        // Shows or hides the history, the same way every other panel's toggle
        // does. Taking the column turn by turn is `Dock::show_panel`'s job now
        // (see `Dock::takes_turns`), not something this action arranges for
        // itself — a hand-rolled toggle here is how the header ended up with two
        // buttons that behaved differently.
        //
        // Hiding leaves the panel in the dock, so its search text and expanded
        // rows survive the round trip.
        workspace.register_action(
            |workspace, _: &zode_actions::agent::ToggleHistory, window, cx| {
                workspace.toggle_panel_focus::<AgentHistoryPanel>(window, cx);
            },
        );
        workspace.register_action(
            |_workspace, _: &zode_actions::agent::UpdateAgentClis, window, cx| {
                update_agent_clis(window, cx);
            },
        );
        manager::register(workspace);
        selection_to_agent::register(workspace);
        workspace.register_action(|workspace, action: &OpenAgent, window, cx| {
            AgentView::open(workspace, action.agent.as_str(), action.mode, window, cx);
        });
        workspace.register_action(|workspace, action: &NewAgent, window, cx| {
            AgentView::open_new(
                workspace,
                action.agent.as_str(),
                action.mode,
                action.permission_prompts,
                window,
                cx,
            );
        });
        // What the rail button does, and the reason it is not `OpenAgent`: the
        // button is a toggle, and a lit toggle that does nothing when pressed
        // is the whole complaint.
        //
        // Put away rather than closed -- stepping back to the tab that was being
        // read leaves the agent where it stands, so this loses no thread and no
        // scroll position.
        workspace.register_action(|workspace, action: &ToggleAgent, window, cx| {
            if AgentView::put_away(workspace, &AgentId::new(action.agent.clone()), window, cx) {
                return;
            }
            AgentView::open(workspace, action.agent.as_str(), None, window, cx);
        });
    })
    .detach();
}

/// Types the update command of every agent CLI on this machine into a new
/// terminal, joined so one failure does not stop the rest, and leaves running
/// it to the user, as installing is.
fn update_agent_clis(window: &mut Window, cx: &mut Context<Workspace>) {
    let commands = cx.background_spawn(async { project::installed_agent_update_commands() });
    cx.spawn_in(window, async move |workspace, cx| {
        let commands = commands.await;
        workspace.update_in(cx, |workspace, window, cx| {
            let Some(line) = update_line(&commands) else {
                struct NoAgentClis;
                workspace.show_toast(
                    workspace::Toast::new(
                        workspace::notifications::NotificationId::unique::<NoAgentClis>(),
                        t("No agent CLI is installed on this machine"),
                    )
                    .autohide(),
                    cx,
                );
                return;
            };
            crate::missing_binary::open_install_terminal(workspace, line, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn update_line(commands: &[&str]) -> Option<String> {
    if commands.is_empty() {
        return None;
    }
    Some(commands.join("; "))
}

#[cfg(test)]
mod update_agent_clis_tests {
    use super::update_line;

    #[test]
    fn every_installed_cli_is_updated_in_one_line() {
        assert_eq!(update_line(&[]), None);
        assert_eq!(
            update_line(&["claude update", "codex update"]).as_deref(),
            Some("claude update; codex update")
        );
    }

    #[test]
    fn every_built_in_agent_says_how_it_updates() {
        for agent in project::BUILTIN_AGENTS {
            // Gemini CLI 0.74 has no update command: it updates itself, or
            // through whichever package manager installed it.
            if agent.id == project::GEMINI_AGENT_ID {
                assert_eq!(agent.update_command, None);
                continue;
            }
            let command = agent.update_command.unwrap_or_default();
            assert!(
                command.starts_with(agent.binary),
                "{} must update through its own CLI, got {command:?}",
                agent.id
            );
        }
    }
}
