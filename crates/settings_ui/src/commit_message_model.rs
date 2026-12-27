//! The commit message model field: a text box, and beside it the models the
//! chosen agent's CLI lists. The list is asked of the installed CLI, never kept
//! here, so it follows the CLI's updates and the user's account.

use gpui::{AnyElement, App, Global, ReadGlobal as _, SharedString, Task, Window};
use i18n::{error_text, mark, t};
use project::agent_server_store::{AgentId, builtin_agent};
use project::commit_message_generation::commit_message_agent_id;
use settings::{CommitMessageModel, SettingsStore};
use std::collections::HashMap;
use ui::{ContextMenu, IconButton, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::AppState;

use crate::{
    SettingField, SettingsFieldMetadata, SettingsUiFile, render_text_field, update_settings_file,
};

#[derive(Clone)]
pub(crate) enum ModelList {
    Loading,
    Loaded(Vec<SharedString>),
    Failed(SharedString),
}

/// Why there is no list when no local project is open. Not kept with the
/// lists: a project opened later can answer.
const NO_LOCAL_PROJECT: &str = mark("Open a local project to list its models");

/// Each agent's list, asked for once per run of the app and again on Reload.
#[derive(Default)]
pub(crate) struct CommitMessageModelLists {
    lists: HashMap<&'static str, ModelList>,
    loads: HashMap<&'static str, Task<()>>,
}

impl Global for CommitMessageModelLists {}

impl CommitMessageModelLists {
    pub(crate) fn list(agent: &'static str, cx: &mut App) -> ModelList {
        if let Some(list) = cx
            .try_global::<Self>()
            .and_then(|lists| lists.lists.get(agent))
        {
            return list.clone();
        }
        Self::load(agent, cx);
        // `load` keeps a list, even one still loading, unless there was no
        // project to ask.
        cx.try_global::<Self>()
            .and_then(|lists| lists.lists.get(agent))
            .cloned()
            .unwrap_or_else(|| ModelList::Failed(NO_LOCAL_PROJECT.into()))
    }

    pub(crate) fn load(agent: &'static str, cx: &mut App) {
        let listing = local_project_store(cx).map(|store| {
            store.update(cx, |store, cx| {
                store.list_agent_models(&AgentId::new(agent), cx)
            })
        });
        let Some(listing) = listing else {
            if cx.has_global::<Self>() {
                cx.global_mut::<Self>().lists.remove(agent);
            }
            return;
        };
        let load = cx.spawn(async move |cx| {
            let list = match listing.await {
                Ok(models) => ModelList::Loaded(models.into_iter().map(Into::into).collect()),
                Err(error) => ModelList::Failed(error_text(&error).into()),
            };
            cx.update(|cx| {
                let lists = cx.default_global::<Self>();
                lists.lists.insert(agent, list);
                lists.loads.remove(agent);
                cx.refresh_windows();
            });
        });
        let lists = cx.default_global::<Self>();
        lists.lists.insert(agent, ModelList::Loading);
        lists.loads.insert(agent, load);
    }
}

/// The agent CLIs are found from a project's environment, which only a local
/// project has on this machine.
fn local_project_store(
    cx: &App,
) -> Option<gpui::Entity<project::agent_server_store::AgentServerStore>> {
    let app_state = AppState::try_global(cx)?;
    let workspace_store = app_state.workspace_store.read(cx);
    workspace_store
        .workspaces()
        .filter_map(|workspace| workspace.upgrade())
        .map(|workspace| workspace.read(cx).project().clone())
        .find(|project| project.read(cx).is_local())
        .map(|project| project.read(cx).agent_server_store().clone())
}

pub(crate) fn render_commit_message_model_field(
    field: SettingField<CommitMessageModel>,
    file: SettingsUiFile,
    metadata: Option<&SettingsFieldMetadata>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = SettingsStore::global(cx);
    let agent = store
        .get_value_from_file(file.to_settings(), |settings| {
            settings
                .git_panel
                .as_ref()?
                .commit_message
                .as_ref()?
                .agent
                .as_ref()
        })
        .1
        .copied()
        .and_then(commit_message_agent_id);
    let current: SharedString = store
        .get_value_from_file(file.to_settings(), field.pick)
        .1
        .map(|model| model.0.clone().into())
        .unwrap_or_default();

    let text_field = render_text_field(field, file.clone(), metadata, window, cx);
    let Some(agent) = agent else {
        return text_field;
    };
    // Asked for as soon as the field shows, so the menu is usually ready by the
    // time it is opened.
    let list = CommitMessageModelLists::list(agent, cx);
    let not_locked_down = builtin_agent(agent)
        .and_then(|agent| agent.print_mode)
        .is_some_and(|mode| !mode.locked_down);

    let field = h_flex().gap_1().child(text_field).child(
        PopoverMenu::new("commit-message-models")
            .trigger(
                IconButton::new("commit-message-models-trigger", IconName::ChevronDown)
                    .icon_size(IconSize::Small)
                    .tab_index(0_isize)
                    .tooltip(Tooltip::text(t("Models This Agent Lists"))),
            )
            .menu(move |window, cx| {
                let list = list.clone();
                let current = current.clone();
                let file = file.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    model_menu(menu, agent, list, current, field, file)
                }))
            })
            .anchor(gpui::Anchor::TopRight),
    );
    if !not_locked_down {
        return field.into_any_element();
    }
    // The diff could talk a CLI that keeps tools reaching outside the prompt
    // into putting something else in the message.
    v_flex()
        .gap_0p5()
        .child(field)
        .child(
            Label::new(t(
                "This agent's CLI cannot be fully locked down; read its messages before committing",
            ))
            .size(LabelSize::XSmall)
            .color(Color::Muted),
        )
        .into_any_element()
}

