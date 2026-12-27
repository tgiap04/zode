//! `terminal: import color scheme` and `terminal: select color scheme`.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use fs::Fs;
use fuzzy::{StringMatch, StringMatchCandidate, match_strings};
use gpui::{
    App, AsyncApp, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ParentElement, PathPromptOptions, Render, Styled, Task, WeakEntity, Window, actions,
};
use i18n::{Message, mark, t, tr, tr_message};
use picker::{Picker, PickerDelegate};
use settings::{
    RootUserSettings as _, Settings as _, SettingsStore, TerminalSettingsContent,
    UserSettingsContent, parse_json_with_comments, update_settings_file_with_completion,
};
use terminal::{
    ImportedScheme, is_dark, selected_scheme_name, terminal_settings::TerminalSettings,
};
use theme::ActiveTheme as _;
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

use crate::color_scheme_discovery::{
    Discovery, SchemeLocations, SchemeSource, discover, load_scheme,
};

actions!(
    terminal,
    [
        /// Imports a terminal colour scheme from a Ghostty, Kitty or Warp theme.
        ImportColorScheme,
        /// Chooses which imported colour scheme the terminal uses.
        SelectColorScheme,
    ]
);

pub(crate) fn init(cx: &mut App) {
    terminal::init_color_schemes(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &ImportColorScheme, window, cx| {
            import_color_scheme(workspace, SchemeLocations::from_environment(), window, cx)
        });
        workspace.register_action(select_color_scheme);
    })
    .detach();
}

