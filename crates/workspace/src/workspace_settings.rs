use std::{num::NonZeroUsize, time::Duration};

use crate::DockPosition;
use collections::HashMap;
use serde::Deserialize;
pub use settings::{
    ActionName, AgentUsageDisplay, AgentUsagePercent, AutosaveSetting, BottomDockLayout,
    EncodingDisplayOptions, InactiveOpacity, PaneSplitDirectionHorizontal,
    PaneSplitDirectionVertical, RegisterSetting, RestoreOnStartupBehavior, Settings,
};

#[derive(RegisterSetting)]
pub struct WorkspaceSettings {
    pub active_pane_modifiers: ActivePanelModifiers,
    pub bottom_dock_layout: settings::BottomDockLayout,
    pub pane_split_direction_horizontal: settings::PaneSplitDirectionHorizontal,
    pub pane_split_direction_vertical: settings::PaneSplitDirectionVertical,
    pub centered_layout: settings::CenteredLayoutSettings,
    pub hidden_rail_buttons: Vec<String>,
    pub confirm_quit: bool,
    pub autosave: AutosaveSetting,
    pub restore_on_startup: settings::RestoreOnStartupBehavior,
    pub cli_default_open_behavior: settings::CliDefaultOpenBehavior,
    pub restore_on_file_reopen: bool,
    pub drop_target_size: f32,
    pub use_system_path_prompts: bool,
    pub use_system_prompts: bool,
    pub command_aliases: HashMap<String, ActionName>,
    pub max_tabs: Option<NonZeroUsize>,
    pub when_closing_with_no_tabs: settings::CloseWindowWhenNoItems,
    pub on_last_window_closed: settings::OnLastWindowClosed,
    pub text_rendering_mode: settings::TextRenderingMode,
    pub resize_all_panels_in_dock: Vec<DockPosition>,
    pub close_on_file_delete: bool,
    pub close_panel_on_toggle: bool,
    pub use_system_window_tabs: bool,
    pub zoomed_padding: bool,
    pub window_decorations: settings::WindowDecorations,
    pub focus_follows_mouse: FocusFollowsMouse,
    pub multi_project: MultiProjectSettings,
}

/// Resolved settings governing multiple projects retained in a single window.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct MultiProjectSettings {
    /// Whether a project that loses focus stays retained in the background
    /// instead of being detached. See
    /// `settings::MultiProjectContent::retain_background_projects` for the
    /// full rationale and default.
    pub retain_background_projects: bool,
    /// How long an unfocused project may sit idle before the
    /// resource-hibernation governor may hibernate it. `None` means
    /// hibernation is disabled (the setting was `0`) — a project then stays
    /// live for as long as it is retained. See
    /// `settings::MultiProjectContent::hibernate_after_ms` for the full
    /// rationale and default.
    pub hibernate_after: Option<Duration>,
    /// Minimum percentage of total system memory that must stay
    /// available before the memory-pressure fuse hibernates `Warm`
    /// projects outright. `None` means the fuse is disabled (the setting
    /// was `0`). See
    /// `settings::MultiProjectContent::memory_pressure_threshold_percent`
    /// for the full rationale and default.
    pub memory_pressure_threshold_percent: Option<f32>,
    /// How many lines to shrink every terminal's scrollback to when its
    /// project hibernates. `None` (the default) means hibernated
    /// terminals keep their full scrollback, unshrunk. See
    /// `settings::MultiProjectContent::background_scroll_history_lines`
    /// for why this is real, irrecoverable data loss when enabled.
    pub background_scroll_history_lines: Option<usize>,
}

#[derive(Copy, Clone, Deserialize)]
pub struct FocusFollowsMouse {
    pub enabled: bool,
    pub debounce: Duration,
}

#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct ActivePanelModifiers {
    /// Size of the border surrounding the active pane.
    /// When set to 0, the active pane doesn't have any border.
    /// The border is drawn inset.
    ///
    /// Default: `0.0`
    // TODO: make this not an option, it is never None
    pub border_size: Option<f32>,
    /// Opacity of inactive panels.
    /// When set to 1.0, the inactive panes have the same opacity as the active one.
    /// If set to 0, the inactive panes content will not be visible at all.
    /// Values are clamped to the [0.0, 1.0] range.
    ///
    /// Default: `1.0`
    // TODO: make this not an option, it is never None
    pub inactive_opacity: Option<InactiveOpacity>,
}

#[derive(Deserialize, RegisterSetting)]
pub struct TabBarSettings {
    pub show: bool,
    pub show_nav_history_buttons: bool,
    pub show_tab_bar_buttons: bool,
    pub show_pinned_tabs_in_separate_row: bool,
}

