mod agent_resume;
mod color_scheme_discovery;
mod color_scheme_picker;
#[cfg(test)]
mod color_scheme_tests;
pub mod kept_terminals;
mod kitty_config;
mod persistence;
mod quick_commands;
pub mod terminal_element;
pub mod terminal_panel;
mod terminal_path_like_target;
pub mod terminal_scrollbar;

pub use quick_commands::SendQuickPromptToAgent;

use agent_sessions::ClaudeProvider;
use editor::{
    Editor, EditorSettings, actions::SelectAll, blink_manager::BlinkManager,
    ui_scrollbar_settings_from_raw,
};
use gpui::{
    Action, AnyElement, App, ClipboardEntry, DismissEvent, Entity, EventEmitter, ExternalPaths,
    FocusHandle, Focusable, Font, KeyContext, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton,
    MouseDownEvent, Pixels, Point, Render, ScrollWheelEvent, Styled, Subscription, Task,
    WeakEntity, actions, anchored, deferred, div,
};
use i18n::{t, tr};
use kept_terminals::Restored;
use menu;
use persistence::TerminalDb;
use project::{Project, ProjectEntryId, search::SearchQuery};
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{Settings, SettingsStore, TerminalBlink, WorkingDirectory};
use std::{
    any::Any,
    cell::Cell,
    cmp,
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use task::TaskId;
use terminal::{
    Clear, Copy, Event, HoveredWord, MaybeNavigationTarget, Paste, ResetTerminal, ScrollLineDown,
    ScrollLineUp, ScrollPageDown, ScrollPageUp, ScrollToBottom, ScrollToTop, ShowCharacterPalette,
    TaskState, TaskStatus, Terminal, TerminalBounds, ToggleViMode,
    alacritty_terminal::{
        index::Point as AlacPoint,
        term::{TermMode, point_to_viewport, search::RegexSearch},
    },
    mappings::kitty_keys,
    terminal_settings::{CursorShape, TerminalSettings},
    terminal_theme,
};
use terminal_element::TerminalElement;
use terminal_panel::TerminalPanel;
use terminal_path_like_target::{hover_path_like_target, open_path_like_target};
use terminal_scrollbar::TerminalScrollHandle;
use ui::design_metrics::terminal as metrics;
use ui::{
    ContextMenu, Divider, ScrollAxes, Scrollbars, Tooltip, WithScrollbar,
    prelude::*,
    scrollbars::{self, ScrollbarVisibility},
};
use util::{ResultExt, shell::ShellKind};
use workspace::{
    CloseActiveItem, DraggedSelection, DraggedTab, NewCenterTerminal, NewTerminal, Pane,
    ToolbarItemLocation, Workspace, WorkspaceId, delete_unloaded_items,
    item::{
        HighlightedText, Item, ItemEvent, SerializableItem, TabContentParams, TabTooltipContent,
    },
    register_serializable_item,
    searchable::{
        Direction, SearchEvent, SearchOptions, SearchToken, SearchableItem, SearchableItemHandle,
    },
};
use zode_actions::assistant::InlineAssist;

struct ImeState {
    marked_text: String,
}

/// What a drop of paths types into a text box, quoted for the system shell.
/// See [`dropped_paths_text_for_shell`].
pub fn dropped_paths_text(paths: &[PathBuf]) -> String {
    dropped_paths_text_for_shell(paths, ShellKind::system())
}

/// What a drop of paths types into a shell of `shell_kind`: each path quoted
/// so the shell reads it back as one literal word, set off by spaces so several
/// stay apart and the cursor ends clear of the last one. Empty when no path
/// can be typed.
///
/// A path holding a control character is left out: no quoting stops a newline
/// from pressing Enter or an ESC from ending a bracketed paste early.
pub fn dropped_paths_text_for_shell(paths: &[PathBuf], shell_kind: ShellKind) -> String {
    let mut text = String::new();
    for path in paths {
        let quoted = path
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
            .and_then(|path| shell_kind.try_quote_for_typing(path));
        match quoted {
            Some(quoted) => {
                text.push(' ');
                text.push_str(&quoted);
            }
            None => log::warn!("left out a dropped path that cannot be typed into a shell safely"),
        }
    }
    if !text.is_empty() {
        text.push(' ');
    }
    text
}

/// The absolute paths a drop from the project panel stands for, or `None` when
/// the drop is not one.
pub fn dropped_entry_paths(dropped: &dyn Any, project: &Project, cx: &App) -> Option<Vec<PathBuf>> {
    if let Some(selection) = dropped.downcast_ref::<DraggedSelection>() {
        Some(
            selection
                .items()
                .map(|selected_entry| selected_entry.entry_id)
                .filter_map(|entry_id| project.path_for_entry(entry_id, cx))
                .filter_map(|project_path| project.absolute_path(&project_path, cx))
                .collect(),
        )
    } else if let Some(&entry_id) = dropped.downcast_ref::<ProjectEntryId>() {
        Some(
            project
                .path_for_entry(entry_id, cx)
                .and_then(|project_path| project.absolute_path(&project_path, cx))
                .into_iter()
                .collect(),
        )
    } else {
        None
    }
}

const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// Event to transmit the scroll from the element to the view
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollTerminal(pub i32);

/// Sends the specified text directly to the terminal.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Action)]
#[action(namespace = terminal)]
pub struct SendText(String);

/// Sends a keystroke sequence to the terminal.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Action)]
#[action(namespace = terminal)]
pub struct SendKeystroke(String);

actions!(
    terminal,
    [
        /// Reruns the last executed task in the terminal.
        RerunTask,
    ]
);

/// Renames the terminal tab.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Action)]
#[action(namespace = terminal)]
pub struct RenameTerminal;

pub fn init(cx: &mut App) {
    terminal_panel::init(cx);
    color_scheme_picker::init(cx);

    register_serializable_item::<TerminalView>(cx);

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(TerminalView::deploy);
    })
    .detach();
}

pub struct BlockProperties {
    pub height: u8,
    pub render: Box<dyn Send + Fn(&mut BlockContext) -> AnyElement>,
}

pub struct BlockContext<'a, 'b> {
    pub window: &'a mut Window,
    pub context: &'b mut App,
    pub dimensions: TerminalBounds,
}

///A terminal view, maintains the PTY's file handles and communicates with the terminal
/// How faded the inactive panes of a split terminal panel are drawn: Orca's 0.9.
const INACTIVE_PANE_OPACITY: f32 = 0.9;

pub struct TerminalView {
    terminal: Entity<Terminal>,
    workspace: WeakEntity<Workspace>,
    project: WeakEntity<Project>,
    focus_handle: FocusHandle,
    //Currently using iTerm bell, show bell emoji in tab until input is received
    has_bell: bool,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    cursor_shape: CursorShape,
    blink_manager: Entity<BlinkManager>,
    mode: TerminalMode,
    blinking_terminal_enabled: bool,
    needs_serialize: bool,
    custom_title: Option<String>,
    agent_session: agent_resume::AgentSessionWatch,
    closed_by_user: Cell<bool>,
    hover: Option<HoverTarget>,
    hover_tooltip_update: Task<()>,
    workspace_id: Option<WorkspaceId>,
    show_breadcrumbs: bool,
    block_below_cursor: Option<Rc<BlockProperties>>,
    align_rows_to_bottom: bool,
    /// Drawn faded: another pane of a split terminal panel is the active one.
    dimmed: bool,
    agent_line_height: bool,
    scroll_top: Pixels,
    scroll_handle: TerminalScrollHandle,
    ime_state: Option<ImeState>,
    self_handle: WeakEntity<Self>,
    rename_editor: Option<Entity<Editor>>,
    rename_editor_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    _terminal_subscriptions: Vec<Subscription>,
}

#[derive(Default, Clone)]
pub enum TerminalMode {
    #[default]
    Standalone,
    Embedded {
        max_lines_when_unfocused: Option<usize>,
    },
}

#[derive(Clone)]
pub enum ContentMode {
    Scrollable,
    Inline {
        displayed_lines: usize,
        total_lines: usize,
    },
}

impl ContentMode {
    pub fn is_limited(&self) -> bool {
        match self {
            ContentMode::Scrollable => false,
            ContentMode::Inline {
                displayed_lines,
                total_lines,
            } => displayed_lines < total_lines,
        }
    }

    pub fn is_scrollable(&self) -> bool {
        matches!(self, ContentMode::Scrollable)
    }
}

#[derive(Debug)]
#[cfg_attr(test, derive(Clone, Eq, PartialEq))]
struct HoverTarget {
    tooltip: String,
    hovered_word: HoveredWord,
}

impl EventEmitter<Event> for TerminalView {}
impl EventEmitter<ItemEvent> for TerminalView {}
impl EventEmitter<SearchEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalView {
    ///Create a new Terminal in the current working directory or the user's home directory
    pub fn deploy(
        workspace: &mut Workspace,
        action: &NewCenterTerminal,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let local = action.local;
        // The action's own directory wins: it was chosen for this one terminal,
        // where the setting describes what every other terminal should do.
        let working_directory = action
            .working_directory
            .clone()
            .or_else(|| default_working_directory(workspace, cx));
        TerminalPanel::add_center_terminal(workspace, window, cx, move |project, cx| {
            if local {
                project.create_local_terminal(cx)
            } else {
                project.create_tab_terminal(working_directory, cx)
            }
        })
        .detach_and_log_err(cx);
    }

    pub fn new(
        terminal: Entity<Terminal>,
        workspace: WeakEntity<Workspace>,
        workspace_id: Option<WorkspaceId>,
        project: WeakEntity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let workspace_handle = workspace.clone();
        let terminal_subscriptions =
            subscribe_for_terminal_events(&terminal, workspace, window, cx);

        let focus_handle = cx.focus_handle();
        let focus_in = cx.on_focus_in(&focus_handle, window, |terminal_view, window, cx| {
            terminal_view.focus_in(window, cx);
        });
        let focus_out = cx.on_focus_out(
            &focus_handle,
            window,
            |terminal_view, _event, window, cx| {
                terminal_view.focus_out(window, cx);
            },
        );
        let cursor_shape = TerminalSettings::get_global(cx).cursor_shape;

        let scroll_handle = TerminalScrollHandle::new(terminal.read(cx));

        let blink_manager = cx.new(|cx| {
            BlinkManager::new(
                CURSOR_BLINK_INTERVAL,
                |cx| {
                    !matches!(
                        TerminalSettings::get_global(cx).blinking,
                        TerminalBlink::Off
                    )
                },
                cx,
            )
        });

        terminal.update(cx, |terminal, _| terminal.has_tab());
        let is_kept = terminal.read(cx).kept_id().is_some();
        if is_kept {
            kept_terminals::end_when_closed(cx);
        }

        let subscriptions = vec![
            focus_in,
            focus_out,
            cx.observe(&blink_manager, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(Self::settings_changed),
        ];

        Self {
            terminal,
            workspace: workspace_handle,
            project,
            has_bell: false,
            focus_handle,
            context_menu: None,
            cursor_shape,
            blink_manager,
            blinking_terminal_enabled: false,
            hover: None,
            hover_tooltip_update: Task::ready(()),
            mode: TerminalMode::Standalone,
            workspace_id,
            show_breadcrumbs: TerminalSettings::get_global(cx).toolbar.breadcrumbs,
            block_below_cursor: None,
            align_rows_to_bottom: false,
            dimmed: false,
            agent_line_height: false,
            scroll_top: Pixels::ZERO,
            scroll_handle,
            // Were its id not stored, no tab would find it again.
            needs_serialize: is_kept,
            custom_title: None,
            agent_session: Default::default(),
            closed_by_user: Default::default(),
            ime_state: None,
            self_handle: cx.entity().downgrade(),
            rename_editor: None,
            rename_editor_subscription: None,
            _subscriptions: subscriptions,
            _terminal_subscriptions: terminal_subscriptions,
        }
    }

    /// Enable 'embedded' mode where the terminal displays the full content with an optional limit of lines.
    pub fn set_embedded_mode(
        &mut self,
        max_lines_when_unfocused: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.mode = TerminalMode::Embedded {
            max_lines_when_unfocused,
        };
        cx.notify();
    }

    /// Puts the space left under the last whole row above the first one instead,
    /// so the bottom row sits on the pane's bottom inset. For a program that
    /// keeps its input on the last rows, which would otherwise float up to a row
    /// clear of that inset.
    /// Fades the terminal, the way Orca draws the panes of a split that are
    /// not the active one, so the eye finds the pane that takes the keys.
    pub fn set_dimmed(&mut self, dimmed: bool, cx: &mut Context<Self>) {
        if self.dimmed != dimmed {
            self.dimmed = dimmed;
            cx.notify();
        }
    }

    pub fn set_align_rows_to_bottom(&mut self, align: bool, cx: &mut Context<Self>) {
        self.align_rows_to_bottom = align;
        cx.notify();
    }

    /// Spaces the rows by `terminal.agent_line_height` instead of
    /// `terminal.line_height`.
    pub fn set_agent_line_height(&mut self, agent: bool, cx: &mut Context<Self>) {
        self.agent_line_height = agent;
        cx.notify();
    }

    const MAX_EMBEDDED_LINES: usize = 1_000;

    /// Returns the current `ContentMode` depending on the set `TerminalMode` and the current number of lines
    ///
    /// Note: Even in embedded mode, the terminal will fallback to scrollable when its content exceeds `MAX_EMBEDDED_LINES`
    pub fn content_mode(&self, window: &Window, cx: &App) -> ContentMode {
        match &self.mode {
            TerminalMode::Standalone => ContentMode::Scrollable,
            TerminalMode::Embedded {
                max_lines_when_unfocused,
            } => {
                let total_lines = self.terminal.read(cx).total_lines();

                if total_lines > Self::MAX_EMBEDDED_LINES {
                    ContentMode::Scrollable
                } else {
                    let mut displayed_lines = total_lines;

                    if !self.focus_handle.is_focused(window)
                        && let Some(max_lines) = max_lines_when_unfocused
                    {
                        displayed_lines = displayed_lines.min(*max_lines)
                    }

                    ContentMode::Inline {
                        displayed_lines,
                        total_lines,
                    }
                }
            }
        }
    }

    /// Sets the marked (pre-edit) text from the IME.
    pub(crate) fn set_marked_text(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return self.clear_marked_text(cx);
        }
        self.ime_state = Some(ImeState { marked_text: text });
        cx.notify();
    }