pub(crate) fn import_color_scheme(
    workspace: &mut Workspace,
    locations: SchemeLocations,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.app_state().fs.clone();
    let discovery = cx.background_spawn({
        let locations = locations.clone();
        async move { discover(fs.as_ref(), &locations).await }
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let Discovery { entries, problems } = discovery.await;
        workspace.update_in(cx, |workspace, window, cx| {
            if !problems.is_empty() {
                show_problem(workspace, Message::separated(problems, "\n"), cx);
            }
            // Import can run again while the themes are still being looked
            // for, and toggling the picker that is up would close it.
            if workspace.active_modal::<ColorSchemePicker>(cx).is_some() {
                return;
            }
            let mut choices: Vec<(String, Choice)> = entries
                .into_iter()
                .map(|entry| (entry.label, Choice::Import(entry.source)))
                .collect();
            choices.push((t("Choose a file…").to_string(), Choice::ChooseFile));
            open_picker(workspace, choices, 0, locations, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn select_color_scheme(
    workspace: &mut Workspace,
    _: &SelectColorScheme,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let mut names: Vec<&String> = TerminalSettings::get_global(cx)
        .color_schemes
        .keys()
        .collect();
    names.sort();
    // The first row is the theme's own colours.
    let selected_index = selected_scheme_name(cx)
        .and_then(|selected| names.iter().position(|name| *name == selected))
        .map_or(0, |index| index + 1);
    let choices = std::iter::once((
        t("Theme colours (no scheme)").to_string(),
        Choice::Select(None),
    ))
    .chain(
        names
            .into_iter()
            .map(|name| (name.clone(), Choice::Select(Some(name.clone())))),
    )
    .collect();
    open_picker(
        workspace,
        choices,
        selected_index,
        SchemeLocations::from_environment(),
        window,
        cx,
    );
}

pub(crate) struct ColorSchemeProblem;
pub(crate) struct ColorSchemeImported;

/// What an import wrote to the settings.
struct Imported {
    name: String,
    dark: bool,
    replaced: bool,
}

impl Imported {
    /// The appearance is named because a scheme for the other one changes
    /// nothing on screen.
    fn notice(&self) -> String {
        let name = &self.name;
        match (self.dark, self.replaced) {
            (true, false) => tr!("Imported \"{name}\" for the dark appearance", name),
            (true, true) => tr!(
                "Imported \"{name}\" for the dark appearance (replaced the scheme of that name)",
                name
            ),
            (false, false) => tr!("Imported \"{name}\" for the light appearance", name),
            (false, true) => tr!(
                "Imported \"{name}\" for the light appearance (replaced the scheme of that name)",
                name
            ),
        }
    }
}

/// Reads the scheme behind `source`, keeps it in the settings and selects it.
/// Resolves to the notice shown, or `None` when nothing was written.
pub(crate) fn import_scheme(
    workspace: &mut Workspace,
    source: SchemeSource,
    locations: SchemeLocations,
    cx: &mut Context<Workspace>,
) -> Task<Option<String>> {
    let fs = workspace.app_state().fs.clone();
    let light = cx.theme().appearance.is_light();
    let load = cx.background_spawn({
        let fs = fs.clone();
        async move {
            let mut problems = Vec::new();
            let scheme = load_scheme(fs.as_ref(), &locations, source, light, &mut problems).await;
            (scheme, problems)
        }
    });
    cx.spawn(async move |workspace, cx| {
        let (scheme, problems) = load.await;
        if !problems.is_empty() {
            workspace
                .update(cx, |workspace, cx| {
                    show_problem(workspace, Message::separated(problems, "\n"), cx);
                })
                .log_err();
        }
        let saved = match scheme {
            Ok(scheme) => save_scheme(fs, scheme, light, cx).await,
            Err(error) => Err(error),
        };
        match saved {
            Ok(imported) => {
                let notice = imported.notice();
                workspace
                    .update(cx, |workspace, cx| {
                        let id = NotificationId::unique::<ColorSchemeImported>();
                        workspace.show_toast(Toast::new(id, notice.clone()).autohide(), cx);
                    })
                    .log_err();
                Some(notice)
            }
            Err(error) => {
                report(
                    &workspace,
                    mark("Could not import the colour scheme"),
                    error,
                    cx,
                );
                None
            }
        }
    })
}

/// Refuses settings whose terminal section, or the schemes saved in it, cannot
/// be read. To the settings store that is the same as nothing being there, and
/// adding one scheme would write it in place of all that is.
pub(crate) fn ensure_schemes_can_be_added(settings: &str) -> Result<()> {
    if settings.trim().is_empty() {
        return Ok(());
    }
    let written: serde_json::Value = parse_json_with_comments(settings)?;
    let Some(terminal) = written.get("terminal").filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let (read, _) = UserSettingsContent::parse_json(settings);
    let Some(read) = read.and_then(|read| read.content.terminal) else {
        bail!("`terminal` in the settings file cannot be read");
    };
    let Some(schemes) = terminal
        .get("color_schemes")
        .filter(|value| !value.is_null())
    else {
        return Ok(());
    };
    if read.color_schemes.is_some() {
        return Ok(());
    }
    let unreadable = schemes
        .as_object()
        .and_then(|schemes| schemes.iter().find(|(_, scheme)| !scheme.is_object()));
    match unreadable {
        Some((name, _)) => bail!(
            "`{name}` in `terminal.color_schemes` of the settings file is not a colour scheme"
        ),
        None => bail!("`terminal.color_schemes` in the settings file cannot be read"),
    }
}

async fn save_scheme(
    fs: Arc<dyn Fs>,
    scheme: ImportedScheme,
    light: bool,
    cx: &mut AsyncApp,
) -> Result<Imported> {
    ensure_schemes_can_be_added(&SettingsStore::load_settings(&fs).await?)?;
    let dark = scheme
        .colors
        .background
        .as_deref()
        .and_then(is_dark)
        .unwrap_or(!light);
    let name = scheme.name.clone();
    let (replaced, written) = cx.update(|cx| {
        let replaced = TerminalSettings::get_global(cx)
            .color_schemes
            .contains_key(&scheme.name);
        let written = update_settings_file_with_completion(fs, cx, move |settings, _| {
            let terminal = settings.terminal.get_or_insert_default();
            write_selection(terminal, dark, Some(scheme.name.clone()));
            terminal
                .color_schemes
                .get_or_insert_default()
                .insert(scheme.name, scheme.colors);
        });
        (replaced, written)
    });
    written.await.context("the settings were not written")??;
    Ok(Imported {
        name,
        dark,
        replaced,
    })
}

/// Selects `name`, or the theme's own colours, for the dark or the light
/// appearance.
fn write_selection(terminal: &mut TerminalSettingsContent, dark: bool, name: Option<String>) {
    let selection = terminal.color_scheme.get_or_insert_default();
    if dark {
        selection.dark = name;
    } else {
        selection.light = name;
    }
}

/// Selects `name`, or the theme's own colours, for the appearance in use.
fn save_selection(workspace: &mut Workspace, name: Option<String>, cx: &mut Context<Workspace>) {
    let fs = workspace.app_state().fs.clone();
    let light = cx.theme().appearance.is_light();
    cx.spawn(async move |workspace, cx| {
        let written = async {
            ensure_schemes_can_be_added(&SettingsStore::load_settings(&fs).await?)?;
            let written = cx.update(|cx| {
                update_settings_file_with_completion(fs, cx, move |settings, _| {
                    write_selection(settings.terminal.get_or_insert_default(), !light, name);
                })
            });
            written.await.context("the settings were not written")?
        };
        if let Err(error) = written.await {
            report(
                &workspace,
                mark("Could not select the colour scheme"),
                error,
                cx,
            );
        }
    })
    .detach();
}

fn report(
    workspace: &WeakEntity<Workspace>,
    what: &'static str,
    error: anyhow::Error,
    cx: &mut AsyncApp,
) {
    let message = tr_message!(
        "{what}: {error}",
        what = Message::from(what),
        error = Message::of(&error)
    );
    workspace
        .update(cx, |workspace, cx| show_problem(workspace, message, cx))
        .log_err();
}

fn show_problem(workspace: &mut Workspace, message: Message, cx: &mut Context<Workspace>) {
    log::warn!("{message}");
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<ColorSchemeProblem>(),
            message.shown().to_string(),
        ),
        cx,
    );
}

fn choose_file(workspace: WeakEntity<Workspace>, locations: SchemeLocations, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        // Ghostty keeps its files under `~/.config`.
        show_hidden: true,
        prompt: Some(t("Import").into()),
    });
    cx.spawn(async move |cx| {
        let path = match chosen.await {
            Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
            Ok(Err(error)) => {
                report(&workspace, mark("Could not choose a file"), error, cx);
                None
            }
            // The prompt was dropped without an answer: nothing was chosen.
            Err(_) => None,
        };
        let Some(path) = path else {
            return;
        };
        let import = workspace.update(cx, |workspace, cx| {
            import_scheme(workspace, SchemeSource::for_file(path), locations, cx)
        });
        if let Some(import) = import.log_err() {
            import.await;
        }
    })
    .detach();
}

#[derive(Clone)]
enum Choice {
    Import(SchemeSource),
    ChooseFile,
    Select(Option<String>),
}

fn open_picker(
    workspace: &mut Workspace,
    choices: Vec<(String, Choice)>,
    selected_index: usize,
    locations: SchemeLocations,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak_workspace = cx.weak_entity();
    workspace.toggle_modal(window, cx, move |window, cx| {
        let delegate = ColorSchemeDelegate {
            modal: cx.entity().downgrade(),
            workspace: weak_workspace,
            locations,
            matches: all_matches(&choices),
            choices,
            selected_index,
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        ColorSchemePicker { picker }
    });
}

fn all_matches(choices: &[(String, Choice)]) -> Vec<StringMatch> {
    choices
        .iter()
        .enumerate()
        .map(|(candidate_id, (label, _))| StringMatch {
            candidate_id,
            string: label.clone(),
            positions: Vec::new(),
            score: 0.0,
        })
        .collect()
}

pub(crate) struct ColorSchemePicker {
    picker: Entity<Picker<ColorSchemeDelegate>>,
}

impl ColorSchemePicker {
    #[cfg(test)]
    pub(crate) fn labels(&self, cx: &App) -> Vec<String> {
        let delegate = &self.picker.read(cx).delegate;
        delegate
            .matches
            .iter()
            .map(|found| found.string.clone())
            .collect()
    }
}

impl Render for ColorSchemePicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ColorSchemePicker")
            .w(rems(34.))
            .child(self.picker.clone())
    }
}

impl Focusable for ColorSchemePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for ColorSchemePicker {}

impl ModalView for ColorSchemePicker {}

struct ColorSchemeDelegate {
    modal: WeakEntity<ColorSchemePicker>,
    workspace: WeakEntity<Workspace>,
    locations: SchemeLocations,
    choices: Vec<(String, Choice)>,
    matches: Vec<StringMatch>,
    selected_index: usize,
}

impl PickerDelegate for ColorSchemeDelegate {
    type ListItem = ListItem;

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        t("Select a terminal colour scheme…").into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        if query.is_empty() {
            self.matches = all_matches(&self.choices);
            self.selected_index = self
                .selected_index
                .min(self.matches.len().saturating_sub(1));
            cx.notify();
            return Task::ready(());
        }
        let candidates: Vec<StringMatchCandidate> = self
            .choices
            .iter()
            .enumerate()
            .map(|(candidate_id, (label, _))| StringMatchCandidate::new(candidate_id, label))
            .collect();
        let background = cx.background_executor().clone();
        cx.spawn_in(window, async move |picker, cx| {
            let matches = match_strings(
                &candidates,
                &query,
                false,
                true,
                100,
                &Default::default(),
                background,
            )
            .await;
            picker
                .update(cx, |picker, cx| {
                    picker.delegate.matches = matches;
                    picker.delegate.selected_index = 0;
                    cx.notify();
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let choice = self
            .matches
            .get(self.selected_index)
            .and_then(|found| self.choices.get(found.candidate_id))
            .map(|(_, choice)| choice.clone());
        let workspace = self.workspace.clone();
        let locations = self.locations.clone();
        match choice {
            Some(Choice::Import(source)) => {
                workspace
                    .update(cx, |workspace, cx| {
                        import_scheme(workspace, source, locations, cx).detach()
                    })
                    .log_err();
            }
            Some(Choice::ChooseFile) => choose_file(workspace, locations, cx),
            Some(Choice::Select(name)) => {
                workspace
                    .update(cx, |workspace, cx| save_selection(workspace, name, cx))
                    .log_err();
            }
            None => {}
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let found = self.matches.get(index)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(HighlightedLabel::new(
                    found.string.clone(),
                    found.positions.clone(),
                )),
        )
    }
}
