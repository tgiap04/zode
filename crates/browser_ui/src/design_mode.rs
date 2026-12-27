//! Design Mode: the user picks elements of a page and writes a note on each,
//! and the notes go to an agent as one prompt, with a picture of each element.

pub(crate) mod picked_element;
pub(crate) mod picture_drawing;

#[cfg(test)]
mod design_mode_tests;

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use agent_ui::prompt_to_agent;
use anyhow::{Context as _, Result};
use editor::Editor;
use fs::Fs;
use futures::future::{Either, select};
use gpui::{
    App, ClipboardItem, Context, Entity, Focusable as _, Image, ImageFormat, Render, RenderImage,
    SvgRenderer, Task, WeakEntity, Window, img,
};
use i18n::{error_text, mark, t, tr};
use ui::{Disableable as _, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;
use zode_actions::browser::ToggleDesignMode;

use crate::{
    browser_view::BrowserView,
    design_mode::{
        picked_element::{NoteForPrompt, PickedElement, design_prompt, plain_address},
        picture_drawing::{PictureDrawing, Shape, draw_on},
    },
    devtools::{
        devtools_panels::PanelKind,
        devtools_protocol,
        devtools_ui::{empty_state, toolbar},
    },
    page_screenshot,
};

const PICKER: &str = include_str!("design_mode/picker.js");
const MAX_NOTES: usize = 20;
/// Shorter than the picker waits for its picture before it goes on without.
const PICTURE_WITHIN: Duration = Duration::from_secs(5);
/// An agent may be told of a picture long before it looks at it.
const PICTURES_KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_PICKER_ANSWER_BYTES: usize = 1024;

struct DesignNote {
    element: PickedElement,
    text: Entity<Editor>,
    picture: Option<NotePicture>,
    drawing: Option<Drawing>,
    /// Its picture is on the way.
    is_pictured: bool,
    /// Someone else was told where its picture is.
    is_given: bool,
}

/// What the user drew on a note's picture, kept so it can be taken back.
struct Drawing {
    /// The picture as the page gave it.
    original: Arc<Vec<u8>>,
    shapes: Vec<Shape>,
}

struct NotePicture {
    path: PathBuf,
    /// Decoded here and not by the element that shows it, which would keep it
    /// until Zode quits.
    image: Arc<RenderImage>,
}

/// The notes on what was picked in one tab, which outlive the pages they are
/// about; also the panel that shows them.
pub(crate) struct DesignNotes {
    tab: WeakEntity<BrowserView>,
    notes: Vec<DesignNote>,
    picking: bool,
    sending: bool,
}

impl BrowserView {
    pub(crate) fn toggle_design_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking.is_some() {
            self.stop_picking(cx);
            if self.design_notes.read(cx).notes.is_empty() {
                self.close_devtools_panel(PanelKind::Notes, cx);
            }
            return;
        }
        if !self.has_live_page() {
            return;
        }
        self.picking = Some(devtools_protocol::new_page_token());
        self.design_notes
            .update(cx, |notes, cx| notes.set_picking(true, cx));
        self.start_picker(cx);
        if !self.devtools_panels.is_open(PanelKind::Notes) {
            self.toggle_devtools_panel(PanelKind::Notes, window, cx);
        }
        // For the keys that move the pick, and Escape, to reach the page.
        window.focus(&self.page_focus, cx);
        cx.notify();
    }

    pub(crate) fn stop_picking(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.picking.take() else {
            return;
        };
        self.tell_picker("stop", &token, cx);
        self.design_notes
            .update(cx, |notes, cx| notes.set_picking(false, cx));
        cx.notify();
    }

    /// Puts the picker in the page, which every new document starts without.
    pub(crate) fn start_picker(&self, cx: &mut Context<Self>) {
        if let Some(token) = &self.picking {
            self.tell_picker("start", token, cx);
        }
    }

    fn show_picked(&self, cx: &mut Context<Self>) {
        if let Some(token) = &self.picking {
            self.tell_picker("marks", token, cx);
        }
    }

    fn tell_picker(&self, command: &str, token: &str, cx: &mut Context<Self>) {
        let marks: Vec<(u32, usize)> = self
            .design_notes
            .read(cx)
            .notes
            .iter()
            .enumerate()
            .map(|(index, note)| (note.element.id, index + 1))
            .collect();
        // Each by itself: spreading a list would ask the page how to, and tell
        // it the token.
        let text = |value: &str| serde_json::Value::from(value);
        let marks = serde_json::json!(marks);
        self.run_page_script(
            &format!("({PICKER}\n)({}, {}, {marks})", text(command), text(token)),
            MAX_PICKER_ANSWER_BYTES,
            cx,
        )
        .detach_and_log_err(cx);
    }

    pub(crate) fn receive_design_message(
        &mut self,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = self
            .picking
            .as_deref()
            .and_then(|token| picked_element::read_message(message, token));
        let Some(message) = read.and_then(|message| message.log_err()) else {
            return;
        };
        if message.leave {
            self.toggle_design_mode(window, cx);
        } else if let Some(element) = message.pick {
            self.add_design_note(element, window, cx);
        }
    }

    fn add_design_note(
        &mut self,
        mut element: PickedElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        element.url = plain_address(&self.url);
        let (id, area) = (element.id, element.picture_area());
        // A page can say that something was picked; it cannot take the keyboard
        // from where the user is typing, nor without a press of theirs.
        let pressed = self.pressed_for_a_pick(cx);
        let write_now = pressed && self.page_focus.is_focused(window);
        let added = self.design_notes.update(cx, |notes, cx| {
            notes.add(element, area.is_some(), write_now, window, cx)
        });
        let Some(area) = area.filter(|_| added) else {
            self.show_picked(cx);
            return;
        };
        let picture = self.screenshot(area, cx);
        let late = cx.background_executor().timer(PICTURE_WITHIN);
        let fs = <dyn Fs>::global(cx);
        let renderer = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let picture = match select(picture, late).await {
                Either::Left((picture, _)) => picture,
                Either::Right(_) => Err(anyhow::anyhow!(mark(
                    "The element was not pictured in time"
                ))),
            };
            this.update(cx, |this, cx| this.show_picked(cx))?;
            let picture = cx
                .background_spawn(async move { keep_picture(fs, picture?, renderer).await })
                .await
                .context(mark("keeping a note's picture"))
                .log_err();
            let notes = this.read_with(cx, |this, _| this.design_notes.clone());
            cx.update(|cx| {
                let left = match notes {
                    Ok(notes) => notes.update(cx, |notes, cx| notes.set_picture(id, picture, cx)),
                    Err(_) => picture,
                };
                // The note, or its whole tab, went while the picture was kept.
                if let Some(picture) = left {
                    picture.discard(cx);
                }
            });
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

fn pictures_folder() -> PathBuf {
    paths::temp_dir().join("design-notes")
}

/// Nothing says when an agent is done with the pictures it was told of.
pub(crate) fn delete_old_pictures() -> std::io::Result<()> {
    let kept = match std::fs::read_dir(pictures_folder()) {
        Ok(kept) => kept,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for picture in kept {
        let picture = picture?;
        let deleted = picture.metadata().and_then(|metadata| {
            let age = metadata.modified()?.elapsed();
            if age.is_ok_and(|age| age > PICTURES_KEPT_FOR) {
                std::fs::remove_file(picture.path())?;
            }
            Ok(())
        });
        // Another Zode may be deleting them too.
        deleted
            .with_context(|| format!("deleting {}", picture.path().display()))
            .log_err();
    }
    Ok(())
}

/// Writes `png` where an agent can be sent to look at it.
async fn keep_picture(fs: Arc<dyn Fs>, png: Vec<u8>, renderer: SvgRenderer) -> Result<NotePicture> {
    let png = page_screenshot::fitted(&png)?;
    let folder = pictures_folder();
    fs.create_dir(&folder).await?;
    let name = devtools_protocol::new_page_token();
    let path = folder.join(format!("note-{name}.png"));
    fs.write(&path, &png).await?;
    Ok(NotePicture {
        path,
        image: Image::from_bytes(ImageFormat::Png, png).to_image_data(renderer)?,
    })
}

impl NotePicture {
    fn discard(self, cx: &mut App) {
        let fs = <dyn Fs>::global(cx);
        let path = self.path.clone();
        cx.background_spawn(async move {
            fs.remove_file(&path, Default::default())
                .await
                .context("deleting a note's picture")
                .log_err()
        })
        .detach();
        self.hide(cx);
    }

    fn hide(self, cx: &mut App) {
        // A window being updated is out of reach until the update is over.
        cx.defer(move |cx| cx.drop_image(self.image, None));
    }
}

impl DesignNote {
    fn let_go(self, cx: &mut App) {
        match self.picture {
            Some(picture) if self.is_given => picture.hide(cx),
            Some(picture) => picture.discard(cx),
            None => {}
        }
    }
}

impl DesignNotes {
    pub(crate) fn new(tab: WeakEntity<BrowserView>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            for note in this.notes.drain(..) {
                note.let_go(cx);
            }
        })
        .detach();
        Self {
            tab,
            notes: Vec::new(),
            picking: false,
            sending: false,
        }
    }

    /// Opens the dialog the picture of note `id` is drawn on in.
    pub(crate) fn draw(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        if self.sending {
            return;
        }
        let Some(note) = self.notes.iter().find(|note| note.element.id == id) else {
            return;
        };
        let Some(picture) = note.picture.as_ref().filter(|_| !note.is_pictured) else {
            return;
        };
        // Drawn on again, the lines go on the page's picture, not on themselves.
        let (original, shapes) = match &note.drawing {
            Some(drawing) => (
                Task::ready(Ok(drawing.original.clone())),
                drawing.shapes.clone(),
            ),
            None => {
                let fs = <dyn Fs>::global(cx);
                let path = picture.path.clone();
                let read =
                    cx.background_spawn(async move { fs.load_bytes(&path).await.map(Arc::new) });
                (read, Vec::new())
            }
        };
        let renderer = cx.svg_renderer();
        cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                let original = original.await?;
                let image = cx
                    .background_spawn({
                        let original = original.clone();
                        async move {
                            Image::from_bytes(ImageFormat::Png, original.to_vec())
                                .to_image_data(renderer)
                        }
                    })
                    .await?;
                anyhow::Ok((original, image))
            }
            .await
            .context(mark("opening the note's picture"));
            let (original, image) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    this.update(cx, |this, cx| this.tell_tab(&error, cx))?;
                    return Err(error);
                }
            };
            let notes = this.clone();
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |_, cx| {
                    PictureDrawing::new(
                        image,
                        shapes,
                        move |shapes, cx| {
                            notes
                                .update(cx, |notes, cx| {
                                    notes.keep_drawing(id, original, shapes, cx)
                                })
                                .log_err();
                        },
                        cx,
                    )
                });
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Makes the picture of note `id` the page's with `shapes` on it.
    fn keep_drawing(
        &mut self,
        id: u32,
        original: Arc<Vec<u8>>,
        shapes: Vec<Shape>,
        cx: &mut Context<Self>,
    ) {
        let Some(note) = self.notes.iter_mut().find(|note| note.element.id == id) else {
            return;
        };
        let before = note
            .drawing
            .as_ref()
            .map_or(&[][..], |drawing| &drawing.shapes);
        if before == shapes.as_slice() {
            return;
        }
        // A note sent now would go without what was drawn.
        note.is_pictured = true;
        cx.notify();
        let fs = <dyn Fs>::global(cx);
        let renderer = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let kept = cx
                .background_spawn({
                    let (original, shapes) = (original.clone(), shapes.clone());
                    async move { keep_picture(fs, draw_on(&original, &shapes)?, renderer).await }
                })
                .await
                .context(mark("keeping the drawing"));
            let notes = this.clone();
            cx.update(|cx| {
                let drawing = Drawing { original, shapes };
                match notes.update(cx, |notes, cx| notes.set_drawn(id, drawing, kept, cx)) {
                    Ok(Some(left)) => left.discard(cx),
                    Ok(None) => {}
                    // The tab went, and with it every note.
                    Err(error) => log::debug!("a drawing came too late: {error:#}"),
                }
            });
        })
        .detach();
    }

    /// Answers with a picture that no note wants any more.
    fn set_drawn(
        &mut self,
        id: u32,
        drawing: Drawing,
        kept: Result<NotePicture>,
        cx: &mut Context<Self>,
    ) -> Option<NotePicture> {
        let Some(note) = self.notes.iter_mut().find(|note| note.element.id == id) else {
            return kept.log_err();
        };
        note.is_pictured = false;
        cx.notify();
        match kept {
            Ok(picture) => {
                note.drawing = Some(drawing);
                let replaced = note.picture.replace(picture);
                // One an agent was told of stays on disk for it to look at.
                if std::mem::take(&mut note.is_given) {
                    if let Some(replaced) = replaced {
                        replaced.hide(cx);
                    }
                    return None;
                }
                replaced
            }
            Err(error) => {
                self.tell_tab(&error, cx);
                None
            }
        }
    }

    fn tell_tab(&self, error: &anyhow::Error, cx: &mut Context<Self>) {
        log::error!("{error:#}");
        let message: SharedString = tr!(
            "The drawing did not work: {error}",
            error = error_text(error)
        )
        .into();
        let tab = self.tab.clone();
        cx.defer(move |cx| {
            tab.update(cx, |tab, cx| {
                tab.notice = Some(message);
                cx.notify();
            })
            .log_err();
        });
    }

    pub(crate) fn count(&self) -> usize {
        self.notes.len()
    }

    #[cfg(test)]
    pub(crate) fn text_of(&self, index: usize, cx: &App) -> String {
        self.notes[index].text.read(cx).text(cx)
    }

    fn set_picking(&mut self, picking: bool, cx: &mut Context<Self>) {
        self.picking = picking;
        cx.notify();
    }

    /// Starts a note on `element`, with the keyboard in it to `write_now`;
    /// false when there is no room for another, or one with its id: a page can
    /// have a say in those.
    fn add(
        &mut self,
        element: PickedElement,
        is_pictured: bool,
        write_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.notes.len() >= MAX_NOTES || self.ids().contains(&element.id) {
            return false;
        }
        let text = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 8, window, cx);
            editor.set_translated_placeholder_text(mark("What should change here?"), window, cx);
            editor
        });
        if write_now {
            window.focus(&text.focus_handle(cx), cx);
        }
        self.notes.push(DesignNote {
            element,
            text,
            picture: None,
            drawing: None,
            is_pictured,
            is_given: false,
        });
        cx.notify();
        true
    }

    /// Gives the picture back when its note is gone.
    fn set_picture(
        &mut self,
        id: u32,
        picture: Option<NotePicture>,
        cx: &mut Context<Self>,
    ) -> Option<NotePicture> {
        let Some(note) = self.notes.iter_mut().find(|note| note.element.id == id) else {
            return picture;
        };
        note.is_pictured = false;
        note.picture = picture;
        cx.notify();
        None
    }

    /// A note sent now would go without its picture.
    fn awaits_picture(&self) -> bool {
        self.notes.iter().any(|note| note.is_pictured)
    }

    fn forget(&mut self, ids: &[u32], cx: &mut Context<Self>) {
        let (forgotten, kept) = std::mem::take(&mut self.notes)
            .into_iter()
            .partition::<Vec<_>, _>(|note| ids.contains(&note.element.id));
        self.notes = kept;
        for note in forgotten {
            note.let_go(cx);
        }
        cx.notify();
        // The numbers on the page are read from here, which is being updated.
        let tab = self.tab.clone();
        cx.defer(move |cx| {
            tab.update(cx, |tab, cx| {
                tab.show_picked(cx);
                cx.notify();
            })
            .ok();
        });
    }

    fn ids(&self) -> Vec<u32> {
        self.notes.iter().map(|note| note.element.id).collect()
    }

    /// The notes with their pictures' paths as they are on this machine.
    fn for_prompt(&self, cx: &App) -> (Vec<NoteForPrompt>, Vec<Option<PathBuf>>) {
        self.notes
            .iter()
            .map(|note| {
                let path = note.picture.as_ref().map(|picture| picture.path.clone());
                let note = NoteForPrompt {
                    text: note.text.read(cx).text(cx),
                    element: note.element.clone(),
                    picture: path
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                };
                (note, path)
            })
            .unzip()
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let (notes, _) = self.for_prompt(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(design_prompt(&notes)));
        for note in &mut self.notes {
            note.is_given = true;
        }
    }

    /// Puts the notes at the input of this workspace's running agent, and lets
    /// go of them only once they are there.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        if self.notes.is_empty()
            || self.sending
            || self.awaits_picture()
            || !prompt_to_agent::has_running_agent(&workspace, cx)
        {
            return;
        }
        let ids = self.ids();
        let (_, pictures) = self.for_prompt(cx);
        let project = workspace.read(cx).project().clone();
        let pictures = prompt_to_agent::paths_for_agents(&project, pictures, cx);
        self.sending = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let pictures: HashMap<_, _> = ids.iter().copied().zip(pictures.await).collect();
            // Read only now: the user may have gone on writing meanwhile.
            let (mut notes, _) = this.read_with(cx, |this, cx| this.for_prompt(cx))?;
            notes.retain_mut(|note| {
                let picture = pictures.get(&note.element.id);
                note.picture = picture.cloned().flatten();
                picture.is_some()
            });
            // Every one of them may have been removed meanwhile.
            let sent = if notes.is_empty() {
                Ok(false)
            } else {
                let prompt = design_prompt(&notes);
                cx.update(|window, cx| {
                    prompt_to_agent::send_prompt_to_agent(&workspace, &prompt, window, cx)
                })
            };
            this.update(cx, |this, cx| {
                this.sending = false;
                if matches!(sent, Ok(true)) {
                    for note in &mut this.notes {
                        note.is_given |= ids.contains(&note.element.id);
                    }
                    this.forget(&ids, cx);
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn render_note(
        &self,
        index: usize,
        note: &DesignNote,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let id = note.element.id;
        let location = note.element.location();
        v_flex()
            .p_2()
            .gap_1p5()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .px_1()
                            .rounded_full()
                            .bg(cx.theme().status().info)
                            .flex()
                            .justify_center()
                            .child(
                                Label::new((index + 1).to_string())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Custom(gpui::white())),
                            ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(note.element.label())
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .when(has_workspace && note.picture.is_some(), |this| {
                        this.child(
                            IconButton::new(("browser-note-draw", index), IconName::Pencil)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .disabled(self.sending || note.is_pictured)
                                .tooltip(Tooltip::text(t("Draw on the Picture")))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.draw(id, window, cx)
                                })),
                        )
                    })
                    .child(
                        IconButton::new(("browser-note-remove", index), IconName::Trash)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(t("Remove Note")))
                            .on_click(
                                cx.listener(move |this, _, _window, cx| this.forget(&[id], cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .id(("browser-note-location", index))
                    .min_w_0()
                    .child(
                        Label::new(location.clone())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .tooltip(Tooltip::text(location)),
            )
            .when_some(note.picture.as_ref(), |this, picture| {
                this.child(
                    div()
                        .p_1()
                        .rounded_sm()
                        .bg(colors.element_background)
                        .flex()
                        .justify_center()
                        .child(
                            img(picture.image.clone())
                                .max_w_full()
                                .max_h(px(110.))
                                .object_fit(gpui::ObjectFit::ScaleDown),
                        ),
                )
            })
            .child(
                div()
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border_variant)
                    .bg(colors.editor_background)
                    .child(note.text.clone()),
            )
            .into_any_element()
    }
}

impl Render for DesignNotes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_workspace = Workspace::for_window(window, cx).is_some();
        let none = self.notes.is_empty();
        let full = self.notes.len() >= MAX_NOTES;
        let hint = if full {
            t("Send or remove some notes first")
        } else if self.picking {
            t("Click an element on the page")
        } else {
            t("Picking is off")
        };
        v_flex()
            .size_full()
            .child(
                toolbar(cx)
                    .child(
                        IconButton::new("browser-notes-pick", IconName::Crosshair)
                            .icon_size(IconSize::Small)
                            .toggle_state(self.picking)
                            .tooltip(|_window, cx| {
                                Tooltip::for_action(t("Pick Elements"), &ToggleDesignMode, cx)
                            })
                            .on_click({
                                let tab = self.tab.clone();
                                move |_, window, cx| {
                                    tab.update(cx, |tab, cx| tab.toggle_design_mode(window, cx))
                                        .ok();
                                }
                            }),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(hint)
                                .size(LabelSize::Small)
                                .color(if full { Color::Warning } else { Color::Muted })
                                .truncate(),
                        ),
                    )
                    .child(
                        IconButton::new("browser-notes-copy", IconName::Copy)
                            .icon_size(IconSize::Small)
                            .disabled(none)
                            .tooltip(Tooltip::text(t("Copy Notes")))
                            .on_click(cx.listener(|this, _, _window, cx| this.copy(cx))),
                    )
                    .child(
                        IconButton::new("browser-notes-clear", IconName::Trash)
                            .icon_size(IconSize::Small)
                            .disabled(none || self.sending)
                            .tooltip(Tooltip::text(t("Remove All Notes")))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                let ids = this.ids();
                                this.forget(&ids, cx)
                            })),
                    ),
            )
            .child(if none {
                empty_state(
                    IconName::Crosshair,
                    t("No notes yet"),
                    Some(if has_workspace {
                        t("Pick an element, say what should change, and send it to an agent.")
                    } else {
                        t("Pick an element, say what should change, and copy the notes for an agent.")
                    }),
                )
                .into_any_element()
            } else {
                v_flex()
                    .id("browser-notes")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(
                        self.notes
                            .iter()
                            .enumerate()
                            .map(|(index, note)| self.render_note(index, note, has_workspace, cx))
                            .collect::<Vec<_>>(),
                    )
                    .into_any_element()
            })
            .when(!none && has_workspace, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .p_2()
                        .justify_end()
                        .border_t_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(
                            Button::new("browser-notes-send", t("Send to Agent"))
                                .style(ButtonStyle::Filled)
                                .label_size(LabelSize::Small)
                                .start_icon(Icon::new(IconName::Send).size(IconSize::XSmall))
                                .disabled(self.sending || self.awaits_picture())
                                .tooltip(Tooltip::text(
                                    t("Put the notes at the agent's input, for you to read over and send"),
                                ))
                                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                        ),
                )
            })
    }
}
