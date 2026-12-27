//! The actions of the agent tab itself.
//!
//! The agent runs in a terminal and is configured by its own CLI, so these
//! act only on the tab: two terminal sessions of one agent still need telling
//! apart, and a running session can be restarted without prompts.

use gpui::actions;

actions!(
    agent,
    [
        /// Renames the agent tab, so two sessions of one agent can be told apart.
        RenameAgent,
        /// Restarts the agent tab's session without permission prompts, resuming
        /// the same conversation. For this tab only; nothing is written down.
        RestartAgentWithoutPrompts,
        /// Shows what the subagents of this tab's session said and did.
        ShowSubagentTranscripts,
    ]
);