impl Settings for WorkspaceSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let workspace = &content.workspace;
        Self {
            active_pane_modifiers: ActivePanelModifiers {
                border_size: Some(
                    workspace
                        .active_pane_modifiers
                        .unwrap()
                        .border_size
                        .unwrap(),
                ),
                inactive_opacity: Some(
                    workspace
                        .active_pane_modifiers
                        .unwrap()
                        .inactive_opacity
                        .unwrap(),
                ),
            },
            bottom_dock_layout: workspace.bottom_dock_layout.unwrap(),
            pane_split_direction_horizontal: workspace.pane_split_direction_horizontal.unwrap(),
            pane_split_direction_vertical: workspace.pane_split_direction_vertical.unwrap(),
            centered_layout: workspace.centered_layout.unwrap(),
            hidden_rail_buttons: workspace.hidden_rail_buttons.clone().unwrap_or_default(),
            confirm_quit: workspace.confirm_quit.unwrap(),
            autosave: workspace.autosave.unwrap(),
            restore_on_startup: workspace.restore_on_startup.unwrap(),
            cli_default_open_behavior: workspace.cli_default_open_behavior.unwrap(),
            restore_on_file_reopen: workspace.restore_on_file_reopen.unwrap(),
            drop_target_size: workspace.drop_target_size.unwrap(),
            use_system_path_prompts: workspace.use_system_path_prompts.unwrap(),
            use_system_prompts: workspace.use_system_prompts.unwrap(),
            command_aliases: workspace.command_aliases.clone(),
            max_tabs: workspace.max_tabs,
            when_closing_with_no_tabs: workspace.when_closing_with_no_tabs.unwrap(),
            on_last_window_closed: workspace.on_last_window_closed.unwrap(),
            text_rendering_mode: workspace.text_rendering_mode.unwrap(),
            resize_all_panels_in_dock: workspace
                .resize_all_panels_in_dock
                .clone()
                .unwrap()
                .into_iter()
                .map(Into::into)
                .collect(),
            close_on_file_delete: workspace.close_on_file_delete.unwrap(),
            close_panel_on_toggle: workspace.close_panel_on_toggle.unwrap(),
            use_system_window_tabs: workspace.use_system_window_tabs.unwrap(),
            zoomed_padding: workspace.zoomed_padding.unwrap(),
            window_decorations: workspace.window_decorations.unwrap(),
            multi_project: MultiProjectSettings {
                retain_background_projects: workspace
                    .multi_project
                    .unwrap()
                    .retain_background_projects
                    .unwrap(),
                // `0` disables hibernation (see `MultiProjectContent::hibernate_after_ms`
                // for why the sentinel is `0` and not `null`).
                hibernate_after: {
                    let hibernate_after_ms =
                        workspace.multi_project.unwrap().hibernate_after_ms.unwrap();
                    (hibernate_after_ms > 0).then(|| Duration::from_millis(hibernate_after_ms))
                },
                // `0` disables the fuse (see
                // `MultiProjectContent::memory_pressure_threshold_percent`
                // for why the sentinel is `0` and not `null`). Clamped to
                // the documented 0-100 range: nothing else validates a
                // user-typo'd value, and an out-of-range one would either
                // permanently disable the fuse (misread as `<= 0`) or make
                // it permanently maximally aggressive (misread as `>
                // 100`) with no warning either way.
                memory_pressure_threshold_percent: {
                    let threshold = workspace
                        .multi_project
                        .unwrap()
                        .memory_pressure_threshold_percent
                        .unwrap()
                        .clamp(0.0, 100.0);
                    (threshold > 0.0).then_some(threshold)
                },
                // Real `None`/`null` semantics here, unlike the two
                // fields above — see `MultiProjectContent::background_scroll_history_lines`'s
                // own doc comment for why this field doesn't have their
                // override-ambiguity problem. Not `.unwrap()`'d: `None`
                // is a legitimate, permanent "disabled" resolution, not
                // an unresolved-merge bug.
                background_scroll_history_lines: workspace
                    .multi_project
                    .unwrap()
                    .background_scroll_history_lines,
            },
            focus_follows_mouse: FocusFollowsMouse {
                enabled: workspace
                    .focus_follows_mouse
                    .unwrap()
                    .enabled
                    .unwrap_or(false),
                debounce: Duration::from_millis(
                    workspace
                        .focus_follows_mouse
                        .unwrap()
                        .debounce_ms
                        .unwrap_or(250),
                ),
            },
        }
    }
}

impl Settings for TabBarSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let tab_bar = content.tab_bar.clone().unwrap();
        TabBarSettings {
            show: tab_bar.show.unwrap(),
            show_nav_history_buttons: tab_bar.show_nav_history_buttons.unwrap(),
            show_tab_bar_buttons: tab_bar.show_tab_bar_buttons.unwrap(),
            show_pinned_tabs_in_separate_row: tab_bar.show_pinned_tabs_in_separate_row.unwrap(),
        }
    }
}