    /// Gets the current marked range (UTF-16).
    pub(crate) fn marked_text_range(&self) -> Option<Range<usize>> {
        self.ime_state
            .as_ref()
            .map(|state| 0..state.marked_text.encode_utf16().count())
    }

    /// Clears the marked (pre-edit) text state.
    pub(crate) fn clear_marked_text(&mut self, cx: &mut Context<Self>) {
        if self.ime_state.is_some() {
            self.ime_state = None;
            cx.notify();
        }
    }

    /// Commits (sends) the given text to the PTY. Called by InputHandler::replace_text_in_range.
    pub(crate) fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !text.is_empty() {
            let predicts_typing = self.terminal.update(cx, |term, _| {
                term.input(text.to_string().into_bytes());
                term.predicts_typing()
            });
            if predicts_typing {
                cx.notify();
            }
        }
    }

    pub(crate) fn terminal_bounds(&self, cx: &App) -> TerminalBounds {
        self.terminal.read(cx).last_content().terminal_bounds
    }

    pub fn entity(&self) -> &Entity<Terminal> {
        &self.terminal
    }

    pub fn has_bell(&self) -> bool {
        self.has_bell
    }

    pub fn custom_title(&self) -> Option<&str> {
        self.custom_title.as_deref()
    }

    pub fn set_custom_title(&mut self, label: Option<String>, cx: &mut Context<Self>) {
        let label = label.filter(|l| !l.trim().is_empty());
        if self.custom_title != label {
            self.custom_title = label;
            self.needs_serialize = true;
            cx.emit(ItemEvent::UpdateTab);
            cx.notify();
        }
    }

    pub fn is_renaming(&self) -> bool {
        self.rename_editor.is_some()
    }

    pub fn rename_editor_is_focused(&self, window: &Window, cx: &App) -> bool {
        self.rename_editor
            .as_ref()
            .is_some_and(|editor| editor.focus_handle(cx).is_focused(window))
    }

    fn finish_renaming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.rename_editor.take() else {
            return;
        };
        self.rename_editor_subscription = None;
        if save {
            let new_label = editor.read(cx).text(cx).trim().to_string();
            let label = if new_label.is_empty() {
                None
            } else {
                // Only set custom_title if the text differs from the terminal's dynamic title.
                // This prevents subtle layout changes when clicking away without making changes.
                let terminal_title = self.terminal.read(cx).title(true);
                if new_label == terminal_title {
                    None
                } else {
                    Some(new_label)
                }
            };
            self.set_custom_title(label, cx);
        }
        cx.notify();
        self.focus_handle.focus(window, cx);
    }

    pub fn rename_terminal(
        &mut self,
        _: &RenameTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal.read(cx).task().is_some() {
            return;
        }

        let current_label = self
            .custom_title
            .clone()
            .unwrap_or_else(|| self.terminal.read(cx).title(true));

        let rename_editor = cx.new(|cx| Editor::single_line(window, cx));
        let rename_editor_subscription = cx.subscribe_in(&rename_editor, window, {
            let rename_editor = rename_editor.clone();
            move |_this, _, event, window, cx| {
                if let editor::EditorEvent::Blurred = event {
                    // Defer to let focus settle (avoids canceling during double-click).
                    let rename_editor = rename_editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let still_current = this
                            .rename_editor
                            .as_ref()
                            .is_some_and(|current| current == &rename_editor);
                        if still_current && !rename_editor.focus_handle(cx).is_focused(window) {
                            this.finish_renaming(false, window, cx);
                        }
                    });
                }
            }
        });

        self.rename_editor = Some(rename_editor.clone());
        self.rename_editor_subscription = Some(rename_editor_subscription);

        rename_editor.update(cx, |editor, cx| {
            editor.set_text(current_label, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    pub fn clear_bell(&mut self, cx: &mut Context<TerminalView>) {
        self.has_bell = false;
        cx.emit(Event::Wakeup);
    }

    pub fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        link: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let assistant_enabled = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<TerminalPanel>(cx))
            .is_some_and(|terminal_panel| terminal_panel.read(cx).assistant_enabled());
        let send_to_agent = window.is_action_available_in(
            &zode_actions::agent::SendSelectionToAgent,
            &self.focus_handle,
        );
        let focus_handle = self.focus_handle.clone();
        let context_menu =
            terminal_panel::menu_with_paired_hosts(window, cx, move |menu, hosts| {
                let menu = menu
                    .context(focus_handle.clone())
                    .when_some(link.as_deref(), workspace::link_menu_entries)
                    .action(t("New Terminal"), Box::new(NewTerminal::default()))
                    .action(
                        t("New Center Terminal"),
                        Box::new(NewCenterTerminal::default()),
                    );
                terminal_panel::host_terminal_entries(menu, hosts)
                    .separator()
                    .action(t("Copy"), Box::new(Copy))
                    .action(t("Paste"), Box::new(Paste))
                    .action(t("Select All"), Box::new(SelectAll))
                    .action(t("Clear"), Box::new(Clear))
                    .action(t("Reset Terminal"), Box::new(ResetTerminal))
                    .when(send_to_agent, |menu| {
                        menu.separator().action(
                            t("Send Selection to Agent"),
                            Box::new(zode_actions::agent::SendSelectionToAgent),
                        )
                    })
                    .when(assistant_enabled, |menu| {
                        menu.separator()
                            .action(t("Inline Assist"), Box::new(InlineAssist::default()))
                    })
                    .separator()
                    .action(
                        t("Close Terminal Tab"),
                        Box::new(CloseActiveItem {
                            save_intent: None,
                            close_pinned: true,
                        }),
                    )
            });

        window.focus(&context_menu.focus_handle(cx), cx);
        let subscription = cx.subscribe_in(
            &context_menu,
            window,
            |this, _, _: &DismissEvent, window, cx| {
                if this.context_menu.as_ref().is_some_and(|context_menu| {
                    context_menu.0.focus_handle(cx).contains_focused(window, cx)
                }) {
                    cx.focus_self(window);
                }
                this.context_menu.take();
                cx.notify();
            },
        );

        self.context_menu = Some((context_menu, position, subscription));
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = TerminalSettings::get_global(cx);
        let breadcrumb_visibility_changed = self.show_breadcrumbs != settings.toolbar.breadcrumbs;
        self.show_breadcrumbs = settings.toolbar.breadcrumbs;

        let should_blink = match settings.blinking {
            TerminalBlink::Off => false,
            TerminalBlink::On => true,
            TerminalBlink::TerminalControlled => self.blinking_terminal_enabled,
        };
        let new_cursor_shape = settings.cursor_shape;
        let old_cursor_shape = self.cursor_shape;
        if old_cursor_shape != new_cursor_shape {
            self.cursor_shape = new_cursor_shape;
            self.terminal.update(cx, |term, _| {
                term.set_cursor_shape(self.cursor_shape);
            });
        }

        self.blink_manager.update(
            cx,
            if should_blink {
                BlinkManager::enable
            } else {
                BlinkManager::disable
            },
        );

        if breadcrumb_visibility_changed {
            cx.emit(ItemEvent::UpdateBreadcrumbs);
        }
        cx.notify();
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .terminal
            .read(cx)
            .last_content
            .mode
            .contains(TermMode::ALT_SCREEN)
        {
            self.terminal.update(cx, |term, cx| {
                term.try_keystroke(
                    &Keystroke::parse("ctrl-cmd-space").unwrap(),
                    TerminalSettings::get_global(cx).option_as_meta,
                )
            });
        } else {
            window.show_character_palette();
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.select_all());
        cx.notify();
    }

    fn rerun_task(&mut self, _: &RerunTask, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .terminal
            .read(cx)
            .task()
            .map(|task| terminal_rerun_override(&task.spawned_task.id))
            .unwrap_or_default();
        window.dispatch_action(Box::new(task), cx);
    }

    fn clear(&mut self, _: &Clear, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_top = px(0.);
        self.terminal.update(cx, |term, _| term.clear());
        cx.notify();
    }

    fn reset_terminal(&mut self, _: &ResetTerminal, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, cx| term.reset_modes(cx));
        cx.notify();
    }

    fn max_scroll_top(&self, cx: &App) -> Pixels {
        let terminal = self.terminal.read(cx);

        let Some(block) = self.block_below_cursor.as_ref() else {
            return Pixels::ZERO;
        };

        let line_height = terminal.last_content().terminal_bounds.line_height;
        let viewport_lines = terminal.viewport_lines();
        let cursor = point_to_viewport(
            terminal.last_content.display_offset,
            terminal.last_content.cursor.point,
        )
        .unwrap_or_default();
        let max_scroll_top_in_lines =
            (block.height as usize).saturating_sub(viewport_lines.saturating_sub(cursor.line + 1));

        max_scroll_top_in_lines as f32 * line_height
    }

    fn scroll_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let terminal_content = self.terminal.read(cx).last_content();

        if self.block_below_cursor.is_some() && terminal_content.display_offset == 0 {
            let line_height = terminal_content.terminal_bounds.line_height;
            let y_delta = event.delta.pixel_delta(line_height).y;
            if y_delta < Pixels::ZERO || self.scroll_top > Pixels::ZERO {
                self.scroll_top = cmp::max(
                    Pixels::ZERO,
                    cmp::min(self.scroll_top - y_delta, self.max_scroll_top(cx)),
                );
                cx.notify();
                return;
            }
        }
        self.terminal.update(cx, |term, cx| {
            term.scroll_wheel(
                event,
                TerminalSettings::get_global(cx).scroll_multiplier.max(0.01),
            )
        });
    }

    fn scroll_line_up(&mut self, _: &ScrollLineUp, _: &mut Window, cx: &mut Context<Self>) {
        let terminal_content = self.terminal.read(cx).last_content();
        if self.block_below_cursor.is_some()
            && terminal_content.display_offset == 0
            && self.scroll_top > Pixels::ZERO
        {
            let line_height = terminal_content.terminal_bounds.line_height;
            self.scroll_top = cmp::max(self.scroll_top - line_height, Pixels::ZERO);
            return;
        }

        self.terminal.update(cx, |term, _| term.scroll_line_up());
        cx.notify();
    }

    fn scroll_line_down(&mut self, _: &ScrollLineDown, _: &mut Window, cx: &mut Context<Self>) {
        let terminal_content = self.terminal.read(cx).last_content();
        if self.block_below_cursor.is_some() && terminal_content.display_offset == 0 {
            let max_scroll_top = self.max_scroll_top(cx);
            if self.scroll_top < max_scroll_top {
                let line_height = terminal_content.terminal_bounds.line_height;
                self.scroll_top = cmp::min(self.scroll_top + line_height, max_scroll_top);
            }
            return;
        }

        self.terminal.update(cx, |term, _| term.scroll_line_down());
        cx.notify();
    }

    fn scroll_page_up(&mut self, _: &ScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_top == Pixels::ZERO {
            self.terminal.update(cx, |term, _| term.scroll_page_up());
        } else {
            let line_height = self
                .terminal
                .read(cx)
                .last_content
                .terminal_bounds
                .line_height();
            let visible_block_lines = (self.scroll_top / line_height) as usize;
            let viewport_lines = self.terminal.read(cx).viewport_lines();
            let visible_content_lines = viewport_lines - visible_block_lines;

            if visible_block_lines >= viewport_lines {
                self.scroll_top = ((visible_block_lines - viewport_lines) as f32) * line_height;
            } else {
                self.scroll_top = px(0.);
                self.terminal
                    .update(cx, |term, _| term.scroll_up_by(visible_content_lines));
            }
        }
        cx.notify();
    }

    fn scroll_page_down(&mut self, _: &ScrollPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.scroll_page_down());
        let terminal = self.terminal.read(cx);
        if terminal.last_content().display_offset < terminal.viewport_lines() {
            self.scroll_top = self.max_scroll_top(cx);
        }
        cx.notify();
    }

    fn scroll_to_top(&mut self, _: &ScrollToTop, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.scroll_to_top());
        cx.notify();
    }

    fn scroll_to_bottom(&mut self, _: &ScrollToBottom, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.scroll_to_bottom());
        if self.block_below_cursor.is_some() {
            self.scroll_top = self.max_scroll_top(cx);
        }
        cx.notify();
    }

    fn toggle_vi_mode(&mut self, _: &ToggleViMode, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.toggle_vi_mode());
        cx.notify();
    }

    pub fn should_show_cursor(&self, focused: bool, cx: &mut Context<Self>) -> bool {
        // Hide cursor when in embedded mode and not focused (read-only output like Agent panel)
        if let TerminalMode::Embedded { .. } = &self.mode {
            if !focused {
                return false;
            }
        }

        // For Standalone mode: always show cursor when not focused or in special modes
        if !focused
            || self
                .terminal
                .read(cx)
                .last_content
                .mode
                .contains(TermMode::ALT_SCREEN)
        {
            return true;
        }

        // When focused, check blinking settings and blink manager state
        match TerminalSettings::get_global(cx).blinking {
            TerminalBlink::Off => true,
            TerminalBlink::TerminalControlled => {
                !self.blinking_terminal_enabled || self.blink_manager.read(cx).visible()
            }
            TerminalBlink::On => self.blink_manager.read(cx).visible(),
        }
    }

    pub fn pause_cursor_blinking(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.blink_manager.update(cx, BlinkManager::pause_blinking);
    }

    pub fn terminal(&self) -> &Entity<Terminal> {
        &self.terminal
    }

    pub fn set_block_below_cursor(
        &mut self,
        block: BlockProperties,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.block_below_cursor = Some(Rc::new(block));
        self.scroll_to_bottom(&ScrollToBottom, window, cx);
        cx.notify();
    }

    pub fn clear_block_below_cursor(&mut self, cx: &mut Context<Self>) {
        self.block_below_cursor = None;
        self.scroll_top = Pixels::ZERO;
        cx.notify();
    }

    ///Attempt to paste the clipboard into the terminal
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |term, _| term.copy(None));
        cx.notify();
    }

    ///Attempt to paste the clipboard into the terminal
    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };

        match clipboard.entries().first() {
            Some(ClipboardEntry::Image(image)) if !image.bytes.is_empty() => {
                self.forward_image_paste(cx);
            }
            _ => {
                if let Some(text) = clipboard.text() {
                    self.terminal
                        .update(cx, |terminal, _cx| terminal.paste(&text));
                }
            }
        }
    }

    /// Sends the agent its own "paste image" key, so a TUI agent reads the OS
    /// clipboard itself and attaches the image the way it normally does.
    fn forward_image_paste(&self, cx: &mut Context<Self>) {
        let runs_on_windows = cfg!(windows) && self.terminal.read(cx).local_shell_kind().is_some();
        self.terminal.update(cx, |term, _| {
            term.input(image_paste_keystroke(runs_on_windows).to_vec());
        });
    }

    pub fn add_paths_to_terminal(&self, paths: &[PathBuf], window: &mut Window, cx: &mut App) {
        let text = dropped_paths_text_for_shell(paths, self.shell_kind(cx));
        window.focus(&self.focus_handle(cx), cx);
        if text.is_empty() {
            return;
        }
        self.terminal.update(cx, |terminal, _| {
            terminal.paste(&text);
        });
    }

    /// The shell reading this terminal's input: the one it runs here, or for
    /// a terminal on a remote host, the host's shell.
    fn shell_kind(&self, cx: &App) -> ShellKind {
        if let Some(shell_kind) = self.terminal.read(cx).local_shell_kind() {
            return shell_kind;
        }
        let Some(project) = self.project.upgrade() else {
            return ShellKind::system();
        };
        let project = project.read(cx);
        let Some(remote_client) = project.remote_client() else {
            return ShellKind::system();
        };
        let shell = remote_client
            .read(cx)
            .shell()
            .unwrap_or_else(util::shell::get_default_system_shell);
        ShellKind::new(&shell, project.path_style(cx).is_windows())
    }

    fn send_text(&mut self, text: &SendText, _: &mut Window, cx: &mut Context<Self>) {
        self.clear_bell(cx);
        self.blink_manager.update(cx, BlinkManager::pause_blinking);
        self.terminal.update(cx, |term, _| {
            term.input(text.0.to_string().into_bytes());
        });
    }

    fn send_keystroke(&mut self, text: &SendKeystroke, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(keystroke) = Keystroke::parse(&text.0).log_err() {
            self.clear_bell(cx);
            self.blink_manager.update(cx, BlinkManager::pause_blinking);
            self.process_keystroke(&keystroke, false, cx);
        }
    }

    fn dispatch_context(&self, cx: &App) -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults();
        dispatch_context.add("Terminal");

        if self.terminal.read(cx).vi_mode_enabled() {
            dispatch_context.add("vi_mode");
        }

        let mode = self.terminal.read(cx).last_content.mode;
        dispatch_context.set(
            "screen",
            if mode.contains(TermMode::ALT_SCREEN) {
                "alt"
            } else {
                "normal"
            },
        );

        if mode.contains(TermMode::APP_CURSOR) {
            dispatch_context.add("DECCKM");
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            dispatch_context.add("DECPAM");
        } else {
            dispatch_context.add("DECPNM");
        }
        if mode.contains(TermMode::SHOW_CURSOR) {
            dispatch_context.add("DECTCEM");
        }
        if mode.contains(TermMode::LINE_WRAP) {
            dispatch_context.add("DECAWM");
        }
        if mode.contains(TermMode::ORIGIN) {
            dispatch_context.add("DECOM");
        }
        if mode.contains(TermMode::INSERT) {
            dispatch_context.add("IRM");
        }
        //LNM is apparently the name for this. https://vt100.net/docs/vt510-rm/LNM.html
        if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            dispatch_context.add("LNM");
        }
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            dispatch_context.add("report_focus");
        }
        if mode.contains(TermMode::ALTERNATE_SCROLL) {
            dispatch_context.add("alternate_scroll");
        }
        if mode.contains(TermMode::BRACKETED_PASTE) {
            dispatch_context.add("bracketed_paste");
        }
        if mode.intersects(TermMode::MOUSE_MODE) {
            dispatch_context.add("any_mouse_reporting");
        }
        {
            let mouse_reporting = if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
                "click"
            } else if mode.contains(TermMode::MOUSE_DRAG) {
                "drag"
            } else if mode.contains(TermMode::MOUSE_MOTION) {
                "motion"
            } else {
                "off"
            };
            dispatch_context.set("mouse_reporting", mouse_reporting);
        }
        {
            let format = if mode.contains(TermMode::SGR_MOUSE) {
                "sgr"
            } else if mode.contains(TermMode::UTF8_MOUSE) {
                "utf8"
            } else {
                "normal"
            };
            dispatch_context.set("mouse_format", format);
        };

        if self.terminal.read(cx).last_content.selection.is_some() {
            dispatch_context.add("selection");
        }

        dispatch_context
    }

    fn set_terminal(
        &mut self,
        terminal: Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<TerminalView>,
    ) {
        self._terminal_subscriptions =
            subscribe_for_terminal_events(&terminal, self.workspace.clone(), window, cx);
        self.terminal = terminal;
    }

    fn render_scroll_to_bottom_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let focus_handle = self.focus_handle.clone();
        div()
            .absolute()
            .right(px(16.))
            // High enough to stack above the floating pane launcher, which sits
            // 16px into the workspace's bottom-right corner, the same corner as
            // a terminal in the bottom dock.
            .bottom(px(48.))
            // Not `occlude`: a wheel over the button should still scroll the terminal.
            .block_mouse_except_scroll()
            .rounded_full()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .shadow_md()
            .debug_selector(|| "TERMINAL_SCROLL_TO_BOTTOM".into())
            .child(
                IconButton::new("terminal-scroll-to-bottom", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .shape(ui::IconButtonShape::Square)
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action_in(
                            t("Scroll to Bottom"),
                            &ScrollToBottom,
                            &focus_handle,
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.scroll_to_bottom(&ScrollToBottom, window, cx);
                    })),
            )
    }

    fn rerun_button(task: &TaskState) -> Option<IconButton> {
        if !task.spawned_task.show_rerun {
            return None;
        }

        let task_id = task.spawned_task.id.clone();
        Some(
            IconButton::new("rerun-icon", IconName::Rerun)
                .icon_size(IconSize::Small)
                .size(ButtonSize::Compact)
                .icon_color(Color::Default)
                .shape(ui::IconButtonShape::Square)
                .tooltip(move |_window, cx| Tooltip::for_action(t("Rerun task"), &RerunTask, cx))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(terminal_rerun_override(&task_id)), cx);
                }),
        )
    }
}

