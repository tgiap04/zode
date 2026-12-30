//! The table as a tab. Saving, dirtiness and the rest belong to the source editor's buffer.

use anyhow::{Result, anyhow};
use editor::Editor;
use gpui::{App, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Task, Window};
use i18n::{t, tr};
use language::Capability;
use project::{Project, ProjectPath};
use ui::{Icon, IconName, SharedString};
use workspace::{
    Item, Workspace,
    item::{ItemBufferKind, ItemEvent, SaveOptions},
};

use crate::{
    CsvPreviewView,
    table_writes::WriteFailure,
    waiting::{SaveTurn, WaitingAction},
};

impl Focusable for CsvPreviewView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<ItemEvent> for CsvPreviewView {}

impl CsvPreviewView {
    fn source<'a>(&self, cx: &'a App) -> &'a Editor {
        self.editor_state().editor.read(cx)
    }

    fn has_pending_value(&self, cx: &App) -> bool {
        !self.waiting.is_empty()
            || self
                .cell_editor
                .as_ref()
                .is_some_and(|cell_editor| cell_editor.changed_value(cx).is_some())
    }

    /// Runs `save` once all the table was asked for before is in the buffer.
    fn save_in_turn(
        &mut self,
        is_autosave: bool,
        save: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) -> Task<Result<()>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let editor = self.editor_state().editor.clone();
        if self.waiting.is_empty() {
            return editor.update(cx, |editor, cx| save(editor, window, cx));
        }
        let turn = SaveTurn::default();
        self.wait_with(WaitingAction::Save(turn.clone()), window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if let Some(failure) = turn.wait().await
                // A refused value is reported by itself, and no reason to leave the file unsaved.
                && !is_autosave
            {
                return Err(not_written(failure));
            }
            editor.update_in(cx, save)?.await
        })
    }

    fn file_name(&self, cx: &App) -> Option<String> {
        let buffer = self.source(cx).buffer().read(cx).as_singleton()?;
        let local_file = buffer.read(cx).file()?.as_local()?;
        let path = local_file.abs_path(cx);
        Some(path.file_name()?.to_string_lossy().into_owned())
    }
}

fn not_written(failure: WriteFailure) -> anyhow::Error {
    anyhow!("The cell being edited was not written: {failure}")
}

impl Item for CsvPreviewView {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event);
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::FileDoc))
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        self.file_name(cx).map_or_else(
            || SharedString::from(t("CSV Preview")),
            |name| tr!("Preview {name}", name).into(),
        )
    }

    fn suggested_filename(&self, cx: &App) -> SharedString {
        self.file_name(cx)
            .map_or_else(|| SharedString::from("table.csv"), SharedString::from)
    }

    /// A buffer kind only while a cell is being edited or is still to be written: closing decides whether to ask before
    /// the edit reaches the buffer, and asks only for a singleton. Otherwise the table stays
    /// without one, so that opening the file never lands on it instead of an editor.
    fn buffer_kind(&self, cx: &App) -> ItemBufferKind {
        if self.has_pending_value(cx) {
            ItemBufferKind::Singleton
        } else {
            ItemBufferKind::None
        }
    }

    /// Lets closing tell whether the buffer is still held by another tab.
    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        self.source(cx).for_each_project_item(cx, f);
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.source(cx).is_dirty(cx) || self.has_pending_value(cx)
    }

    fn capability(&self, cx: &App) -> Capability {
        self.source(cx).capability(cx)
    }

    fn toggle_read_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_state().editor.clone().update(cx, |editor, cx| {
            Item::toggle_read_only(editor, window, cx);
        });
        cx.notify();
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.source(cx).has_conflict(cx)
    }

    fn has_deleted_file(&self, cx: &App) -> bool {
        self.source(cx).has_deleted_file(cx)
    }

    fn can_save(&self, cx: &App) -> bool {
        self.source(cx).can_save(cx)
    }

    fn can_save_as(&self, cx: &App) -> bool {
        self.source(cx).can_save_as(cx)
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        // An autosave can fire on a timer in the middle of a value. It also runs on the way out
        // of a cell or a window, before the cell has heard of it and written what was typed.
        let is_typing = options.autosave
            && window.is_window_active()
            && self.cell_editor.as_ref().is_some_and(|cell_editor| {
                cell_editor
                    .editor
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            });
        if !is_typing
            && let Some(failure) = self.commit_edit(window, cx)
            // A refused value is reported by itself, and no reason to leave the file unsaved.
            && !options.autosave
        {
            return Task::ready(Err(not_written(failure)));
        }
        // Formatting trims trailing whitespace, which in a tab-delimited file is empty cells.
        let options = SaveOptions {
            format: false,
            ..options
        };
        self.save_in_turn(
            options.autosave,
            move |editor, window, cx| editor.save(options, project, window, cx),
            window,
            cx,
        )
    }

    fn save_as(
        &mut self,
        project: Entity<Project>,
        path: ProjectPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if let Some(failure) = self.commit_edit(window, cx) {
            return Task::ready(Err(not_written(failure)));
        }
        self.save_in_turn(
            false,
            move |editor, window, cx| editor.save_as(project, path, window, cx),
            window,
            cx,
        )
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.cancel_edit(window, cx);
        self.give_up_waiting(WriteFailure::Reloaded, cx);
        self.editor_state()
            .editor
            .clone()
            .update(cx, |editor, cx| editor.reload(project, window, cx))
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(window, cx);
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.workspace = workspace.weak_handle();
    }
}
