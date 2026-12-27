//! The commit box's "Generate Commit Message" button: one of the user's agent
//! CLIs writes the message, chosen once and remembered in settings.

use agent_ui::{agent_color, agent_icon};
use git::repository::RepoPath;
use gpui::{BorrowAppContext as _, ClipboardItem, Pixels, Point};
use i18n::{mark, t, tr};
use notifications::status_toast::StatusToast;
use project::agent_server_store::{AgentBinary, AgentId, builtin_agent};
use project::commit_message_generation::{
    COMMIT_MESSAGE_AGENTS as AGENTS, CommitMessageRequest, commit_message_agent_id,
    generate_commit_message,
};
use project::git_store::Repository;
use settings::{CommitMessageAgent, Settings as _, SettingsStore};
use ui::prelude::*;
use ui::{CommonAnimationExt as _, ContextMenu, ContextMenuEntry, Tooltip};

use super::GitPanel;
use crate::git_panel_settings::{CommitMessageSettings, GitPanelSettings};

const ACTION: &str = "generate commit message";

/// The tooltip's second line for an agent whose CLI keeps tools that reach
/// outside the prompt: the diff could have talked it into putting something
/// else in the message.
const NOT_LOCKED_DOWN: &str =
    "This agent's CLI cannot be fully locked down; read the message before committing";

/// What a message is written about: HEAD and the staged paths. Once either has
/// moved on, as a commit made while the agent writes moves both, the message
/// describes something that is no longer about to be committed.
fn commit_subject(repository: &Repository) -> (Option<SharedString>, Vec<RepoPath>) {
    let head = repository
        .head_commit
        .as_ref()
        .map(|commit| commit.sha.clone());
    let staged = repository
        .cached_status()
        .filter(|entry| entry.status.staging().has_staged())
        .map(|entry| entry.repo_path)
        .collect();
    (head, staged)
}

impl GitPanel {
    pub(crate) fn is_generating_commit_message(&self) -> bool {
        self.generating_commit_message.is_some() || self.choosing_commit_message_agent.is_some()
    }

    /// Something for an agent to describe: staged or tracked changes. An
    /// untracked file alone is not in the diff the agent is shown.
    pub(crate) fn can_generate_commit_message(&self) -> bool {
        self.has_staged_changes() || self.has_tracked_changes()
    }

    /// The agent the button runs, for its tooltip, and whether its CLI is
    /// locked down.
    pub(crate) fn commit_message_agent_name(cx: &gpui::App) -> Option<(&'static str, bool)> {
        commit_message_agent_id(GitPanelSettings::get_global(cx).commit_message.agent)
            .and_then(builtin_agent)
            .map(|agent| {
                let locked_down = agent.print_mode.is_some_and(|mode| mode.locked_down);
                (agent.display_name, locked_down)
            })
    }