fn terminal_rerun_override(task: &TaskId) -> zode_actions::Rerun {
    zode_actions::Rerun {
        task_id: Some(task.0.clone()),
        allow_concurrent_runs: Some(true),
        use_new_terminal: Some(false),
        reevaluate_context: false,
    }
}

fn subscribe_for_terminal_events(
    terminal: &Entity<Terminal>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<TerminalView>,
) -> Vec<Subscription> {
    let terminal_subscription = cx.observe(terminal, |_, _, cx| cx.notify());
    let mut previous_cwd = None;
    let terminal_events_subscription = cx.subscribe_in(
        terminal,
        window,
        move |terminal_view, terminal, event, window, cx| {
            let current_cwd = terminal.read(cx).working_directory();
            if current_cwd != previous_cwd {
                previous_cwd = current_cwd;
                terminal_view.needs_serialize = true;
            }
            // Output is what an agent starting, moving to another conversation
            // or exiting makes, and the look behind this is rate-limited.
            if matches!(
                event,
                Event::Wakeup | Event::TitleChanged | Event::BreadcrumbsChanged
            ) {
                terminal_view.watch_agent_session(cx);
            }

            match event {
                Event::Wakeup => {
                    cx.notify();
                    cx.emit(Event::Wakeup);
                    cx.emit(ItemEvent::UpdateTab);
                    cx.emit(SearchEvent::MatchesInvalidated);
                }

                Event::Bell => {
                    terminal_view.has_bell = true;
                    cx.emit(Event::Wakeup);
                }

                Event::BlinkChanged(blinking) => {
                    terminal_view.blinking_terminal_enabled = *blinking;

                    // If in terminal-controlled mode and focused, update blink manager
                    if matches!(
                        TerminalSettings::get_global(cx).blinking,
                        TerminalBlink::TerminalControlled
                    ) && terminal_view.focus_handle.is_focused(window)
                    {
                        terminal_view.blink_manager.update(cx, |manager, cx| {
                            if *blinking {
                                manager.enable(cx);
                            } else {
                                manager.disable(cx);
                            }
                        });
                    }
                }

                Event::TitleChanged => {
                    cx.emit(ItemEvent::UpdateTab);
                }

                Event::NewNavigationTarget(maybe_navigation_target) => {
                    match maybe_navigation_target
                        .as_ref()
                        .zip(terminal.read(cx).last_content.last_hovered_word.as_ref())
                    {
                        Some((MaybeNavigationTarget::Url(url), hovered_word)) => {
                            if Some(hovered_word)
                                != terminal_view
                                    .hover
                                    .as_ref()
                                    .map(|hover| &hover.hovered_word)
                            {
                                terminal_view.hover = Some(HoverTarget {
                                    tooltip: url.clone(),
                                    hovered_word: hovered_word.clone(),
                                });
                                terminal_view.hover_tooltip_update = Task::ready(());
                                cx.notify();
                            }
                        }
                        Some((MaybeNavigationTarget::PathLike(path_like_target), hovered_word)) => {
                            let path_like_target = execution_host::local_path_like_target(
                                terminal.entity_id(),
                                path_like_target,
                                cx,
                            )
                            .unwrap_or_else(|| path_like_target.clone());
                            let path_like_target = &path_like_target;
                            if Some(hovered_word)
                                != terminal_view
                                    .hover
                                    .as_ref()
                                    .map(|hover| &hover.hovered_word)
                            {
                                terminal_view.hover = None;
                                terminal_view.hover_tooltip_update = hover_path_like_target(
                                    &workspace,
                                    hovered_word.clone(),
                                    path_like_target,
                                    cx,
                                );
                                cx.notify();
                            }
                        }
                        None => {
                            terminal_view.hover = None;
                            terminal_view.hover_tooltip_update = Task::ready(());
                            cx.notify();
                        }
                    }
                }

                Event::Open(maybe_navigation_target) => match maybe_navigation_target {
                    MaybeNavigationTarget::Url(url) => {
                        if !execution_host::open_host_terminal_link(
                            terminal.entity_id(),
                            url,
                            window,
                            cx,
                        ) {
                            workspace::open_link(
                                url,
                                workspace::OpenLinkTarget::Default,
                                window,
                                cx,
                            )
                        }
                    }
                    MaybeNavigationTarget::PathLike(path_like_target) => {
                        // A terminal on another machine prints that machine's
                        // paths; the file to open is the one here.
                        let path_like_target = execution_host::local_path_like_target(
                            terminal.entity_id(),
                            path_like_target,
                            cx,
                        )
                        .unwrap_or_else(|| path_like_target.clone());
                        open_path_like_target(
                            &workspace,
                            terminal_view,
                            &path_like_target,
                            window,
                            cx,
                        )
                    }
                },
                Event::BreadcrumbsChanged => cx.emit(ItemEvent::UpdateBreadcrumbs),
                Event::CloseTerminal => cx.emit(ItemEvent::CloseItem),
                Event::SelectionsChanged => {
                    window.invalidate_character_coordinates();
                    cx.emit(SearchEvent::ActiveMatchChanged)
                }
            }
        },
    );
    vec![terminal_subscription, terminal_events_subscription]
}

fn regex_search_for_query(query: &SearchQuery) -> Option<RegexSearch> {
    let str = query.as_str();
    if query.is_regex() {
        if str == "." {
            return None;
        }
        RegexSearch::new(str).ok()
    } else {
        RegexSearch::new(&regex::escape(str)).ok()
    }
}

#[derive(Default)]
struct TerminalScrollbarSettingsWrapper;

impl ScrollbarVisibility for TerminalScrollbarSettingsWrapper {
    fn visibility(&self, cx: &App) -> scrollbars::ShowScrollbar {
        TerminalSettings::get_global(cx)
            .scrollbar
            .show
            .map(ui_scrollbar_settings_from_raw)
            .unwrap_or_else(|| EditorSettings::get_global(cx).scrollbar.show)
    }
}

