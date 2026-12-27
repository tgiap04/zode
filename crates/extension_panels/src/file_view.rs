//! A tab where an extension draws a file, read only, in place of the editor.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use editor::Editor;
use file_icons::FileIcons;
use gpui::{
    App, AppContext as _, Entity, EntityId, EventEmitter, FocusHandle, Focusable, IntoElement,
    Render, Subscription, Task,
};
use i18n::{t, tr};
use language::{Buffer, BufferEvent};
use project::{Project, ProjectEntryId, ProjectItem as _, ProjectPath};
use ui::{Tooltip, prelude::*};
use workspace::invalid_item_view::InvalidItemView;
use workspace::item::{ItemBufferKind, ItemEvent, ProjectItem as _};
use workspace::{Item, Pane, Workspace};

use crate::registry::{FileViewInfo, Registry};
use crate::surface::{MAX_FILE_BYTES, Source, Surface};

/// How long the text has to rest before it is drawn again.
pub(crate) const REDRAW_AFTER_EDIT: Duration = Duration::from_millis(200);

/// A file that an extension has a view for.
pub(crate) struct ExtensionFile {
    pub buffer: Entity<Buffer>,
    view: FileViewInfo,
}

impl project::ProjectItem for ExtensionFile {
    /// `None` leaves the file to the ordinary editor.
    fn try_open(
        project: &Entity<Project>,
        path: &ProjectPath,
        cx: &mut App,
    ) -> Option<Task<Result<Entity<Self>>>> {
        let view = Registry::global(cx)
            .read(cx)
            .file_view(path.path.file_name()?)?;
        let entry = project.read(cx).entry_for_path(path, cx)?;
        // A private file may hold secrets, and its owner said to keep it to
        // themselves.
        if !entry.is_file() || entry.is_private || entry.size > MAX_FILE_BYTES as u64 {
            return None;
        }
        let worktree = project.read(cx).worktree_for_id(path.worktree_id, cx)?;
        if !worktree.read(cx).is_visible() {
            return None;
        }
        let buffer = project.update(cx, |project, cx| project.open_buffer(path.clone(), cx));
        Some(cx.spawn(async move |cx| {
            let buffer = buffer.await?;
            Ok(cx.new(|_| Self { buffer, view }))
        }))
    }

    fn entry_id(&self, cx: &App) -> Option<ProjectEntryId> {
        self.buffer.read(cx).entry_id(cx)
    }

    fn project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.buffer.read(cx).project_path(cx)
    }

    /// The view changes nothing. Edits belong to the editor they were made in,
    /// which asks about them itself.
    fn is_dirty(&self) -> bool {
        false
    }
}

pub(crate) struct ExtensionFileView {
    file: Entity<ExtensionFile>,
    pub surface: Entity<Surface>,
    focus_handle: FocusHandle,
    redraw: Option<Task<()>>,
    _subscription: Subscription,
}

pub(crate) enum FileViewEvent {
    TitleChanged,
}

impl EventEmitter<FileViewEvent> for ExtensionFileView {}

impl ExtensionFileView {
    fn new(project: &Entity<Project>, file: Entity<ExtensionFile>, cx: &mut Context<Self>) -> Self {
        let (buffer, view) = {
            let file = file.read(cx);
            (file.buffer.clone(), file.view.clone())
        };
        let subscription = cx.subscribe(&buffer, |this, _, event, cx| match event {
            BufferEvent::Edited { .. } | BufferEvent::Reloaded => this.redraw_soon(cx),
            BufferEvent::FileHandleChanged => cx.emit(FileViewEvent::TitleChanged),
            _ => {}
        });
        let project = project.downgrade();
        Self {
            surface: cx.new(|cx| {
                Surface::new(
                    project,
                    view.extension_id,
                    view.id,
                    Source::File(buffer),
                    cx,
                )
            }),
            file,
            focus_handle: cx.focus_handle(),
            redraw: None,
            _subscription: subscription,
        }
    }

    fn redraw_soon(&mut self, cx: &mut Context<Self>) {
        self.redraw = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REDRAW_AFTER_EDIT).await;
            this.update(cx, |this, cx| {
                this.surface
                    .update(cx, |surface, cx| surface.mark_stale(cx));
            })
            .ok();
        }));
    }

    /// Puts the ordinary editor in the place of this view.
    pub(crate) fn open_as_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let buffer = self.file.read(cx).buffer.clone();
        let item_id = cx.entity_id();
        // Adding the editor reads this view back.
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let pane = workspace
                    .pane_for_item_id(item_id)
                    .unwrap_or_else(|| workspace.active_pane().clone());
                let project = workspace.project().clone();
                // A pane holds one tab per file, so the view goes first.
                let (index, editor) = pane.update(cx, |pane, cx| {
                    let index = pane.items().position(|item| item.item_id() == item_id);
                    pane.remove_item(item_id, false, false, window, cx);
                    let editor = cx.new(|cx| {
                        Editor::for_project_item(project, Some(pane), buffer, window, cx)
                    });
                    (index, editor)
                });
                workspace.add_item(pane, Box::new(editor), index, true, true, window, cx);
            });
        });
    }
}

impl Render for ExtensionFileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = &self.file.read(cx).view;
        let origin = tr!(
            "{name} · from the extension {extension_name}",
            name = view.name,
            extension_name = view.extension_name
        );
        let surface = self.surface.clone();
        v_flex()
            .key_context("ExtensionFileView")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(origin)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .child(
                        IconButton::new("refresh-extension-file-view", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(t("Refresh")))
                            .on_click(move |_, window, cx| {
                                surface.update(cx, |surface, cx| surface.refresh(window, cx))
                            }),
                    )
                    .child(
                        Button::new("open-as-text", t("Open as Text"))
                            .label_size(LabelSize::Small)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_as_text(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.surface.clone()),
            )
    }
}

impl Focusable for ExtensionFileView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ExtensionFileView {
    type Event = FileViewEvent;

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        match event {
            FileViewEvent::TitleChanged => emit(ItemEvent::UpdateTab),
        }
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        self.file
            .read(cx)
            .project_path(cx)
            .and_then(|path| Some(path.path.file_name()?.to_string()))
            .unwrap_or_else(|| t("File").to_string())
            .into()
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let path = self.file.read(cx).project_path(cx)?;
        Some(path.path.as_unix_str().to_string().into())
    }

    fn tab_icon(&self, _window: &Window, cx: &App) -> Option<Icon> {
        let path = self.file.read(cx).project_path(cx)?;
        FileIcons::get_icon(Path::new(path.path.file_name()?), cx).map(Icon::from_path)
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        visit: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        visit(self.file.entity_id(), self.file.read(cx))
    }

    fn buffer_kind(&self, _cx: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }
}

impl workspace::item::ProjectItem for ExtensionFileView {
    type Item = ExtensionFile;

    fn for_project_item(
        project: Entity<Project>,
        _pane: Option<&Pane>,
        item: Entity<Self::Item>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(&project, item, cx)
    }

    fn for_broken_project_item(
        abs_path: &Path,
        is_local: bool,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InvalidItemView> {
        Some(InvalidItemView::new(abs_path, is_local, error, window, cx))
    }
}