fn model_menu(
    mut menu: ContextMenu,
    agent: &'static str,
    list: ModelList,
    current: SharedString,
    field: SettingField<CommitMessageModel>,
    file: SettingsUiFile,
) -> ContextMenu {
    match list {
        ModelList::Loading => {
            menu = menu.label(t("Loading models…"));
        }
        ModelList::Failed(error) => {
            menu = menu.label(error);
        }
        ModelList::Loaded(models) => {
            menu = menu.toggleable_entry(
                t("Agent's Default"),
                current.is_empty(),
                ui::IconPosition::End,
                None,
                {
                    let file = file.clone();
                    move |window, cx| write_model(&field, &file, None, window, cx)
                },
            );
            for model in models {
                let selected = model == current;
                let file = file.clone();
                let value = model.clone();
                menu = menu.toggleable_entry(
                    model,
                    selected,
                    ui::IconPosition::End,
                    None,
                    move |window, cx| {
                        write_model(&field, &file, Some(value.to_string()), window, cx)
                    },
                );
            }
        }
    }
    menu.separator()
        .entry(t("Reload Models"), None, move |_, cx| {
            CommitMessageModelLists::load(agent, cx)
        })
}

fn write_model(
    field: &SettingField<CommitMessageModel>,
    file: &SettingsUiFile,
    model: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let write = field.write;
    update_settings_file(
        file.clone(),
        field.json_path,
        window,
        cx,
        move |settings, _| write(settings, model.map(CommitMessageModel)),
    )
    .log_err();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    /// With nothing to run the CLI from, the menu says why, rather than
    /// loading for ever.
    #[gpui::test]
    fn with_no_local_project_the_list_says_so(cx: &mut TestAppContext) {
        let list = cx.update(|cx| CommitMessageModelLists::list("codex-acp", cx));
        match list {
            ModelList::Failed(reason) => assert!(reason.contains("local project"), "{reason}"),
            ModelList::Loading => panic!("still loading with nothing to load from"),
            ModelList::Loaded(models) => panic!("listed {models:?} from nowhere"),
        }
    }

    /// A project opened later can list the models: the answer for having none
    /// is not kept.
    #[gpui::test]
    fn having_no_local_project_is_asked_again_next_time(cx: &mut TestAppContext) {
        cx.update(|cx| CommitMessageModelLists::list("codex-acp", cx));
        let cached = cx.update(|cx| {
            cx.try_global::<CommitMessageModelLists>()
                .is_some_and(|lists| lists.lists.contains_key("codex-acp"))
        });
        assert!(!cached, "the failure was cached");
    }
}