impl TerminalView {
    /// Attempts to process a keystroke in the terminal. Returns true if handled.
    ///
    /// In vi mode, explicitly triggers a re-render because vi navigation (like j/k)
    /// updates the cursor locally without sending data to the shell, so there's no
    /// shell output to automatically trigger a re-render.
    fn process_keystroke(
        &mut self,
        keystroke: &Keystroke,
        repeated: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let (handled, redraw) = self.terminal.update(cx, |term, cx| {
            (
                term.try_key_press(
                    keystroke,
                    repeated,
                    TerminalSettings::get_global(cx).option_as_meta,
                ),
                // A guess of what was typed is drawn now, not when output
                // next arrives.
                term.vi_mode_enabled() || term.predicts_typing(),
            )
        });

        if handled && redraw {
            cx.notify();
        }

        handled
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_bell(cx);
        self.pause_cursor_blinking(window, cx);

        // Only a program that asked for another encoding of keys would be told
        // of one an input method, the keyboard layout or another field of this
        // view is making text of.
        let encoded = kitty_keys::is_requested(&self.terminal.read(cx).last_content.mode);
        if encoded
            && (event.prefer_character_input
                || self.ime_state.is_some()
                || !self.focus_handle.is_focused(window))
        {
            return;
        }

        if self.process_keystroke(&event.keystroke, event.is_held, cx) {
            cx.stop_propagation();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let option_as_meta = TerminalSettings::get_global(cx).option_as_meta;
        self.terminal.update(cx, |terminal, _| {
            terminal.release_key(&event.keystroke, option_as_meta)
        });
    }

    fn focus_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, _| {
            terminal.set_cursor_shape(self.cursor_shape);
            terminal.focus_in();
        });

        let should_blink = match TerminalSettings::get_global(cx).blinking {
            TerminalBlink::Off => false,
            TerminalBlink::On => true,
            TerminalBlink::TerminalControlled => self.blinking_terminal_enabled,
        };

        if should_blink {
            self.blink_manager.update(cx, BlinkManager::enable);
        }

        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn focus_out(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.blink_manager.update(cx, BlinkManager::disable);
        self.terminal.update(cx, |terminal, _| {
            terminal.focus_out();
            terminal.set_cursor_shape(CursorShape::Hollow);
        });
        cx.notify();
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // TODO: this should be moved out of render
        self.scroll_handle.update(self.terminal.read(cx));

        if let Some(new_display_offset) = self.scroll_handle.future_display_offset.take() {
            self.terminal.update(cx, |term, _| {
                let delta = new_display_offset as i32 - term.last_content.display_offset as i32;
                match delta.cmp(&0) {
                    cmp::Ordering::Greater => term.scroll_up_by(delta as usize),
                    cmp::Ordering::Less => term.scroll_down_by(-delta as usize),
                    cmp::Ordering::Equal => {}
                }
            });
        }

        let terminal_handle = self.terminal.clone();
        let terminal_view_handle = cx.entity();

        let focused = self.focus_handle.is_focused(window);

        let content_mode = self.content_mode(window, cx);
        // Not `scrolled_to_bottom()`: it defaults to false until the first sync, which
        // would flash the button on every new terminal's first frame.
        let show_scroll_to_bottom = content_mode.is_scrollable()
            && self.terminal.read(cx).last_content().display_offset > 0;

        div()
            .id("terminal-view")
            .size_full()
            .relative()
            .track_focus(&self.focus_handle(cx))
            .key_context(self.dispatch_context(cx))
            .on_action(cx.listener(TerminalView::send_text))
            .on_action(cx.listener(TerminalView::send_keystroke))
            .on_action(cx.listener(TerminalView::copy))
            .on_action(cx.listener(TerminalView::paste))
            .on_action(cx.listener(TerminalView::clear))
            .on_action(cx.listener(TerminalView::reset_terminal))
            .on_action(cx.listener(TerminalView::scroll_line_up))
            .on_action(cx.listener(TerminalView::scroll_line_down))
            .on_action(cx.listener(TerminalView::scroll_page_up))
            .on_action(cx.listener(TerminalView::scroll_page_down))
            .on_action(cx.listener(TerminalView::scroll_to_top))
            .on_action(cx.listener(TerminalView::scroll_to_bottom))
            .on_action(cx.listener(TerminalView::toggle_vi_mode))
            .on_action(cx.listener(TerminalView::show_character_palette))
            .on_action(cx.listener(TerminalView::select_all))
            .on_action(cx.listener(TerminalView::rerun_task))
            .on_action(cx.listener(TerminalView::rename_terminal))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if !this.terminal.read(cx).mouse_mode(event.modifiers.shift) {
                        let link = this
                            .terminal
                            .update(cx, |terminal, _| terminal.url_at_position(event.position));
                        if this.terminal.read(cx).last_content.selection.is_none() {
                            this.terminal.update(cx, |terminal, _| {
                                terminal.select_word_at_event_position(event);
                            });
                        };
                        this.deploy_context_menu(event.position, link, window, cx);
                        cx.notify();
                    }
                }),
            )
            .child(
                // TODO: Oddly this wrapper div is needed for TerminalElement to not steal events from the context menu
                div()
                    .id("terminal-view-container")
                    .debug_selector(|| "terminal-view-container".into())
                    .size_full()
                    .bg(terminal_theme(cx).colors().terminal_background)
                    .when(self.dimmed, |container| {
                        container.opacity(INACTIVE_PANE_OPACITY)
                    })
                    .child(
                        div()
                            .size_full()
                            .when(matches!(self.mode, TerminalMode::Standalone), |content| {
                                content
                                    .px(px(metrics::CONTENT_PADDING_X))
                                    .py(px(metrics::CONTENT_PADDING_Y))
                            })
                            .child(
                                div()
                                    .debug_selector(|| "terminal-view-content".into())
                                    .size_full()
                                    .child(
                                        TerminalElement::new(
                                            terminal_handle,
                                            terminal_view_handle,
                                            self.workspace.clone(),
                                            self.focus_handle.clone(),
                                            focused,
                                            self.should_show_cursor(focused, cx),
                                            self.block_below_cursor.clone(),
                                            self.mode.clone(),
                                        )
                                        .align_rows_to_bottom(self.align_rows_to_bottom)
                                        .agent_line_height(self.agent_line_height),
                                    ),
                            ),
                    )
                    .when(content_mode.is_scrollable(), |div| {
                        div.custom_scrollbars(
                            Scrollbars::for_settings::<TerminalScrollbarSettingsWrapper>()
                                .show_along(ScrollAxes::Vertical)
                                // Room taken only once a line had scrolled
                                // away would resize the terminal then, and
                                // Windows draws its screen again on a resize,
                                // without the pictures on it.
                                .with_stable_track_along(
                                    ScrollAxes::Vertical,
                                    terminal_theme(cx).colors().terminal_background,
                                )
                                .tracked_scroll_handle(&self.scroll_handle),
                            window,
                            cx,
                        )
                    }),
            )
            .when(show_scroll_to_bottom, |this| {
                this.child(self.render_scroll_to_bottom_button(cx))
            })
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Item for TerminalView {
    type Event = ItemEvent;

    fn tab_tooltip_content(&self, cx: &App) -> Option<TabTooltipContent> {
        Some(TabTooltipContent::Custom(Box::new(Tooltip::element({
            let terminal = self.terminal().read(cx);
            let title = terminal.title(false);
            let pid = terminal.pid_getter()?.fallback_pid();

            move |_, _| {
                v_flex()
                    .gap_1()
                    .child(Label::new(title.clone()))
                    .child(h_flex().flex_grow().child(Divider::horizontal()))
                    .child(
                        Label::new(tr!("Process ID (PID): {pid}", pid))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
                    .into_any_element()
            }
        }))))
    }

    fn tab_content(&self, params: TabContentParams, _window: &Window, cx: &App) -> AnyElement {
        let terminal = self.terminal().read(cx);
        let title = self
            .custom_title
            .as_ref()
            .filter(|title| !title.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| terminal.title(true));

        let (icon, icon_color, rerun_button) = match terminal.task() {
            Some(terminal_task) => match &terminal_task.status {
                TaskStatus::Running => (
                    IconName::PlayFilled,
                    Color::Disabled,
                    TerminalView::rerun_button(terminal_task),
                ),
                TaskStatus::Unknown => (
                    IconName::Warning,
                    Color::Warning,
                    TerminalView::rerun_button(terminal_task),
                ),
                TaskStatus::Completed { success } => {
                    let rerun_button = TerminalView::rerun_button(terminal_task);

                    if *success {
                        (IconName::Check, Color::Success, rerun_button)
                    } else {
                        (IconName::XCircle, Color::Error, rerun_button)
                    }
                }
            },
            // Muted grey would vanish on the open tab's orange fill; a task's
            // status colours keep their meaning there.
            None => (
                IconName::Terminal,
                if params.filled {
                    Color::OnBrand
                } else {
                    Color::Muted
                },
                None,
            ),
        };

        let self_handle = self.self_handle.clone();
        h_flex()
            .gap_1()
            .group("term-tab-icon")
            .when(!params.selected, |this| {
                this.track_focus(&self.focus_handle)
            })
            .on_action(move |action: &RenameTerminal, window, cx| {
                self_handle
                    .update(cx, |this, cx| this.rename_terminal(action, window, cx))
                    .ok();
            })
            .child(
                h_flex()
                    .group("term-tab-icon")
                    .child(
                        div()
                            .when(rerun_button.is_some(), |this| {
                                this.hover(|style| style.invisible().w_0())
                            })
                            .child(Icon::new(icon).color(icon_color)),
                    )
                    .when_some(rerun_button, |this, rerun_button| {
                        this.child(
                            div()
                                .absolute()
                                .visible_on_hover("term-tab-icon")
                                .child(rerun_button),
                        )
                    }),
            )
            .child(
                // `min_w_0` and `truncate` so a long title shrinks to the width the pane
                // gives a tab label and ends in `…`, instead of holding its full width.
                div()
                    .relative()
                    .min_w_0()
                    .child(
                        Label::new(title)
                            .color(params.text_color())
                            .truncate()
                            .when(self.is_renaming(), |this| this.alpha(0.)),
                    )
                    .when_some(self.rename_editor.clone(), |this, editor| {
                        let self_handle = self.self_handle.clone();
                        let self_handle_cancel = self.self_handle.clone();
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .child(editor)
                                .on_action(move |_: &menu::Confirm, window, cx| {
                                    self_handle
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(true, window, cx)
                                        })
                                        .ok();
                                })
                                .on_action(move |_: &menu::Cancel, window, cx| {
                                    self_handle_cancel
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(false, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    }),
            )
            .into_any()
    }

    fn tab_content_text(&self, detail: usize, cx: &App) -> SharedString {
        if let Some(custom_title) = self.custom_title.as_ref().filter(|l| !l.trim().is_empty()) {
            return custom_title.clone().into();
        }
        let terminal = self.terminal().read(cx);
        terminal.title(detail == 0).into()
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        None
    }

    fn handle_drop(
        &self,
        active_pane: &Pane,
        dropped: &dyn Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(project) = self.project.upgrade() else {
            return false;
        };

        if let Some(paths) = dropped.downcast_ref::<ExternalPaths>() {
            let is_local = project.read(cx).is_local();
            if is_local {
                self.add_paths_to_terminal(paths.paths(), window, cx);
                return true;
            }

            return false;
        } else if let Some(tab) = dropped.downcast_ref::<DraggedTab>() {
            let Some(self_handle) = self.self_handle.upgrade() else {
                return false;
            };

            let Some(workspace) = self.workspace.upgrade() else {
                return false;
            };

            let Some(this_pane) = workspace.read(cx).pane_for(&self_handle) else {
                return false;
            };

            let item = if tab.pane == this_pane {
                active_pane.item_for_index(tab.ix)
            } else {
                tab.pane.read(cx).item_for_index(tab.ix)
            };

            let Some(item) = item else {
                return false;
            };

            if item.downcast::<TerminalView>().is_some() {
                let Some(split_direction) = active_pane.drag_split_direction() else {
                    return false;
                };

                let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
                    return false;
                };

                if !terminal_panel.read(cx).center.panes().contains(&&this_pane) {
                    return false;
                }

                let source = tab.pane.clone();
                let item_id_to_move = item.item_id();
                let is_zoomed = {
                    let terminal_panel = terminal_panel.read(cx);
                    if terminal_panel.active_pane == this_pane {
                        active_pane.is_zoomed()
                    } else {
                        terminal_panel.active_pane.read(cx).is_zoomed()
                    }
                };

                let workspace = workspace.downgrade();
                let terminal_panel = terminal_panel.downgrade();
                // Defer the split operation to avoid re-entrancy panic.
                // The pane may be the one currently being updated, so we cannot
                // call mark_positions (via split) synchronously.
                window
                    .spawn(cx, async move |cx| {
                        cx.update(|window, cx| {
                            let Ok(new_pane) = terminal_panel.update(cx, |terminal_panel, cx| {
                                let new_pane = terminal_panel::new_terminal_pane(
                                    workspace, project, is_zoomed, window, cx,
                                );
                                terminal_panel.apply_tab_bar_buttons(&new_pane, cx);
                                terminal_panel.center.split(
                                    &this_pane,
                                    &new_pane,
                                    split_direction,
                                    cx,
                                );
                                anyhow::Ok(new_pane)
                            }) else {
                                return;
                            };

                            let Some(new_pane) = new_pane.log_err() else {
                                return;
                            };

                            workspace::move_item(
                                &source,
                                &new_pane,
                                item_id_to_move,
                                new_pane.read(cx).active_item_index(),
                                true,
                                window,
                                cx,
                            );
                        })
                        .ok();
                    })
                    .detach();

                return true;
            } else {
                if let Some(project_path) = item.project_path(cx)
                    && let Some(path) = project.read(cx).absolute_path(&project_path, cx)
                {
                    self.add_paths_to_terminal(&[path], window, cx);
                    return true;
                }
            }

            return false;
        } else if let Some(paths) = dropped_entry_paths(dropped, project.read(cx), cx) {
            if !paths.is_empty() {
                self.add_paths_to_terminal(&paths, window, cx);
            }

            return true;
        }

        false
    }

    fn tab_extra_context_menu_actions(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(SharedString, Box<dyn gpui::Action>)> {
        let terminal = self.terminal.read(cx);
        if terminal.task().is_none() {
            vec![(t("Rename").into(), Box::new(RenameTerminal))]
        } else {
            Vec::new()
        }
    }

    fn buffer_kind(&self, _: &App) -> workspace::item::ItemBufferKind {
        workspace::item::ItemBufferKind::Singleton
    }

    fn can_split(&self) -> bool {
        true
    }

    fn clone_on_split(
        &self,
        workspace_id: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        let Ok(terminal) = self.project.update(cx, |project, cx| {
            let cwd = project
                .active_project_directory(cx)
                .map(|it| it.to_path_buf());
            project.clone_terminal(self.terminal(), cx, cwd)
        }) else {
            return Task::ready(None);
        };
        cx.spawn_in(window, async move |this, cx| {
            let terminal = terminal.await.log_err()?;
            this.update_in(cx, |this, window, cx| {
                cx.new(|cx| {
                    TerminalView::new(
                        terminal,
                        this.workspace.clone(),
                        workspace_id,
                        this.project.clone(),
                        window,
                        cx,
                    )
                })
            })
            .ok()
        })
    }

    fn is_dirty(&self, cx: &App) -> bool {
        match self.terminal.read(cx).task() {
            Some(task) => task.status == TaskStatus::Running,
            None => self.has_bell(),
        }
    }

    fn has_conflict(&self, _cx: &App) -> bool {
        false
    }

    fn can_save_as(&self, _cx: &App) -> bool {
        false
    }

    fn as_searchable(
        &self,
        handle: &Entity<Self>,
        _: &App,
    ) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(handle.clone()))
    }

    fn breadcrumb_location(&self, cx: &App) -> ToolbarItemLocation {
        if self.show_breadcrumbs && !self.terminal().read(cx).breadcrumb_text.trim().is_empty() {
            ToolbarItemLocation::PrimaryLeft
        } else {
            ToolbarItemLocation::Hidden
        }
    }

    fn breadcrumbs(&self, cx: &App) -> Option<(Vec<HighlightedText>, Option<Font>)> {
        Some((
            vec![HighlightedText {
                text: self.terminal().read(cx).breadcrumb_text.clone().into(),
                highlights: vec![],
            }],
            None,
        ))
    }

    fn on_removed(&self, _: &mut Context<Self>) {
        self.closed_by_user.set(true);
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.closed_by_user.set(false);
        if self.terminal().read(cx).task().is_none() {
            if let Some((new_id, old_id)) = workspace.database_id().zip(self.workspace_id) {
                log::debug!(
                    "Updating workspace id for the terminal, old: {old_id:?}, new: {new_id:?}",
                );
                let db = TerminalDb::global(cx);
                let entity_id = cx.entity_id().as_u64();
                cx.background_spawn(async move {
                    db.update_workspace_id(new_id, old_id, entity_id).await
                })
                .detach();
            }
            self.workspace_id = workspace.database_id();
        }
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }
}

