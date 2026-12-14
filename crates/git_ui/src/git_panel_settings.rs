use editor::{EditorSettings, ui_scrollbar_settings_from_raw};
use gpui::Pixels;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{CommitMessageAgent, RegisterSetting, Settings, StatusStyle};
use ui::{
    px,
    scrollbars::{ScrollbarVisibility, ShowScrollbar},
};
use workspace::dock::DockPosition;

#[derive(Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ScrollbarSettings {
    pub show: Option<ShowScrollbar>,
}

#[derive(Debug, Clone, PartialEq, RegisterSetting)]
pub struct GitPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub status_style: StatusStyle,
    pub file_icons: bool,
    pub folder_icons: bool,
    pub scrollbar: ScrollbarSettings,
    pub fallback_branch_name: String,
    pub sort_by_path: bool,
    pub collapse_untracked_diff: bool,
    pub tree_view: bool,
    pub diff_stats: bool,
    pub show_count_badge: bool,
    pub starts_open: bool,
    pub commit_message: CommitMessageSettings,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommitMessageSettings {
    pub agent: CommitMessageAgent,
    /// `None` when blank: the agent's own default.
    pub model: Option<String>,
    /// `None` when blank: the built-in instructions.
    pub prompt: Option<String>,
    pub include_recent_commits: bool,
}

#[derive(Default)]
pub(crate) struct GitPanelScrollbarAccessor;

impl ScrollbarVisibility for GitPanelScrollbarAccessor {
    fn visibility(&self, cx: &ui::App) -> ShowScrollbar {
        // TODO: This PR should have defined Editor's `scrollbar.axis`
        // as an Option<ScrollbarAxis>, not a ScrollbarAxes as it would allow you to
        // `.unwrap_or(EditorSettings::get_global(cx).scrollbar.show)`.
        //
        // Once this is fixed we can extend the GitPanelSettings with a `scrollbar.axis`
        // so we can show each axis based on the settings.
        //
        // We should fix this. PR: https://github.com/zed-industries/zed/pull/19495
        GitPanelSettings::get_global(cx)
            .scrollbar
            .show
            .unwrap_or_else(|| EditorSettings::get_global(cx).scrollbar.show)
    }
}

impl Settings for GitPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let git_panel = content.git_panel.clone().unwrap();
        Self {
            button: git_panel.button.unwrap(),
            dock: git_panel.dock.unwrap().into(),
            default_width: px(git_panel.default_width.unwrap()),
            status_style: git_panel.status_style.unwrap(),
            file_icons: git_panel.file_icons.unwrap(),
            folder_icons: git_panel.folder_icons.unwrap(),
            scrollbar: ScrollbarSettings {
                show: git_panel
                    .scrollbar
                    .unwrap()
                    .show
                    .map(ui_scrollbar_settings_from_raw),
            },
            fallback_branch_name: git_panel.fallback_branch_name.unwrap(),
            sort_by_path: git_panel.sort_by_path.unwrap(),
            collapse_untracked_diff: git_panel.collapse_untracked_diff.unwrap(),
            tree_view: git_panel.tree_view.unwrap(),
            diff_stats: git_panel.diff_stats.unwrap(),
            show_count_badge: git_panel.show_count_badge.unwrap(),
            starts_open: git_panel.starts_open.unwrap(),
            commit_message: {
                let commit_message = git_panel.commit_message.unwrap();
                let non_blank =
                    |value: Option<String>| value.filter(|value| !value.trim().is_empty());
                CommitMessageSettings {
                    agent: commit_message.agent.unwrap(),
                    model: non_blank(commit_message.model.map(String::from)),
                    prompt: non_blank(commit_message.prompt),
                    include_recent_commits: commit_message.include_recent_commits.unwrap(),
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::SettingsStore;

    fn commit_message(cx: &mut TestAppContext) -> CommitMessageSettings {
        cx.update(|cx| GitPanelSettings::get_global(cx).commit_message.clone())
    }

    #[gpui::test]
    fn commit_message_settings_default_to_asking_with_the_agents_own_defaults(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GitPanelSettings::register(cx);
        });
        assert_eq!(
            commit_message(cx),
            CommitMessageSettings {
                agent: CommitMessageAgent::Ask,
                model: None,
                prompt: None,
                include_recent_commits: true,
            }
        );

        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    let commit_message = settings
                        .git_panel
                        .get_or_insert_default()
                        .commit_message
                        .get_or_insert_default();
                    commit_message.agent = Some(CommitMessageAgent::Codex);
                    commit_message.model = Some("gpt-5-mini".into());
                    commit_message.prompt = Some("   ".into());
                    commit_message.include_recent_commits = Some(false);
                });
            });
        });
        assert_eq!(
            commit_message(cx),
            CommitMessageSettings {
                agent: CommitMessageAgent::Codex,
                model: Some("gpt-5-mini".into()),
                prompt: None,
                include_recent_commits: false,
            },
            "a blank prompt means the built-in one"
        );
    }
}