#[derive(Deserialize, RegisterSetting)]
pub struct StatusBarSettings {
    pub show: bool,
    pub show_active_file: bool,
    pub active_language_button: bool,
    pub cursor_position_button: bool,
    pub line_endings_button: bool,
    pub active_encoding_button: EncodingDisplayOptions,
    pub claude_usage_button: bool,
    pub claude_usage_polling: bool,
    pub codex_usage_button: bool,
    pub copilot_usage_button: bool,
    pub antigravity_usage_button: bool,
    pub opencode_go_usage_button: bool,
    pub gemini_usage_button: bool,
    pub cursor_usage_button: bool,
    pub minimax_usage_button: bool,
    pub zcode_usage_button: bool,
    pub deepseek_usage_button: bool,
    pub grok_usage_button: bool,
    pub kimi_usage_button: bool,
    pub mistral_vibe_usage_button: bool,
    pub muse_usage_button: bool,
    pub cursor_usage_from_keychain: bool,
    pub agent_usage_display: AgentUsageDisplay,
    pub agent_usage_percent: AgentUsagePercent,
    pub agent_usage_format: String,
    pub activity_indicator: bool,
    pub active_toolchain_button: bool,
    pub vim_mode_button: bool,
    pub image_info_button: bool,
    pub app_version_button: bool,
}

impl Settings for StatusBarSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let status_bar = content.status_bar.clone().unwrap();
        StatusBarSettings {
            show: status_bar.show.unwrap(),
            show_active_file: status_bar.show_active_file.unwrap(),
            active_language_button: status_bar.active_language_button.unwrap(),
            cursor_position_button: status_bar.cursor_position_button.unwrap(),
            line_endings_button: status_bar.line_endings_button.unwrap(),
            active_encoding_button: status_bar.active_encoding_button.unwrap(),
            claude_usage_button: status_bar.claude_usage_button.unwrap(),
            claude_usage_polling: status_bar.claude_usage_polling.unwrap(),
            codex_usage_button: status_bar.codex_usage_button.unwrap(),
            copilot_usage_button: status_bar.copilot_usage_button.unwrap(),
            antigravity_usage_button: status_bar.antigravity_usage_button.unwrap(),
            opencode_go_usage_button: status_bar.opencode_go_usage_button.unwrap(),
            gemini_usage_button: status_bar.gemini_usage_button.unwrap(),
            cursor_usage_button: status_bar.cursor_usage_button.unwrap(),
            minimax_usage_button: status_bar.minimax_usage_button.unwrap(),
            zcode_usage_button: status_bar.zcode_usage_button.unwrap(),
            deepseek_usage_button: status_bar.deepseek_usage_button.unwrap(),
            grok_usage_button: status_bar.grok_usage_button.unwrap(),
            kimi_usage_button: status_bar.kimi_usage_button.unwrap(),
            mistral_vibe_usage_button: status_bar.mistral_vibe_usage_button.unwrap(),
            muse_usage_button: status_bar.muse_usage_button.unwrap(),
            cursor_usage_from_keychain: status_bar.cursor_usage_from_keychain.unwrap(),
            agent_usage_display: status_bar.agent_usage_display.unwrap(),
            agent_usage_percent: status_bar.agent_usage_percent.unwrap(),
            agent_usage_format: status_bar.agent_usage_format.unwrap(),
            activity_indicator: status_bar.activity_indicator.unwrap(),
            active_toolchain_button: status_bar.active_toolchain_button.unwrap(),
            vim_mode_button: status_bar.vim_mode_button.unwrap(),
            image_info_button: status_bar.image_info_button.unwrap(),
            app_version_button: status_bar.app_version_button.unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use settings::SettingsStore;

    /// The four items that previously had no visibility switch
    /// (`activity_indicator`, `active_toolchain_button`, `vim_mode_button`,
    /// `image_info_button`) must default to shown, matching the unconditional
    /// way the status bar renders them today -- and so must the version item,
    /// which is new and shown unless hidden. Resolved through a real
    /// `SettingsStore` built from `default.json` rather than asserted on the
    /// struct literal, so a missing or wrong `default.json` entry fails this
    /// test instead of panicking `SettingsStore` construction for every other
    /// test in the binary.
    #[gpui::test]
    fn newly_switched_items_default_to_shown(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            StatusBarSettings::register(cx);

            let settings = StatusBarSettings::get_global(cx);
            assert!(settings.activity_indicator);
            assert!(settings.active_toolchain_button);
            assert!(settings.vim_mode_button);
            assert!(settings.image_info_button);
            assert!(settings.app_version_button);
        });
    }
}