impl SerializableItem for TerminalView {
    fn serialized_item_kind() -> &'static str {
        "Terminal"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<workspace::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let db = TerminalDb::global(cx);
        delete_unloaded_items(alive_items, workspace_id, "terminals", &db, cx)
    }

    fn serialize(
        &mut self,
        _workspace: &mut Workspace,
        item_id: workspace::ItemId,
        closing: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<()>>> {
        let terminal = self.terminal().read(cx);
        if terminal.task().is_some() {
            return None;
        }

        let kept_terminal = terminal.kept_id().map(str::to_string);
        // One that goes on is nothing to be asked about when Zode is quit, and
        // storing it is what says so.
        if !self.needs_serialize && !(closing && kept_terminal.is_some()) {
            return None;
        }

        let workspace_id = self.workspace_id?;
        let cwd = terminal.working_directory();
        let custom_title = self.custom_title.clone();
        let agent_session = self.agent_session.current.clone();
        self.needs_serialize = false;

        let db = TerminalDb::global(cx);
        Some(cx.background_spawn(async move {
            if let Some(cwd) = cwd {
                db.save_working_directory(item_id, workspace_id, cwd)
                    .await?;
            }
            db.save_custom_title(item_id, workspace_id, custom_title)
                .await?;
            db.save_agent_session(item_id, workspace_id, agent_session)
                .await?;
            db.save_kept_terminal(item_id, workspace_id, kept_terminal)
                .await?;
            Ok(())
        }))
    }

    fn should_serialize(&self, _: &Self::Event) -> bool {
        self.needs_serialize
    }

    fn deserialize(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: workspace::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        window.spawn(cx, async move |cx| {
            let (cwd, custom_title, mut agent_session, kept_terminal) = cx
                .update(|_window, cx| {
                    let db = TerminalDb::global(cx);
                    let from_db = db
                        .get_working_directory(item_id, workspace_id)
                        .log_err()
                        .flatten();
                    let cwd = if from_db
                        .as_ref()
                        .is_some_and(|from_db| !from_db.as_os_str().is_empty())
                    {
                        from_db
                    } else {
                        workspace
                            .upgrade()
                            .and_then(|workspace| default_working_directory(workspace.read(cx), cx))
                    };
                    let custom_title = db
                        .get_custom_title(item_id, workspace_id)
                        .log_err()
                        .flatten()
                        .filter(|title| !title.trim().is_empty());
                    // An agent's session lives on this machine, and so does
                    // the CLI that would resume it.
                    let agent_session = project
                        .read(cx)
                        .is_local()
                        .then(|| db.get_agent_session(item_id, workspace_id).log_err())
                        .flatten()
                        .flatten();
                    let kept_terminal = db
                        .get_kept_terminal(item_id, workspace_id)
                        .log_err()
                        .flatten();
                    (cwd, custom_title, agent_session, kept_terminal)
                })
                .ok()
                .unwrap_or_default();

            let had_session = agent_session.is_some();
            let mut line = None;
            if let Some(id) = kept_terminal {
                match kept_terminals::restore(id, &project, cx).await {
                    Restored::Running(terminal) => {
                        return cx.update(|window, cx| {
                            cx.new(|cx| {
                                let mut view = TerminalView::new(
                                    terminal,
                                    workspace,
                                    Some(workspace_id),
                                    project.downgrade(),
                                    window,
                                    cx,
                                );
                                view.custom_title = custom_title;
                                view.agent_session.found_running(agent_session);
                                view
                            })
                        });
                    }
                    Restored::Ended(said) => line = Some(said.to_string()),
                    Restored::Elsewhere(said) => {
                        line = Some(said.to_string());
                        // Its agent may be running there, and two of them would
                        // write one session.
                        agent_session = None;
                    }
                }
            }

            let resume = match agent_session {
                Some(session) => {
                    cx.background_spawn(async move {
                        let provider = ClaudeProvider::new(ClaudeProvider::default_root());
                        agent_resume::resume_command(&session, &provider)
                    })
                    .await
                }
                None => None,
            };
            // The agent goes back to the folder its session started in, which
            // is where its CLI looks for it; a tab not resuming one keeps the
            // folder its shell was in.
            let cwd = resume
                .as_ref()
                .map(|resume| resume.command.cwd.clone())
                .or(cwd);

            let terminal = project
                .update(cx, |project, cx| {
                    project.create_tab_terminal_saying(cwd, line, cx)
                })
                .await?;
            if let Some(resume) = &resume {
                // Typed into the shell rather than run in its place, so leaving
                // the agent leaves the shell, as it did before the restart.
                let line = format!("{}\r", resume.command.to_shell_string());
                terminal.update(cx, |terminal, _| terminal.input(line.into_bytes()));
            }
            cx.update(|window, cx| {
                cx.new(|cx| {
                    let mut view = TerminalView::new(
                        terminal,
                        workspace,
                        Some(workspace_id),
                        project.downgrade(),
                        window,
                        cx,
                    );
                    if custom_title.is_some() {
                        view.custom_title = custom_title;
                    }
                    // Held only when a resume was typed: until the agent is
                    // seen running and then leaving, a restart before it has
                    // started must not forget it. A session that could not be
                    // resumed is dropped, or every restart would try it again.
                    view.needs_serialize |= had_session && resume.is_none();
                    view.agent_session.current = resume.map(|resume| resume.session);
                    view
                })
            })
        })
    }
}

impl SearchableItem for TerminalView {
    type Match = RangeInclusive<AlacPoint>;

    fn supported_options(&self) -> SearchOptions {
        SearchOptions {
            case: false,
            word: false,
            regex: true,
            replacement: false,
            selection: false,
            select_all: false,
            find_in_results: false,
        }
    }

    /// Clear stored matches
    fn clear_matches(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.terminal().update(cx, |term, _| term.matches.clear())
    }

    /// Store matches returned from find_matches somewhere for rendering
    fn update_matches(
        &mut self,
        matches: &[Self::Match],
        _active_match_index: Option<usize>,
        _token: SearchToken,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal()
            .update(cx, |term, _| term.matches = matches.to_vec())
    }

    /// Returns the selection content to pre-load into this search
    fn query_suggestion(
        &mut self,
        _ignore_settings: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        self.terminal()
            .read(cx)
            .last_content
            .selection_text
            .clone()
            .unwrap_or_default()
    }

    /// Focus match at given index into the Vec of matches
    fn activate_match(
        &mut self,
        index: usize,
        _: &[Self::Match],
        _token: SearchToken,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal()
            .update(cx, |term, _| term.activate_match(index));
        cx.notify();
    }

    /// Add selections for all matches given.
    fn select_matches(
        &mut self,
        matches: &[Self::Match],
        _token: SearchToken,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal()
            .update(cx, |term, _| term.select_matches(matches));
        cx.notify();
    }

    /// Get all of the matches for this query, should be done on the background
    fn find_matches(
        &mut self,
        query: Arc<SearchQuery>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Vec<Self::Match>> {
        if let Some(s) = regex_search_for_query(&query) {
            self.terminal()
                .update(cx, |term, cx| term.find_matches(s, cx))
        } else {
            Task::ready(vec![])
        }
    }

    /// Reports back to the search toolbar what the active match should be (the selection)
    fn active_match_index(
        &mut self,
        direction: Direction,
        matches: &[Self::Match],
        _token: SearchToken,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        // Selection head might have a value if there's a selection that isn't
        // associated with a match. Therefore, if there are no matches, we should
        // report None, no matter the state of the terminal

        if !matches.is_empty() {
            if let Some(selection_head) = self.terminal().read(cx).selection_head {
                // If selection head is contained in a match. Return that match
                match direction {
                    Direction::Prev => {
                        // If no selection before selection head, return the first match
                        Some(
                            matches
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, search_match)| {
                                    search_match.contains(&selection_head)
                                        || search_match.start() < &selection_head
                                })
                                .map(|(ix, _)| ix)
                                .unwrap_or(0),
                        )
                    }
                    Direction::Next => {
                        // If no selection after selection head, return the last match
                        Some(
                            matches
                                .iter()
                                .enumerate()
                                .find(|(_, search_match)| {
                                    search_match.contains(&selection_head)
                                        || search_match.start() > &selection_head
                                })
                                .map(|(ix, _)| ix)
                                .unwrap_or(matches.len().saturating_sub(1)),
                        )
                    }
                }
            } else {
                // Matches found but no active selection, return the first last one (closest to cursor)
                Some(matches.len().saturating_sub(1))
            }
        } else {
            None
        }
    }
    fn replace(
        &mut self,
        _: &Self::Match,
        _: &SearchQuery,
        _token: SearchToken,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) {
        // Replacement is not supported in terminal view, so this is a no-op.
    }
}

/// Gets the working directory for the given workspace, respecting the user's settings.
/// Falls back to the local home directory only for local workspaces.
pub(crate) fn default_working_directory(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let should_fallback_to_local_home = workspace.project().read(cx).is_local();
    let directory = match &TerminalSettings::get_global(cx).working_directory {
        WorkingDirectory::CurrentFileDirectory => workspace
            .project()
            .read(cx)
            .active_entry_directory(cx)
            .or_else(|| current_project_directory(workspace, cx)),
        WorkingDirectory::CurrentProjectDirectory => current_project_directory(workspace, cx),
        WorkingDirectory::FirstProjectDirectory => first_project_directory(workspace, cx),
        WorkingDirectory::AlwaysHome => None,
        WorkingDirectory::Always { directory } => shellexpand::full(directory)
            .ok()
            .map(|dir| Path::new(&dir.to_string()).to_path_buf())
            .filter(|dir| dir.is_dir()),
    };

    if should_fallback_to_local_home {
        directory.or_else(dirs::home_dir)
    } else {
        directory
    }
}

fn current_project_directory(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    workspace
        .project()
        .read(cx)
        .active_project_directory(cx)
        .as_deref()
        .map(Path::to_path_buf)
        .or_else(|| first_project_directory(workspace, cx))
}

///Gets the first project's home directory, or the home directory
fn first_project_directory(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let worktree = workspace.worktrees(cx).next()?.read(cx);
    let worktree_path = worktree.abs_path();
    if worktree.root_entry()?.is_dir() {
        Some(worktree_path.to_path_buf())
    } else {
        // If worktree is a file, return its parent directory
        worktree_path.parent().map(|p| p.to_path_buf())
    }
}

