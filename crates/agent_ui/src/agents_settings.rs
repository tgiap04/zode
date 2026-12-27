//! The `agents` setting: what agents may do beyond answering in their tab.
//! What costs tokens of its own, stops a process or outlives the app is off
//! until the user turns it on.

use gpui::App;
use settings::{RegisterSetting, Settings, SettingsContent};
use std::time::Duration;

const MIN_HIBERNATE_AFTER: u64 = 1;
const MAX_HIBERNATE_AFTER: u64 = 24 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, RegisterSetting)]
pub(crate) struct AgentsSettings {
    pub(crate) orchestration: bool,
    /// Whether an agent another one starts gets a worktree when the one
    /// starting it does not say.
    pub(crate) own_worktree: bool,
    pub(crate) continue_after_limit: bool,
    /// How long an idle Claude Code agent runs on; `None` when it is never
    /// put to sleep.
    pub(crate) hibernate_after: Option<Duration>,
    pub(crate) hibernate_codex_after: Option<Duration>,
    pub(crate) hibernate_opencode_after: Option<Duration>,
    pub(crate) keep_running: bool,
}

impl Settings for AgentsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        // As `AgentFinishedNotificationSetting`: `default.json` has every key.
        let content = content.agents.as_ref().unwrap();
        let minutes = content
            .hibernate_after_minutes
            .unwrap()
            .clamp(MIN_HIBERNATE_AFTER, MAX_HIBERNATE_AFTER);
        let after = Duration::from_secs(minutes * 60);
        Self {
            orchestration: content.orchestration.unwrap(),
            own_worktree: content.own_worktree.unwrap(),
            continue_after_limit: content.continue_after_limit.unwrap(),
            hibernate_after: content.hibernate_idle.unwrap().then_some(after),
            hibernate_codex_after: content.hibernate_idle_codex.unwrap().then_some(after),
            hibernate_opencode_after: content.hibernate_idle_opencode.unwrap().then_some(after),
            keep_running: content.keep_running.unwrap(),
        }
    }
}

impl AgentsSettings {
    /// The setting, or everything off where there is no settings store.
    pub(crate) fn current(cx: &App) -> Self {
        Self::try_get(cx).copied().unwrap_or(Self {
            orchestration: false,
            own_worktree: false,
            continue_after_limit: false,
            hibernate_after: None,
            hibernate_codex_after: None,
            hibernate_opencode_after: None,
            keep_running: false,
        })
    }
}