    /// The sparkle in the commit box's corner; while an agent writes, a spinner
    /// and a Stop button.
    pub(crate) fn render_generate_commit_message_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // A guest of a shared project has no host that would run an agent for it.
        if self.project.read(cx).is_via_collab() {
            return None;
        }
        let busy = self.is_generating_commit_message();
        let enabled = busy || self.can_generate_commit_message();
        let (tooltip, notice): (SharedString, Option<&'static str>) = if busy {
            (t("Stop Generating").into(), None)
        } else if !enabled {
            (t("No changes to describe").into(), None)
        } else {
            match Self::commit_message_agent_name(cx) {
                Some((agent, locked_down)) => (
                    tr!(
                        "Generate Commit Message with {agent} (right-click to change)",
                        agent
                    )
                    .into(),
                    (!locked_down).then_some(NOT_LOCKED_DOWN),
                ),
                None => (t("Generate Commit Message").into(), None),
            }
        };
        let button = IconButton::new(
            "generate-commit-message",
            if busy {
                IconName::Stop
            } else {
                IconName::Sparkle
            },
        )
        .icon_size(IconSize::Small)
        .disabled(!enabled)
        .tooltip(move |_window, cx| match notice {
            Some(notice) => Tooltip::with_meta(tooltip.clone(), None, notice, cx),
            None => Tooltip::simple(tooltip.clone(), cx),
        })
        .on_click(cx.listener(|this, _, window, cx| {
            this.generate_commit_message(&git::GenerateCommitMessage, window, cx)
        }));
        div()
            .id("generate-commit-message-slot")
            .debug_selector(|| "generate-commit-message".into())
            .relative()
            .when(!busy, |this| {
                this.opacity(0.5)
                    .hover(|this| this.opacity(1.0))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.change_commit_message_agent(event.position, window, cx);
                        }),
                    )
            })
            .child(button)
            .when(busy, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::LoadCircle)
                                .size(IconSize::Medium)
                                .color(Color::Muted)
                                .with_rotate_animation(2),
                        ),
                )
            })
            .into_any_element()
            .into()
    }

    /// Starts writing a message, or stops the one being written.
    pub(crate) fn generate_commit_message(
        &mut self,
        _: &git::GenerateCommitMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generating_commit_message.take().is_some()
            || self.choosing_commit_message_agent.take().is_some()
        {
            cx.notify();
            return;
        }
        if !self.can_generate_commit_message() {
            return;
        }
        let settings = GitPanelSettings::get_global(cx).commit_message.clone();
        match commit_message_agent_id(settings.agent) {
            Some(agent) => self.start_generating_commit_message(agent, settings, window, cx),
            None => self.offer_commit_message_agents(window.mouse_position(), true, window, cx),
        }
    }

    /// The same menu as the first click, to pick another agent without writing
    /// a message.
    pub(crate) fn change_commit_message_agent(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_generating_commit_message() {
            return;
        }
        self.offer_commit_message_agents(position, false, window, cx);
    }

    /// The agents whose CLI is installed where the project is, as a menu at
    /// `position`; picking one writes a message too when `then_generate`.
    fn offer_commit_message_agents(
        &mut self,
        position: Point<Pixels>,
        then_generate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current =
            commit_message_agent_id(GitPanelSettings::get_global(cx).commit_message.agent);
        let store = self.project.read(cx).agent_server_store().clone();
        let lookups: Vec<_> = AGENTS
            .iter()
            .map(|(setting, agent)| {
                let lookup = store.update(cx, |store, cx| {
                    store.resolve_agent_binary(&AgentId::new(*agent), cx)
                });
                (*setting, *agent, lookup)
            })
            .collect();
        self.choosing_commit_message_agent = Some(cx.spawn_in(window, async move |this, cx| {
            let mut installed = Vec::new();
            for (setting, agent, lookup) in lookups {
                if matches!(lookup.await, Ok(AgentBinary::Found(_))) {
                    installed.push((setting, agent));
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.choosing_commit_message_agent = None;
                cx.notify();
                if installed.is_empty() {
                    this.show_error_toast(
                        ACTION,
                        anyhow::anyhow!(mark(
                            "No agent CLI is installed. Install Claude Code, Codex, Copilot, \
                             opencode or Antigravity, then try again."
                        )),
                        cx,
                    );
                    return;
                }
                let panel = cx.weak_entity();
                let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
                    menu = menu.header(t("Write commit messages with"));
                    for (setting, agent) in installed {
                        let panel = panel.clone();
                        let name = builtin_agent(agent).map_or(agent, |agent| agent.display_name);
                        menu = menu.item(
                            ContextMenuEntry::new(name)
                                .icon(agent_icon(agent))
                                .icon_color(Color::Custom(agent_color(agent)))
                                .toggleable(IconPosition::End, current == Some(agent))
                                .handler(move |window, cx| {
                                    panel
                                        .update(cx, |this, cx| {
                                            this.choose_commit_message_agent(
                                                setting,
                                                agent,
                                                then_generate,
                                                window,
                                                cx,
                                            )
                                        })
                                        .ok();
                                }),
                        );
                    }
                    menu
                });
                this.set_context_menu(menu, position, window, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Remembers `setting`, and writes the message with it straight away when
    /// `then_generate`.
    pub(crate) fn choose_commit_message_agent(
        &mut self,
        setting: CommitMessageAgent,
        agent: &'static str,
        then_generate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace) = self.workspace.upgrade() {
            let fs = workspace.read(cx).app_state().fs.clone();
            cx.update_global::<SettingsStore, _>(|store, _| {
                store.update_settings_file(fs, move |settings, _| {
                    settings
                        .git_panel
                        .get_or_insert_default()
                        .commit_message
                        .get_or_insert_default()
                        .agent = Some(setting);
                });
            });
        }
        if !then_generate || !self.can_generate_commit_message() {
            cx.notify();
            return;
        }
        // Not read back from the settings: the file is written in the
        // background, and this click should not wait on it.
        let settings = CommitMessageSettings {
            agent: setting,
            ..GitPanelSettings::get_global(cx).commit_message.clone()
        };
        self.start_generating_commit_message(agent, settings, window, cx);
    }

    fn start_generating_commit_message(
        &mut self,
        agent: &'static str,
        settings: CommitMessageSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let repository_id = repository.read(cx).id;
        let subject = commit_subject(repository.read(cx));
        let store = self.project.read(cx).agent_server_store().clone();
        let request = CommitMessageRequest {
            agent: AgentId::new(agent),
            model: settings.model,
            instructions: settings.prompt,
            include_recent_commits: settings.include_recent_commits,
        };
        // What the box held when the agent started, so that text typed while it
        // writes is not thrown away when the answer lands.
        let draft = self.commit_editor.read(cx).text(cx);
        self.generating_commit_message = Some(cx.spawn_in(window, async move |this, cx| {
            let message = generate_commit_message(repository, store, request, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.generating_commit_message = None;
                // The commit box shows whichever repository is active now; a
                // message about another one must not land in it.
                let same_repository = this
                    .active_repository
                    .as_ref()
                    .is_some_and(|active| active.read(cx).id == repository_id);
                if !same_repository {
                    cx.notify();
                    return;
                }
                let same_subject = this
                    .active_repository
                    .as_ref()
                    .is_some_and(|active| commit_subject(active.read(cx)) == subject);
                match message {
                    // Committed, or staged differently, while the agent wrote:
                    // the message describes changes that are no longer the
                    // next commit.
                    Ok(_) if !same_subject => {}
                    Ok(message) if this.commit_editor.read(cx).text(cx) != draft => {
                        this.offer_commit_message(message, cx)
                    }
                    // As one edit, so a single undo brings back what was there.
                    Ok(message) => this.commit_editor.update(cx, |editor, cx| {
                        editor.set_text(message, window, cx);
                    }),
                    Err(error) => this.show_error_toast(ACTION, error, cx),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The message arrived after the user had typed in the box: their text stays,
    /// and the message waits on the clipboard and behind the toast's button.
    fn offer_commit_message(&mut self, message: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(message.clone()));
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let panel = cx.weak_entity();
        workspace.update(cx, |workspace, cx| {
            let toast = StatusToast::new(
                t("Commit message copied: your edits were kept"),
                cx,
                |toast, _cx| {
                    toast
                        .icon(
                            Icon::new(IconName::Sparkle)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .action(t("Use It"), move |window, cx| {
                            panel
                                .update(cx, |panel, cx| {
                                    panel.commit_editor.update(cx, |editor, cx| {
                                        editor.set_text(message.as_str(), window, cx)
                                    })
                                })
                                .ok();
                        })
                },
            );
            workspace.toggle_status_toast(toast, cx)
        });
    }
}