/// The key a TUI agent reads as "paste the clipboard image". On Windows,
/// where terminals keep Ctrl+V for pasting text, Claude Code and Codex bind it
/// to Alt+V (ESC v); everywhere else it is Ctrl+V.
fn image_paste_keystroke(runs_on_windows: bool) -> &'static [u8] {
    if runs_on_windows { b"\x1bv" } else { b"\x16" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, TestAppContext, UpdateGlobal, point, size};
    use project::{Entry, Project, ProjectPath, Worktree};
    use remote::RemoteClient;
    use std::path::{Path, PathBuf};
    use util::paths::PathStyle;
    use util::rel_path::RelPath;
    use workspace::item::test::{TestItem, TestProjectItem};
    use workspace::{AppState, MultiWorkspace, SelectedEntry};

    #[test]
    fn an_agent_on_windows_is_asked_for_the_image_with_alt_v() {
        assert_eq!(image_paste_keystroke(true), b"\x1bv");
    }

    #[test]
    fn an_agent_elsewhere_is_asked_for_the_image_with_ctrl_v() {
        assert_eq!(image_paste_keystroke(false), b"\x16");
    }

    /// The paths in these tests hold nothing a shell treats specially, so they
    /// are typed as they are.
    fn expected_drop_text(paths: &[PathBuf]) -> String {
        let mut text = String::new();
        for path in paths {
            text.push(' ');
            text.push_str(&path.to_string_lossy());
        }
        text.push(' ');
        text
    }

    fn assert_drop_writes_to_terminal(
        pane: &Entity<Pane>,
        terminal_view_index: usize,
        terminal: &Entity<Terminal>,
        dropped: &dyn Any,
        expected_text: &str,
        window: &mut Window,
        cx: &mut Context<MultiWorkspace>,
    ) {
        let _ = terminal.update(cx, |terminal, _| terminal.take_input_log());

        let handled = pane.update(cx, |pane, cx| {
            pane.item_for_index(terminal_view_index)
                .unwrap()
                .handle_drop(pane, dropped, window, cx)
        });
        assert!(handled, "handle_drop should return true for {:?}", dropped);

        let mut input_log = terminal.update(cx, |terminal, _| terminal.take_input_log());
        assert_eq!(input_log.len(), 1, "expected exactly one write to terminal");
        let written =
            String::from_utf8(input_log.remove(0)).expect("terminal write should be valid UTF-8");
        assert_eq!(written, expected_text);
    }

    // Working directory calculation tests

    // No Worktrees in project -> home_dir()
    #[gpui::test]
    async fn no_worktree(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;
        cx.read(|cx| {
            let workspace = workspace.read(cx);
            let active_entry = project.read(cx).active_entry();

            //Make sure environment is as expected
            assert!(active_entry.is_none());
            assert!(workspace.worktrees(cx).next().is_none());

            let res = default_working_directory(workspace, cx);
            assert_eq!(res, dirs::home_dir());
            let res = first_project_directory(workspace, cx);
            assert_eq!(res, None);
        });
    }

    #[gpui::test]
    async fn remote_no_worktree_uses_remote_shell_default_cwd(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_project, workspace) = init_remote_test(cx, server_cx).await;

        cx.read(|cx| {
            let workspace = workspace.read(cx);

            assert!(workspace.project().read(cx).is_remote());
            assert!(workspace.worktrees(cx).next().is_none());
            assert_eq!(default_working_directory(workspace, cx), None);
        });
    }

    // No active entry, but a worktree, worktree is a file -> parent directory
    #[gpui::test]
    async fn no_active_entry_worktree_is_file(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;

        create_file_wt(project.clone(), "/root.txt", cx).await;
        cx.read(|cx| {
            let workspace = workspace.read(cx);
            let active_entry = project.read(cx).active_entry();

            //Make sure environment is as expected
            assert!(active_entry.is_none());
            assert!(workspace.worktrees(cx).next().is_some());

            let res = default_working_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/").to_path_buf()));
            let res = first_project_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/").to_path_buf()));
        });
    }

    // No active entry, but a worktree, worktree is a folder -> worktree_folder
    #[gpui::test]
    async fn no_active_entry_worktree_is_dir(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;

        let (_wt, _entry) = create_folder_wt(project.clone(), "/root/", cx).await;
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            let active_entry = project.read(cx).active_entry();

            assert!(active_entry.is_none());
            assert!(workspace.worktrees(cx).next().is_some());

            let res = default_working_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root/").to_path_buf()));
            let res = first_project_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root/").to_path_buf()));
        });
    }

    // Active entry with a work tree, worktree is a file -> worktree_folder()
    #[gpui::test]
    async fn active_entry_worktree_is_file(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;

        let (_wt, _entry) = create_folder_wt(project.clone(), "/root1/", cx).await;
        let (wt2, entry2) = create_file_wt(project.clone(), "/root2.txt", cx).await;
        insert_active_entry_for(wt2, entry2, project.clone(), cx);

        cx.update(|cx| {
            let workspace = workspace.read(cx);
            let active_entry = project.read(cx).active_entry();

            assert!(active_entry.is_some());

            let res = default_working_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root1/").to_path_buf()));
            let res = first_project_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root1/").to_path_buf()));
        });
    }

    // Active entry, with a worktree, worktree is a folder -> worktree_folder
    #[gpui::test]
    async fn active_entry_worktree_is_dir(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;

        let (_wt, _entry) = create_folder_wt(project.clone(), "/root1/", cx).await;
        let (wt2, entry2) = create_folder_wt(project.clone(), "/root2/", cx).await;
        insert_active_entry_for(wt2, entry2, project.clone(), cx);

        cx.update(|cx| {
            let workspace = workspace.read(cx);
            let active_entry = project.read(cx).active_entry();

            assert!(active_entry.is_some());

            let res = default_working_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root2/").to_path_buf()));
            let res = first_project_directory(workspace, cx);
            assert_eq!(res, Some(Path::new("/root1/").to_path_buf()));
        });
    }

    // active_entry_directory: No active entry -> returns None (used by CurrentFileDirectory)
    #[gpui::test]
    async fn active_entry_directory_no_active_entry(cx: &mut TestAppContext) {
        let (project, _workspace) = init_test(cx).await;

        let (_wt, _entry) = create_folder_wt(project.clone(), "/root/", cx).await;

        cx.update(|cx| {
            assert!(project.read(cx).active_entry().is_none());

            let res = project.read(cx).active_entry_directory(cx);
            assert_eq!(res, None);
        });
    }

    // active_entry_directory: Active entry is file -> returns parent directory (used by CurrentFileDirectory)
    #[gpui::test]
    async fn active_entry_directory_active_file(cx: &mut TestAppContext) {
        let (project, _workspace) = init_test(cx).await;

        let (wt, _entry) = create_folder_wt(project.clone(), "/root/", cx).await;
        let entry = create_file_in_worktree(wt.clone(), "src/main.rs", cx).await;
        insert_active_entry_for(wt, entry, project.clone(), cx);

        cx.update(|cx| {
            let res = project.read(cx).active_entry_directory(cx);
            assert_eq!(res, Some(Path::new("/root/src").to_path_buf()));
        });
    }

    // active_entry_directory: Active entry is directory -> returns that directory (used by CurrentFileDirectory)
    #[gpui::test]
    async fn active_entry_directory_active_dir(cx: &mut TestAppContext) {
        let (project, _workspace) = init_test(cx).await;

        let (wt, entry) = create_folder_wt(project.clone(), "/root/", cx).await;
        insert_active_entry_for(wt, entry, project.clone(), cx);

        cx.update(|cx| {
            let res = project.read(cx).active_entry_directory(cx);
            assert_eq!(res, Some(Path::new("/root/").to_path_buf()));
        });
    }

    /// Creates a worktree with 1 file: /root.txt
    #[gpui::test]
    async fn the_right_click_menu_offers_a_terminal_on_each_paired_zode(cx: &mut TestAppContext) {
        let (project, workspace, window_handle) = init_test_with_window(cx).await;
        cx.update(|cx| {
            crate::terminal_panel::tests::set_relay_hosts(
                vec![crate::terminal_panel::tests::relay_host("studio", true)],
                cx,
            )
        });
        let terminal_view = window_handle
            .update(cx, |_, window, cx| {
                let terminal = cx.new(|cx| {
                    terminal::TerminalBuilder::new_display_only(
                        CursorShape::default(),
                        terminal::terminal_settings::AlternateScroll::On,
                        None,
                        0,
                        cx.background_executor(),
                        PathStyle::local(),
                    )
                    .unwrap()
                    .subscribe(cx)
                });
                let terminal_view = cx.new(|cx| {
                    TerminalView::new(
                        terminal,
                        workspace.downgrade(),
                        None,
                        project.downgrade(),
                        window,
                        cx,
                    )
                });
                terminal_view.update(cx, |view, cx| {
                    view.deploy_context_menu(point(px(0.), px(0.)), None, window, cx)
                });
                terminal_view
            })
            .unwrap();
        cx.run_until_parked();

        let labels = terminal_view.read_with(cx, |view, cx| {
            view.context_menu
                .as_ref()
                .map(|(menu, _, _)| menu.read(cx).entry_labels())
                .unwrap_or_default()
        });
        assert!(
            labels.iter().any(|label| label == "New Terminal on studio"),
            "the paired Zode is offered in {labels:?}"
        );
    }

    #[gpui::test]
    async fn keys_held_and_let_go_reach_a_program_that_asked_to_hear_of_them(
        cx: &mut TestAppContext,
    ) {
        let (project, workspace) = init_test(cx).await;
        let (commands, mut sent) = futures::channel::mpsc::unbounded();
        let (terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_remote_backed(
                    commands,
                    Default::default(),
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            let focus_handle = terminal_view.focus_handle(cx);
            window.focus(&focus_handle, cx);
        });
        let terminal = terminal_view.read_with(cx, |view, _| view.terminal().clone());
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[>3u", cx)
        });
        cx.run_until_parked();

        let mut received = move || {
            std::iter::from_fn(|| sent.try_recv().ok())
                .filter_map(|command| match command {
                    terminal::RemoteTerminalCommand::Input(bytes) => {
                        Some(String::from_utf8_lossy(&bytes).into_owned())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        received();
        let down = |keys: &str, is_held: bool, prefer_character_input: bool| KeyDownEvent {
            keystroke: Keystroke::parse(keys).unwrap(),
            is_held,
            prefer_character_input,
        };
        cx.simulate_event(down("ctrl-c", false, false));
        cx.simulate_event(down("ctrl-c", true, false));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: Keystroke::parse("ctrl-c").unwrap(),
        });
        assert_eq!(received(), ["\x1b[99;5u", "\x1b[99;5:2u", "\x1b[99;5:3u"]);

        // AltGr, and the like: the layout makes a character of it.
        cx.simulate_event(down("ctrl-alt-q", false, true));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: Keystroke::parse("ctrl-alt-q").unwrap(),
        });
        assert_eq!(received(), Vec::<String>::new());

        cx.dispatch_action(terminal::ResetTerminal);
        cx.run_until_parked();
        cx.simulate_event(down("ctrl-c", false, false));
        assert_eq!(received(), ["\x03"], "reset took the request back");
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[>3u", cx)
        });
        cx.run_until_parked();

        // While an input method composes, its keys are its own.
        terminal_view.update(cx, |view, cx| view.set_marked_text("に".to_string(), cx));
        cx.simulate_event(down("escape", false, false));
        assert_eq!(received(), Vec::<String>::new());
    }

    pub async fn init_test(cx: &mut TestAppContext) -> (Entity<Project>, Entity<Workspace>) {
        let (project, workspace, _) = init_test_with_window(cx).await;
        (project, workspace)
    }

    /// Creates a worktree with 1 file /root.txt and returns the project, workspace, and window handle.
    async fn init_test_with_window(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Project>,
        Entity<Workspace>,
        gpui::WindowHandle<MultiWorkspace>,
    ) {
        let params = cx.update(AppState::test);
        cx.update(|cx| {
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });

        let project = Project::test(params.fs.clone(), [], cx).await;
        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window_handle
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();

        (project, workspace, window_handle)
    }

    async fn init_remote_test(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Workspace>) {
        cx.update(|cx| {
            release_channel::init(semver::Version::new(0, 0, 0), cx);
        });
        server_cx.update(|cx| {
            release_channel::init(semver::Version::new(0, 0, 0), cx);
        });

        let params = cx.update(AppState::test);
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let ping_handler = server_cx.new(|_| ());
        server_session.add_request_handler::<rpc::proto::Ping, _, _, _>(
            ping_handler.downgrade(),
            |_entity, _envelope, _cx| async { Ok(rpc::proto::Ack {}) },
        );
        drop(connect_guard);

        let remote_client = RemoteClient::connect_mock(opts, cx).await;
        let project = cx.update(|cx| {
            Project::remote(
                remote_client,
                params.client.clone(),
                params.node_runtime.clone(),
                params.user_store.clone(),
                params.languages.clone(),
                params.fs.clone(),
                false,
                cx,
            )
        });

        let window_handle = cx.add_window({
            let params = params.clone();
            let project_for_workspace = project.clone();
            move |window, cx| {
                window.activate_window();
                let workspace = cx.new(|cx| {
                    Workspace::new(
                        None,
                        project_for_workspace.clone(),
                        params.clone(),
                        window,
                        cx,
                    )
                });
                MultiWorkspace::new(workspace, window, cx)
            }
        });
        let workspace = window_handle
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();

        (project, workspace)
    }

    /// Creates a file in the given worktree and returns its entry.
    async fn create_file_in_worktree(
        worktree: Entity<Worktree>,
        relative_path: impl AsRef<Path>,
        cx: &mut TestAppContext,
    ) -> Entry {
        cx.update(|cx| {
            worktree.update(cx, |worktree, cx| {
                worktree.create_entry(
                    RelPath::new(relative_path.as_ref(), PathStyle::local())
                        .unwrap()
                        .as_ref()
                        .into(),
                    false,
                    None,
                    cx,
                )
            })
        })
        .await
        .unwrap()
        .into_included()
        .unwrap()
    }

    /// Creates a worktree with 1 folder: /root{suffix}/
    async fn create_folder_wt(
        project: Entity<Project>,
        path: impl AsRef<Path>,
        cx: &mut TestAppContext,
    ) -> (Entity<Worktree>, Entry) {
        create_wt(project, true, path, cx).await
    }

    /// Creates a worktree with 1 file: /root{suffix}.txt
    async fn create_file_wt(
        project: Entity<Project>,
        path: impl AsRef<Path>,
        cx: &mut TestAppContext,
    ) -> (Entity<Worktree>, Entry) {
        create_wt(project, false, path, cx).await
    }

    async fn create_wt(
        project: Entity<Project>,
        is_dir: bool,
        path: impl AsRef<Path>,
        cx: &mut TestAppContext,
    ) -> (Entity<Worktree>, Entry) {
        let (wt, _) = project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(path, true, cx)
            })
            .await
            .unwrap();

        let entry = cx
            .update(|cx| {
                wt.update(cx, |wt, cx| {
                    wt.create_entry(RelPath::empty().into(), is_dir, None, cx)
                })
            })
            .await
            .unwrap()
            .into_included()
            .unwrap();

        (wt, entry)
    }

    pub fn insert_active_entry_for(
        wt: Entity<Worktree>,
        entry: Entry,
        project: Entity<Project>,
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let p = ProjectPath {
                worktree_id: wt.read(cx).id(),
                path: entry.path,
            };
            project.update(cx, |project, cx| project.set_active_path(Some(p), cx));
        });
    }

    // Terminal drag/drop test

    #[cfg(unix)]
    const HOSTILE_FILE_NAMES: &[&str] = &[
        "$(printf injected).txt",
        "`printf injected`.txt",
        "it's here.txt",
        "a b\"c.txt",
        "back\\slash\\",
        "${HOME}~#*?[x]{a,b}!^%;&|<>.txt",
        "ünïcode ✓.txt",
        "-leading-dash",
    ];

    /// Each word a shell reads back from `text`, as `printf` prints it.
    #[cfg(unix)]
    #[allow(
        clippy::disallowed_methods,
        reason = "a plain unit test, with no executor for the shell to block"
    )]
    fn words_a_shell_reads(shell: &str, text: &str) -> Option<Vec<String>> {
        let output = std::process::Command::new(shell)
            .arg("-c")
            .arg(format!("printf '%s\\0'{text}"))
            .output()
            .ok()?;
        assert!(output.status.success(), "{shell} rejected {text:?}");
        let stdout = String::from_utf8(output.stdout).expect("printf echoes UTF-8 back");
        Some(stdout.split_terminator('\0').map(str::to_string).collect())
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_path_reaches_a_posix_shell_as_one_inert_word() {
        for name in HOSTILE_FILE_NAMES {
            let path = PathBuf::from("/tmp/dropped").join(name);
            let text = dropped_paths_text(std::slice::from_ref(&path));
            for shell in ["/bin/sh", "/bin/bash", "/bin/zsh", "/bin/dash"] {
                if !Path::new(shell).exists() {
                    continue;
                }
                let Some(words) = words_a_shell_reads(shell, &text) else {
                    continue;
                };
                assert_eq!(
                    words,
                    vec![path.to_string_lossy().into_owned()],
                    "{shell} read {text:?} as something else"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn several_dropped_paths_stay_apart() {
        let paths = HOSTILE_FILE_NAMES
            .iter()
            .map(|name| PathBuf::from("/tmp/dropped").join(name))
            .collect::<Vec<_>>();
        let text = dropped_paths_text(&paths);
        assert!(text.starts_with(' ') && text.ends_with(' '), "{text:?}");
        let words = words_a_shell_reads("/bin/sh", &text).expect("/bin/sh runs");
        let expected = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(words, expected);
    }

    #[test]
    fn a_dropped_path_with_a_control_character_is_left_out() {
        let kept = PathBuf::from("/tmp/dropped/plain.txt");
        for name in ["line\nbreak.txt", "escape\u{1b}[201~.txt", "carriage\r.txt"] {
            let hostile = PathBuf::from("/tmp/dropped").join(name);
            let text = dropped_paths_text(&[hostile.clone(), kept.clone()]);
            assert!(
                !text.chars().any(char::is_control),
                "a control character reached the text: {text:?}"
            );
            assert_eq!(text, dropped_paths_text(std::slice::from_ref(&kept)));
            assert_eq!(dropped_paths_text(&[hostile]), "");
        }
    }

    #[test]
    fn a_dropped_path_is_quoted_for_the_shell_the_terminal_runs() {
        let path = PathBuf::from("C:\\Users\\me\\$(evil) it's`x`.txt");
        assert_eq!(
            dropped_paths_text_for_shell(std::slice::from_ref(&path), ShellKind::Pwsh),
            " 'C:\\Users\\me\\$(evil) it''s`x`.txt' "
        );
        assert_eq!(
            dropped_paths_text_for_shell(std::slice::from_ref(&path), ShellKind::PowerShell),
            " 'C:\\Users\\me\\$(evil) it''s`x`.txt' "
        );
        assert_eq!(
            dropped_paths_text_for_shell(
                &[PathBuf::from("C:\\a b\\100% (draft) & more.txt")],
                ShellKind::Cmd
            ),
            " ^\"C:\\a b\\100%%cd:~,% ^(draft^) ^& more.txt^\" "
        );
        assert_eq!(
            dropped_paths_text_for_shell(&[PathBuf::from("/tmp/it's")], ShellKind::Posix),
            " \"/tmp/it's\" "
        );

        let typographic = PathBuf::from("C:\\x\u{2019};calc;\u{2019}.txt");
        for shell_kind in [ShellKind::Pwsh, ShellKind::PowerShell] {
            assert_eq!(
                dropped_paths_text_for_shell(std::slice::from_ref(&typographic), shell_kind),
                " 'C:\\x\u{2019}\u{2019};calc;\u{2019}\u{2019}.txt' "
            );
        }
        assert_eq!(
            dropped_paths_text_for_shell(&[PathBuf::from("/tmp/it's")], ShellKind::Nushell),
            " r#'/tmp/it's'# "
        );
        assert_eq!(
            dropped_paths_text_for_shell(&[PathBuf::from("/tmp/hi!it's")], ShellKind::Tcsh),
            " '/tmp/hi'\\!'it'\\''s' "
        );
    }

    /// A task, or anything else, can run a terminal in a shell other than the
    /// one the settings name; a drop is typed for the shell actually running.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_drop_is_quoted_for_the_terminals_own_shell_not_the_settings(
        cx: &mut TestAppContext,
    ) {
        let (project, _workspace, window_handle) = init_test_with_window(cx).await;
        let directory =
            std::env::temp_dir().join(format!("zode-terminal-drop-shell-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join("pwsh");
        std::fs::remove_file(&program).ok();
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();

        let builder = cx
            .update(|cx| {
                terminal::TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::Program(program.to_string_lossy().into_owned()),
                    Default::default(),
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    None,
                    cx,
                    vec![],
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        let path = PathBuf::from("/tmp/it's");
        let written = window_handle
            .update(cx, |multi_workspace, window, cx| {
                let workspace = multi_workspace.workspace().clone();
                let terminal = cx.new(|cx| builder.subscribe(cx));
                let terminal_view = cx.new(|cx| {
                    TerminalView::new(
                        terminal.clone(),
                        workspace.downgrade(),
                        None,
                        project.downgrade(),
                        window,
                        cx,
                    )
                });
                terminal_view.update(cx, |terminal_view, cx| {
                    terminal_view.add_paths_to_terminal(std::slice::from_ref(&path), window, cx)
                });
                let written = terminal.update(cx, |terminal, _| terminal.take_input_log());
                written
                    .into_iter()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .collect::<String>()
            })
            .unwrap();
        std::fs::remove_dir_all(&directory).log_err();

        let expected = dropped_paths_text_for_shell(std::slice::from_ref(&path), ShellKind::Pwsh);
        assert_ne!(
            expected,
            dropped_paths_text_for_shell(std::slice::from_ref(&path), ShellKind::Posix)
        );
        assert!(
            written.contains(&expected),
            "typed {written:?}, expected {expected:?} for the terminal's pwsh"
        );
    }

    #[gpui::test]
    async fn test_handle_drop_writes_paths_for_all_drop_types(cx: &mut TestAppContext) {
        let (project, _workspace, window_handle) = init_test_with_window(cx).await;

        let (worktree, _) = create_folder_wt(project.clone(), "/root/", cx).await;
        let first_entry = create_file_in_worktree(worktree.clone(), "first.txt", cx).await;
        let second_entry = create_file_in_worktree(worktree.clone(), "second.txt", cx).await;

        let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
        let first_path = project
            .read_with(cx, |project, cx| {
                project.absolute_path(
                    &ProjectPath {
                        worktree_id,
                        path: first_entry.path.clone(),
                    },
                    cx,
                )
            })
            .unwrap();
        let second_path = project
            .read_with(cx, |project, cx| {
                project.absolute_path(
                    &ProjectPath {
                        worktree_id,
                        path: second_entry.path.clone(),
                    },
                    cx,
                )
            })
            .unwrap();

        let (active_pane, terminal, terminal_view, tab_item) = window_handle
            .update(cx, |multi_workspace, window, cx| {
                let workspace = multi_workspace.workspace().clone();
                let active_pane = workspace.read(cx).active_pane().clone();

                let terminal = cx.new(|cx| {
                    terminal::TerminalBuilder::new_display_only(
                        CursorShape::default(),
                        terminal::terminal_settings::AlternateScroll::On,
                        None,
                        0,
                        cx.background_executor(),
                        PathStyle::local(),
                    )
                    .unwrap()
                    .subscribe(cx)
                });
                let terminal_view = cx.new(|cx| {
                    TerminalView::new(
                        terminal.clone(),
                        workspace.downgrade(),
                        None,
                        project.downgrade(),
                        window,
                        cx,
                    )
                });

                active_pane.update(cx, |pane, cx| {
                    pane.add_item(
                        Box::new(terminal_view.clone()),
                        true,
                        false,
                        None,
                        window,
                        cx,
                    );
                });

                let tab_project_item = cx.new(|_| TestProjectItem {
                    entry_id: Some(second_entry.id),
                    project_path: Some(ProjectPath {
                        worktree_id,
                        path: second_entry.path.clone(),
                    }),
                    is_dirty: false,
                });
                let tab_item =
                    cx.new(|cx| TestItem::new(cx).with_project_items(&[tab_project_item]));
                active_pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(tab_item.clone()), true, false, None, window, cx);
                });

                (active_pane, terminal, terminal_view, tab_item)
            })
            .unwrap();

        cx.run_until_parked();

        window_handle
            .update(cx, |multi_workspace, window, cx| {
                let workspace = multi_workspace.workspace().clone();
                let terminal_view_index =
                    active_pane.read(cx).index_for_item(&terminal_view).unwrap();
                let dragged_tab_index = active_pane.read(cx).index_for_item(&tab_item).unwrap();

                assert!(
                    workspace.read(cx).pane_for(&terminal_view).is_some(),
                    "terminal view not registered with workspace after run_until_parked"
                );

                // Dragging an external file should write its path to the terminal
                let external_paths = ExternalPaths(vec![first_path.clone()].into());
                assert_drop_writes_to_terminal(
                    &active_pane,
                    terminal_view_index,
                    &terminal,
                    &external_paths,
                    &expected_drop_text(std::slice::from_ref(&first_path)),
                    window,
                    cx,
                );

                // Dragging a tab should write the path of the tab's item to the terminal
                let dragged_tab = DraggedTab {
                    pane: active_pane.clone(),
                    item: Box::new(tab_item.clone()),
                    ix: dragged_tab_index,
                    detail: 0,
                    is_active: false,
                };
                assert_drop_writes_to_terminal(
                    &active_pane,
                    terminal_view_index,
                    &terminal,
                    &dragged_tab,
                    &expected_drop_text(std::slice::from_ref(&second_path)),
                    window,
                    cx,
                );

                // Dragging multiple selections should write both paths to the terminal
                let dragged_selection = DraggedSelection {
                    active_selection: SelectedEntry {
                        worktree_id,
                        entry_id: first_entry.id,
                    },
                    marked_selections: Arc::from([
                        SelectedEntry {
                            worktree_id,
                            entry_id: first_entry.id,
                        },
                        SelectedEntry {
                            worktree_id,
                            entry_id: second_entry.id,
                        },
                    ]),
                };
                assert_drop_writes_to_terminal(
                    &active_pane,
                    terminal_view_index,
                    &terminal,
                    &dragged_selection,
                    &expected_drop_text(&[first_path.clone(), second_path.clone()]),
                    window,
                    cx,
                );

                // Dropping a project entry should write the entry's path to the terminal
                let dropped_entry_id = first_entry.id;
                assert_drop_writes_to_terminal(
                    &active_pane,
                    terminal_view_index,
                    &terminal,
                    &dropped_entry_id,
                    &expected_drop_text(&[first_path]),
                    window,
                    cx,
                );
            })
            .unwrap();
    }

    #[gpui::test]
    async fn test_typing_redraws_at_once_only_when_it_is_drawn_ahead_of_its_echo(
        cx: &mut TestAppContext,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use terminal::{RemoteBackedOptions, TerminalBuilder, terminal_settings::AlternateScroll};

        let (project, workspace) = init_test(cx).await;
        let (commands, _commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                Default::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .expect("a terminal")
            .subscribe(cx)
        });
        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();
        cx.run_until_parked();

        let redraws = Arc::new(AtomicUsize::new(0));
        let _subscription = cx.update(|cx| {
            cx.observe(&terminal_view, {
                let redraws = redraws.clone();
                move |_, _| {
                    redraws.fetch_add(1, Ordering::Relaxed);
                }
            })
        });
        let backspace = Keystroke::parse("backspace").unwrap();
        let type_both_ways = |cx: &mut TestAppContext| {
            let before = redraws.load(Ordering::Relaxed);
            terminal_view.update(cx, |view, cx| {
                assert!(view.process_keystroke(&backspace, false, cx));
            });
            cx.run_until_parked();
            let after_a_key = redraws.load(Ordering::Relaxed) - before;
            terminal_view.update(cx, |view, cx| view.commit_text("a", cx));
            cx.run_until_parked();
            (
                after_a_key,
                redraws.load(Ordering::Relaxed) - before - after_a_key,
            )
        };

        // The echo redraws the terminal when it arrives; nothing is drawn
        // before it.
        assert_eq!(type_both_ways(cx), (0, 0));

        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.terminal.get_or_insert_default().predictive_echo =
                        Some(settings::PredictiveEcho::Always);
                });
            });
        });
        cx.run_until_parked();
        assert_eq!(type_both_ways(cx), (1, 1));
    }

    // Terminal rename tests

    #[gpui::test]
    async fn test_custom_title_initially_none(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, _cx| {
            assert!(view.custom_title().is_none());
        });
    }

    #[gpui::test]
    async fn test_set_custom_title(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, cx| {
            view.set_custom_title(Some("frontend".to_string()), cx);
            assert_eq!(view.custom_title(), Some("frontend"));
        });
    }

    #[gpui::test]
    async fn test_set_custom_title_empty_becomes_none(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, cx| {
            view.set_custom_title(Some("test".to_string()), cx);
            assert_eq!(view.custom_title(), Some("test"));

            view.set_custom_title(Some("".to_string()), cx);
            assert!(view.custom_title().is_none());

            view.set_custom_title(Some("  ".to_string()), cx);
            assert!(view.custom_title().is_none());
        });
    }

    #[gpui::test]
    async fn test_custom_title_marks_needs_serialize(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, cx| {
            view.needs_serialize = false;
            view.set_custom_title(Some("new_label".to_string()), cx);
            assert!(view.needs_serialize);
        });
    }

    #[gpui::test]
    async fn test_tab_content_uses_custom_title(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, cx| {
            view.set_custom_title(Some("my-server".to_string()), cx);
            let text = view.tab_content_text(0, cx);
            assert_eq!(text.as_ref(), "my-server");
        });

        terminal_view.update(cx, |view, cx| {
            view.set_custom_title(None, cx);
            let text = view.tab_content_text(0, cx);
            assert_ne!(text.as_ref(), "my-server");
        });
    }

    #[gpui::test]
    async fn test_tab_content_shows_terminal_title_when_custom_title_directly_set_empty(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();

        let (project, workspace) = init_test(cx).await;

        let terminal = project
            .update(cx, |project, cx| project.create_terminal_shell(None, cx))
            .await
            .unwrap();

        let terminal_view = cx
            .add_window(|window, cx| {
                TerminalView::new(
                    terminal,
                    workspace.downgrade(),
                    None,
                    project.downgrade(),
                    window,
                    cx,
                )
            })
            .root(cx)
            .unwrap();

        terminal_view.update(cx, |view, cx| {
            view.custom_title = Some("".to_string());
            let text = view.tab_content_text(0, cx);
            assert!(
                !text.is_empty(),
                "Tab should show terminal title, not empty string; got: '{}'",
                text
            );
        });

        terminal_view.update(cx, |view, cx| {
            view.custom_title = Some("   ".to_string());
            let text = view.tab_content_text(0, cx);
            assert!(
                !text.is_empty() && text.as_ref() != "   ",
                "Tab should show terminal title, not whitespace; got: '{}'",
                text
            );
        });
    }

    /// The button exists only while the terminal is scrolled up, and a click on it
    /// both reaches the bottom and hands focus to the terminal.
    ///
    /// The scroll is applied by the sync in the element's prepaint, after the view
    /// has already rendered, so a single drain after each scroll is what proves the
    /// view redraws on its own once the scroll lands.
    #[gpui::test]
    async fn test_scroll_to_bottom_button_shows_only_while_scrolled_up(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;
        let (terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let terminal = terminal_view.read_with(cx, |view, _| view.terminal().clone());
        terminal.update(cx, |terminal, cx| {
            let output: String = (0..400).map(|line| format!("line {line}\n")).collect();
            terminal.write_output(output.as_bytes(), cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("TERMINAL_SCROLL_TO_BOTTOM").is_none(),
            "a terminal showing its latest output has nothing to scroll to"
        );

        terminal_view.update_in(cx, |view, window, cx| {
            view.scroll_page_up(&ScrollPageUp, window, cx)
        });
        cx.run_until_parked();
        let button = cx
            .debug_bounds("TERMINAL_SCROLL_TO_BOTTOM")
            .expect("scrolling up into the scrollback must show the button");
        let viewport = cx.update(|window, _| window.viewport_size());
        assert!(
            button.right() <= viewport.width - px(16.),
            "the button must sit clear of the scrollbar, got {button:?} in {viewport:?}"
        );

        cx.update(|window, _| window.blur());
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            terminal.read_with(cx, |terminal, _| terminal.last_content().display_offset),
            0,
            "clicking the button must scroll to the bottom"
        );
        assert!(
            cx.debug_bounds("TERMINAL_SCROLL_TO_BOTTOM").is_none(),
            "the button must go away once the terminal is back at the bottom"
        );
        assert!(
            terminal_view.update_in(cx, |view, window, _| view.focus_handle.is_focused(window)),
            "clicking the button must give focus to the terminal"
        );
    }

    /// The scrollbar's room is kept from the start. Taken only once a line has
    /// scrolled away, it resizes the terminal at that moment, and Windows
    /// answers a resize by drawing its screen again, without the pictures on it.
    #[gpui::test]
    async fn a_terminal_is_as_wide_before_its_first_line_scrolls_away_as_after(
        cx: &mut TestAppContext,
    ) {
        let (project, workspace) = init_test(cx).await;
        let (terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let terminal = terminal_view.read_with(cx, |view, _| view.terminal().clone());
        let columns = |cx: &mut gpui::VisualTestContext| {
            terminal.read_with(cx, |terminal, _| {
                terminal.last_content().terminal_bounds.num_columns()
            })
        };
        let before = columns(cx);
        assert!(before > 0);

        terminal.update(cx, |terminal, cx| {
            let output: String = (0..400).map(|line| format!("line {line}\n")).collect();
            terminal.write_output(output.as_bytes(), cx);
        });
        cx.run_until_parked();
        assert!(terminal.read_with(cx, |terminal, _| {
            terminal.total_lines() > terminal.viewport_lines()
        }));
        assert_eq!(columns(cx), before);
    }

    /// A terminal pane keeps its cells 4 in on every side, the way Orca does:
    /// enough to keep text off the pane's edge, little enough that a terminal in
    /// a narrow pane keeps its columns. On the right the scrollbar's 16 come
    /// before the 4, from the start and not only once there is something to
    /// scroll.
    #[gpui::test]
    async fn a_standalone_terminal_is_inset_4_and_keeps_room_for_its_scrollbar(
        cx: &mut TestAppContext,
    ) {
        let (project, workspace) = init_test(cx).await;
        let (_terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let pane = cx
            .debug_bounds("terminal-view-container")
            .expect("the terminal pane is drawn");
        let cells = cx
            .debug_bounds("terminal-view-content")
            .expect("its cells are drawn");
        assert_eq!(cells.left() - pane.left(), px(4.));
        assert_eq!(pane.right() - cells.right(), px(4. + 16.));
        assert_eq!(cells.top() - pane.top(), px(4.));
        assert_eq!(pane.bottom() - cells.bottom(), px(4.));
    }

    /// The space the terminal leaves for its rows, the rows' geometry, and the
    /// terminal, for a standalone view sized so that 0.6 of a row is left over.
    async fn terminal_with_a_part_row_left_over(
        align_rows_to_bottom: bool,
        cx: &mut TestAppContext,
    ) -> (
        Entity<Terminal>,
        Bounds<Pixels>,
        TerminalBounds,
        &mut gpui::VisualTestContext,
    ) {
        let (project, workspace) = init_test(cx).await;
        let (terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            let mut view = TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            );
            view.set_align_rows_to_bottom(align_rows_to_bottom, cx);
            view
        });
        cx.run_until_parked();

        let terminal = terminal_view.read_with(cx, |view, _| view.terminal().clone());
        let line_height = terminal.read_with(cx, |terminal, _| {
            terminal.last_content().terminal_bounds.line_height
        });
        let content = cx
            .debug_bounds("terminal-view-content")
            .expect("the terminal's cells are drawn");
        let viewport = cx.update(|window, _| window.viewport_size());
        let around_content = viewport.height - content.size.height;
        let height_for_rows = line_height * 12.6;
        cx.simulate_resize(size(viewport.width, around_content + height_for_rows));
        cx.run_until_parked();

        let content = cx
            .debug_bounds("terminal-view-content")
            .expect("the terminal's cells are drawn");
        let rows = terminal.read_with(cx, |terminal, _| terminal.last_content().terminal_bounds);
        assert_eq!(
            rows.num_lines(),
            12,
            "the view must leave 12.6 rows of room"
        );
        (terminal, content, rows, cx)
    }

    fn assert_pixels_close(actual: Pixels, expected: Pixels, message: &str) {
        assert!(
            (actual - expected).abs() < px(0.01),
            "{message}: got {actual:?}, expected {expected:?}"
        );
    }

    /// A program that draws its input on the last rows gets them on the pane's
    /// bottom inset; the part row left over goes above the first row instead.
    #[gpui::test]
    async fn rows_aligned_to_the_bottom_end_on_the_bottom_inset(cx: &mut TestAppContext) {
        let (_terminal, content, rows, _cx) = terminal_with_a_part_row_left_over(true, cx).await;
        let last_row_bottom = rows.bounds.top() + rows.line_height * rows.num_lines() as f32;

        assert_pixels_close(
            last_row_bottom,
            content.bottom(),
            "the last row must end where the bottom inset starts",
        );
        // The window rounds its size to whole pixels, so the part row is only
        // about 0.6 of one.
        let above_first_row = rows.bounds.top() - content.top();
        assert!(
            above_first_row > rows.line_height * 0.5 && above_first_row < rows.line_height,
            "what is left of a row goes above the first row, got {above_first_row:?}"
        );
        assert_eq!(
            rows.bounds.left(),
            content.left(),
            "only rows move, not columns"
        );
    }

    /// The rows of a new terminal once it has been drawn, spaced as an agent
    /// tab's or as a plain terminal's.
    fn drawn_rows(
        agent_line_height: bool,
        project: &Entity<Project>,
        workspace: &Entity<Workspace>,
        cx: &mut TestAppContext,
    ) -> TerminalBounds {
        let (terminal_view, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            });
            let mut view = TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            );
            view.set_agent_line_height(agent_line_height, cx);
            view
        });
        cx.run_until_parked();
        terminal_view.read_with(cx, |view, cx| {
            view.terminal().read(cx).last_content().terminal_bounds
        })
    }

    /// An agent tab spaces its rows by the agent's own setting and a plain
    /// terminal by the terminal's, both as the user's file sets them.
    #[gpui::test]
    async fn an_agent_terminal_spaces_its_rows_by_the_agent_line_height(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store
                    .set_user_settings(
                        r#"{"terminal": {"font_size": 10, "line_height": {"custom": 1.8}, "agent_line_height": {"custom": 1.2}}}"#,
                        cx,
                    )
                    .unwrap();
            });
        });

        let agent_rows = drawn_rows(true, &project, &workspace, cx);
        let plain_rows = drawn_rows(false, &project, &workspace, cx);

        assert_pixels_close(agent_rows.line_height, px(12.), "agent rows");
        assert_pixels_close(plain_rows.line_height, px(18.), "plain terminal rows");
    }

    /// Both kinds of terminal ship with the tighter spacing that box-drawing
    /// programs such as agent CLIs are laid out for.
    #[gpui::test]
    async fn terminals_ship_with_the_standard_line_height(cx: &mut TestAppContext) {
        let (project, workspace) = init_test(cx).await;
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store
                    .set_user_settings(r#"{"terminal": {"font_size": 10}}"#, cx)
                    .unwrap();
            });
        });

        let agent_rows = drawn_rows(true, &project, &workspace, cx);
        let plain_rows = drawn_rows(false, &project, &workspace, cx);

        assert_pixels_close(agent_rows.line_height, px(13.), "agent rows");
        assert_pixels_close(plain_rows.line_height, px(13.), "plain terminal rows");
    }

    /// Without the option the rows start at the top inset, as every plain
    /// terminal tab does.
    #[gpui::test]
    async fn rows_start_at_the_top_inset_by_default(cx: &mut TestAppContext) {
        let (_terminal, content, rows, _cx) = terminal_with_a_part_row_left_over(false, cx).await;

        assert_eq!(rows.bounds.top(), content.top());
    }

    /// A click lands on the cell drawn under it once the rows have moved down:
    /// the pixel in the middle of a row, read off where the row is drawn, picks
    /// that row's word.
    #[gpui::test]
    async fn a_click_on_a_bottom_aligned_row_picks_the_cell_drawn_there(cx: &mut TestAppContext) {
        let (terminal, content, rows, cx) = terminal_with_a_part_row_left_over(true, cx).await;
        let words: Vec<String> = (0..rows.num_lines())
            .map(|row| format!("word{row:02}"))
            .collect();
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(words.join("\r\n").as_bytes(), cx);
        });
        cx.run_until_parked();

        let clicked_row = 3;
        let rows_below = (rows.num_lines() - clicked_row) as f32;
        let position = point(
            content.left() + rows.cell_width * 2.5,
            content.bottom() - rows.line_height * (rows_below - 0.5),
        );
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: gpui::Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: gpui::Modifiers::none(),
            click_count: 2,
        });
        cx.run_until_parked();

        assert_eq!(
            terminal.read_with(cx, |terminal, _| terminal
                .last_content()
                .selection_text
                .clone()),
            Some(words[clicked_row].clone()),
        );
    }
}
