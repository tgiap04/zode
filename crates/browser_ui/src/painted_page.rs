//! A page the tab draws itself, from pictures a browser with no window makes of
//! it. Where the system gives apps no webview, this is what a tab shows: it
//! hands the page its mouse, keys and text, and puts up in Zode what the page
//! would have opened in a window of its own.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use editor::Editor;
use futures::channel::oneshot;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Corners, CursorStyle, DismissEvent,
    DispatchPhase, Entity, FocusHandle, Focusable as _, Hitbox, HitboxBehavior, InputHandler,
    KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathPromptOptions, Pixels, Point, RenderImage, ScrollWheelEvent, Subscription, Task,
    UTF16Selection, WeakEntity, Window, anchored, canvas, deferred, http_client::Url, point, px,
    size,
};
use headless_chromium::{
    Dialog, DialogKind, KeyInput, Modifiers, MouseButton as PageButton, MouseInput, MouseKind,
    SelectMenu, WheelInput,
};
use i18n::{error_text, t, tr};
use ui::{ContextMenu, ContextMenuEntry, IconPosition, prelude::*};
use util::ResultExt as _;

use crate::{
    browser_view::BrowserView, browser_view_render::page_bar, browser_viewport::viewport_bounds,
};

/// How far one line of a wheel's turn scrolls; three to a notch, as browsers do.
const WHEEL_LINE: Pixels = px(40.);

/// The page's side of being drawn by its tab.
pub(crate) trait PaintedPage {
    /// The newest picture, or none before the first.
    fn picture(&self) -> Option<Arc<RenderImage>>;
    /// How many of the screen's pixels one of the tab's takes up.
    fn set_scale_factor(&self, scale_factor: f32);
    fn send(&self, input: PageInput);
    /// What the page puts on the clipboard for this, if anything. A cut takes
    /// it out of the page in the same step.
    fn copy(&self, cut: bool) -> oneshot::Receiver<Result<Option<String>>>;
    fn answer_dialog(&self, accept: bool, text: Option<&str>);
    /// Gives the file field that asked as `chooser` its files. Every field
    /// that asked is answered, with none when the user chose none: the page
    /// view has one field asking at a time, and takes the next only after. Of
    /// an answer with no files the browser hears nothing.
    fn choose_files(&self, chooser: u64, files: Vec<PathBuf>);
    /// Picks from the select that opened last, or closes it as it was.
    fn choose_option(&self, index: Option<usize>);
}

/// Positions are in the page's own pixels.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) enum PageInput {
    Mouse(MouseInput),
    Wheel(WheelInput),
    Key(KeyInput),
    /// Text that no key stands for, from an input method.
    Text(String),
    Paste(String),
    /// What an input method shows of a word being typed; empty when it is
    /// given up.
    Composing(String),
}

/// What only a page drawn by its tab tells it.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PaintedEvent {
    NewPicture,
    Cursor(CursorStyle),
    Dialog(Dialog),
    Select(SelectMenu),
    FileChooser {
        id: u64,
        multiple: bool,
    },
    /// Something the user asked of the page was not done.
    Failed(String),
    /// The page closed itself.
    Closed,
    /// The page crashed, or its browser ended.
    Gone,
}

/// How long after a press on the page a pick is still taken to be its.
pub(crate) const PICK_AFTER_PRESS: Duration = Duration::from_secs(2);

/// What the tab keeps for a page it draws.
#[derive(Default)]
pub(crate) struct Painting {
    picture: Option<Arc<RenderImage>>,
    cursor: CursorStyle,
    /// The buttons held since they went down on the page, as the DOM counts
    /// them: a drag goes on outside of it.
    held: u8,
    /// Where the page was last clicked, which is where an input method's
    /// window goes: the page does not say where its caret is.
    clicked: Point<Pixels>,
    composing: Option<String>,
    dialog: Option<OpenDialog>,
    select: Option<OpenSelect>,
    /// What this page put on the clipboard last.
    copied: Option<String>,
    /// When the left button last went down on the page, until a pick is
    /// taken to follow it.
    pressed_at: Option<Instant>,
    /// The system is asking which files the page gets. Its answer is for
    /// this page alone, and goes with it.
    pub(crate) choosing_files: Option<Task<()>>,
}

struct OpenDialog {
    dialog: Dialog,
    answer: Option<Entity<Editor>>,
}

struct OpenSelect {
    menu: Entity<ContextMenu>,
    /// Kept apart: the menu cannot be asked for it while it runs an entry.
    focus: FocusHandle,
    position: Point<Pixels>,
    _dismissed: Subscription,
}

impl Painting {
    /// Lets go of what belonged to a page that is gone.
    pub(crate) fn clear(&mut self, cx: &mut App) {
        if let Some(picture) = std::mem::take(self).picture {
            // A window being updated is out of reach until the update is over.
            cx.defer(move |cx| cx.drop_image(picture, None));
        }
    }

    #[cfg(test)]
    pub(crate) fn picture(&self) -> Option<&Arc<RenderImage>> {
        self.picture.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn dialog(&self) -> Option<(&Dialog, Option<&Entity<Editor>>)> {
        let open = self.dialog.as_ref()?;
        Some((&open.dialog, open.answer.as_ref()))
    }

    #[cfg(test)]
    pub(crate) fn select(&self) -> Option<&Entity<ContextMenu>> {
        self.select.as_ref().map(|select| &select.menu)
    }
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        // The page never sees these: they go back and forward.
        MouseButton::Navigate(_) => 0,
    }
}

fn page_button(button: MouseButton) -> PageButton {
    match button {
        MouseButton::Left => PageButton::Left,
        MouseButton::Right => PageButton::Right,
        MouseButton::Middle => PageButton::Middle,
        MouseButton::Navigate(gpui::NavigationDirection::Back) => PageButton::Back,
        MouseButton::Navigate(gpui::NavigationDirection::Forward) => PageButton::Forward,
    }
}

fn page_modifiers(modifiers: gpui::Modifiers) -> Modifiers {
    Modifiers {
        alt: modifiers.alt,
        control: modifiers.control,
        meta: modifiers.platform,
        shift: modifiers.shift,
    }
}

/// A key press as the page is told of it, or the text alone where a key made
/// more than one character, as a compose key does.
fn page_key(keystroke: &Keystroke, down: bool, repeat: bool) -> PageInput {
    let modifiers = keystroke.modifiers;
    let command = modifiers.control || modifiers.alt || modifiers.platform;
    let typed = keystroke.key_char.as_ref().filter(|_| !command);
    if let Some(typed) = typed
        && typed.chars().count() > 1
        && down
    {
        return PageInput::Text(typed.clone());
    }
    let key = match keystroke.key.as_str() {
        "enter" => "Enter",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "escape" => "Escape",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "menu" => "ContextMenu",
        "space" => " ",
        other => typed.map_or(other, String::as_str),
    };
    let mut key = key.to_string();
    let is_function = key
        .strip_prefix('f')
        .is_some_and(|number| number.parse::<u8>().is_ok());
    if is_function || (typed.is_none() && modifiers.shift && key.chars().count() == 1) {
        key = key.to_uppercase();
    }
    // Enter and Tab are keys to a page, not characters.
    let text = typed
        .filter(|typed| down && !typed.chars().any(char::is_control))
        .cloned();
    PageInput::Key(KeyInput {
        down,
        key,
        text,
        repeat,
        modifiers: page_modifiers(modifiers),
    })
}

/// The pointer for what the page's CSS asks for.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn cursor_style(css: &str) -> CursorStyle {
    match css {
        "pointer" => CursorStyle::PointingHand,
        "text" => CursorStyle::IBeam,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "crosshair" | "cell" => CursorStyle::Crosshair,
        "grab" => CursorStyle::OpenHand,
        "grabbing" | "move" | "all-scroll" => CursorStyle::ClosedHand,
        "not-allowed" | "no-drop" => CursorStyle::OperationNotAllowed,
        "context-menu" => CursorStyle::ContextualMenu,
        "alias" => CursorStyle::DragLink,
        "copy" => CursorStyle::DragCopy,
        "e-resize" => CursorStyle::ResizeRight,
        "w-resize" => CursorStyle::ResizeLeft,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "ew-resize" => CursorStyle::ResizeLeftRight,
        "ns-resize" => CursorStyle::ResizeUpDown,
        "nwse-resize" | "nw-resize" | "se-resize" => CursorStyle::ResizeUpLeftDownRight,
        "nesw-resize" | "ne-resize" | "sw-resize" => CursorStyle::ResizeUpRightDownLeft,
        "col-resize" => CursorStyle::ResizeColumn,
        "row-resize" => CursorStyle::ResizeRow,
        _ => CursorStyle::Arrow,
    }
}

impl BrowserView {
    fn with_painted_page(&self, call: impl FnOnce(&dyn PaintedPage)) {
        self.with_page(|page| {
            if let Some(painted) = page.painted() {
                call(painted);
            }
        });
    }

    fn send_to_page(&self, input: PageInput) {
        self.with_painted_page(|page| page.send(input));
    }

    pub(crate) fn painted_event(
        &mut self,
        event: PaintedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaintedEvent::NewPicture => {
                let mut newest = None;
                self.with_painted_page(|page| newest = page.picture());
                if let Some(newest) = newest
                    && let Some(old) = self.painting.picture.replace(newest.clone())
                    && old != newest
                {
                    cx.drop_image(old, Some(window));
                }
            }
            PaintedEvent::Cursor(cursor) => self.painting.cursor = cursor,
            PaintedEvent::Dialog(dialog) => self.open_dialog(dialog, window, cx),
            PaintedEvent::Select(select) => self.open_select(select, window, cx),
            PaintedEvent::FileChooser { id, multiple } => self.ask_for_files(id, multiple, cx),
            PaintedEvent::Failed(reason) => self.notice = Some(reason.into()),
            PaintedEvent::Closed => self.page_closed(cx),
            PaintedEvent::Gone => self.page_gone(cx),
        }
    }

    fn open_dialog(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        let answer = (dialog.kind == DialogKind::Prompt).then(|| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(dialog.default_text.as_str(), window, cx);
                // As browsers do, to be typed over.
                editor.select_all(&editor::actions::SelectAll, window, cx);
                editor
            })
        });
        // Only from the page itself: a tab in the background, or someone
        // typing elsewhere, keeps what it has.
        if self.page_focus.is_focused(window)
            && let Some(answer) = &answer
        {
            window.focus(&answer.focus_handle(cx), cx);
        }
        self.painting.dialog = Some(OpenDialog { dialog, answer });
    }

    /// The page went to another address, and what it had open went with it, but
    /// for its question whether to leave: that one it still waits for.
    pub(crate) fn close_page_popups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = self
            .painting
            .dialog
            .take_if(|open| open.dialog.kind != DialogKind::BeforeUnload);
        let select = self.painting.select.take();
        let had_focus = dialog
            .and_then(|open| open.answer)
            .is_some_and(|answer| answer.focus_handle(cx).is_focused(window))
            || select.is_some_and(|select| select.focus.contains_focused(window, cx));
        if had_focus {
            window.focus(&self.page_focus, cx);
        }
    }

    pub(crate) fn answer_dialog(
        &mut self,
        accept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.painting.dialog.take() else {
            return;
        };
        let text = open.answer.as_ref().map(|answer| answer.read(cx).text(cx));
        self.with_painted_page(|page| page.answer_dialog(accept, text.as_deref()));
        if let Some(answer) = open.answer
            && answer.focus_handle(cx).is_focused(window)
        {
            window.focus(&self.page_focus, cx);
        }
        cx.notify();
    }

    /// What the page asks or says, in a bar above it: it waits for the answer,
    /// and nothing else in the window has to.
    pub(crate) fn render_page_dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let OpenDialog { dialog, answer } = self.painting.dialog.as_ref()?;
        let (text, yes, no) = match dialog.kind {
            DialogKind::Alert => (dialog.message.clone(), t("OK"), None),
            DialogKind::Confirm | DialogKind::Prompt => {
                (dialog.message.clone(), t("OK"), Some(t("Cancel")))
            }
            DialogKind::BeforeUnload => (
                t("Leave this page? What you entered may not be saved.").to_string(),
                t("Leave"),
                Some(t("Stay")),
            ),
        };
        // The words are the page's, and must not pass for Zode's.
        let asker = Url::parse(&dialog.url)
            .ok()
            .and_then(|url| Some(url.host_str()?.to_string()))
            .unwrap_or_else(|| t("This page").to_string());
        Some(
            page_bar(cx)
                .h_auto()
                .min_h_8()
                .py_1()
                .debug_selector(|| "browser-page-dialog".into())
                .key_context("BrowserPageDialog")
                .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.answer_dialog(true, window, cx)
                }))
                .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                    this.answer_dialog(false, window, cx)
                }))
                .child(Icon::new(IconName::Info).size(IconSize::Small))
                .child(
                    Label::new(tr!("{asker} says:", asker))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    div()
                        .id("browser-page-dialog-text")
                        .flex_1()
                        .min_w_0()
                        .max_h_32()
                        .overflow_y_scroll()
                        .child(Label::new(text).size(LabelSize::Small)),
                )
                .children(answer.clone().map(|answer| {
                    div()
                        .flex_1()
                        .px_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .bg(cx.theme().colors().editor_background)
                        .child(answer)
                }))
                .child(
                    Button::new("browser-page-dialog-yes", yes)
                        .style(ButtonStyle::Filled)
                        .label_size(LabelSize::Small)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.answer_dialog(true, window, cx)),
                        ),
                )
                .children(no.map(|no| {
                    Button::new("browser-page-dialog-no", no)
                        .label_size(LabelSize::Small)
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.answer_dialog(false, window, cx)
                            }),
                        )
                })),
        )
    }

    fn open_select(&mut self, select: SelectMenu, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.page_bounds_now() else {
            self.with_painted_page(|page| page.choose_option(None));
            return;
        };
        let zoom = self.zoom as f32;
        let position = page.origin
            + point(
                px(select.x as f32 * zoom),
                px((select.y + select.height) as f32 * zoom),
            );
        let tab = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            let mut group = None;
            for (index, option) in select.options.into_iter().enumerate() {
                if option.group != group {
                    menu = match &option.group {
                        Some(name) => menu.header(name.clone()),
                        None => menu.separator(),
                    };
                    group = option.group;
                }
                let tab = tab.clone();
                menu = menu.item(
                    ContextMenuEntry::new(option.label)
                        .toggleable(IconPosition::Start, select.selected == Some(index))
                        .disabled(option.disabled)
                        .handler(move |window, cx| {
                            tab.update(cx, |tab, cx| tab.close_select(Some(index), window, cx))
                                .ok();
                        }),
                );
            }
            menu
        });
        let focus = menu.focus_handle(cx);
        window.focus(&focus, cx);
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.close_select(None, window, cx)
        });
        self.painting.select = Some(OpenSelect {
            menu,
            focus,
            position,
            _dismissed: dismissed,
        });
    }

    fn close_select(&mut self, chosen: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(select) = self.painting.select.take() else {
            return;
        };
        self.with_painted_page(|page| page.choose_option(chosen));
        if select.focus.contains_focused(window, cx) {
            window.focus(&self.page_focus, cx);
        }
        cx.notify();
    }

    /// Whether the user has just pressed on the page, which a pick of theirs
    /// follows: once for each press. A page's script can have the picker say
    /// that something was picked. A page whose presses the tab does not see is
    /// taken at its word.
    pub(crate) fn pressed_for_a_pick(&mut self, cx: &App) -> bool {
        let mut sees_presses = false;
        self.with_painted_page(|_| sees_presses = true);
        if !sees_presses {
            return true;
        }
        let now = cx.background_executor().now();
        self.painting
            .pressed_at
            .take()
            .is_some_and(|pressed_at| now.saturating_duration_since(pressed_at) <= PICK_AFTER_PRESS)
    }

    fn ask_for_files(&mut self, chooser: u64, multiple: bool, cx: &mut Context<Self>) {
        // One at a time, as one click opens one window: a page can ask as
        // often as it likes, and each of the system's windows lies over Zode.
        if self.painting.choosing_files.is_some() {
            self.with_painted_page(|page| page.choose_files(chooser, Vec::new()));
            return;
        }
        let asked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            show_hidden: false,
            prompt: None,
        });
        self.painting.choosing_files = Some(cx.spawn(async move |this, cx| {
            // A dialog that went without an answer chose nothing.
            let answer = asked.await.unwrap_or(Ok(None));
            this.update(cx, |this, cx| this.files_chosen(chooser, answer, cx))
                .ok();
        }));
    }

    /// Answers the field that asked, however its dialog ended: until then the
    /// page view takes no other field's request.
    pub(crate) fn files_chosen(
        &mut self,
        chooser: u64,
        answer: Result<Option<Vec<PathBuf>>>,
        cx: &mut Context<Self>,
    ) {
        self.painting.choosing_files = None;
        let files = match answer {
            Ok(files) => files.unwrap_or_default(),
            Err(error) => {
                self.notice = Some(error_text(&error).into());
                cx.notify();
                Vec::new()
            }
        };
        self.with_painted_page(|page| page.choose_files(chooser, files));
    }

    fn position_in_page(&self, position: Point<Pixels>, page: Bounds<Pixels>) -> (f64, f64) {
        let inside = position - page.origin;
        (
            f64::from(inside.x) / self.zoom,
            f64::from(inside.y) / self.zoom,
        )
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, page: Bounds<Pixels>, cx: &App) {
        self.painting.held |= button_bit(event.button);
        self.painting.clicked = event.position;
        if event.button == MouseButton::Left {
            self.painting.pressed_at = Some(cx.background_executor().now());
        }
        let (x, y) = self.position_in_page(event.position, page);
        self.send_to_page(PageInput::Mouse(MouseInput {
            kind: MouseKind::Down,
            x,
            y,
            button: page_button(event.button),
            buttons: self.painting.held,
            click_count: event.click_count as u32,
            modifiers: page_modifiers(event.modifiers),
        }));
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, page: Bounds<Pixels>) {
        self.painting.held &= !button_bit(event.button);
        let (x, y) = self.position_in_page(event.position, page);
        self.send_to_page(PageInput::Mouse(MouseInput {
            kind: MouseKind::Up,
            x,
            y,
            button: page_button(event.button),
            buttons: self.painting.held,
            click_count: event.click_count as u32,
            modifiers: page_modifiers(event.modifiers),
        }));
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, page: Bounds<Pixels>) {
        // A button let go of outside the window is never heard of.
        if event.pressed_button.is_none() {
            self.painting.held = 0;
        }
        let (x, y) = self.position_in_page(event.position, page);
        self.send_to_page(PageInput::Mouse(MouseInput {
            kind: MouseKind::Move,
            x,
            y,
            button: event.pressed_button.map_or(PageButton::None, page_button),
            buttons: self.painting.held,
            click_count: 0,
            modifiers: page_modifiers(event.modifiers),
        }));
    }

    fn wheel_turned(
        &mut self,
        event: &ScrollWheelEvent,
        page: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(WHEEL_LINE);
        if event.modifiers.control {
            if delta.y > px(0.) {
                self.zoom_in(cx);
            } else if delta.y < px(0.) {
                self.zoom_out(cx);
            }
            return;
        }
        let (x, y) = self.position_in_page(event.position, page);
        self.send_to_page(PageInput::Wheel(WheelInput {
            x,
            y,
            delta_x: 0. - f64::from(delta.x),
            delta_y: 0. - f64::from(delta.y),
            modifiers: page_modifiers(event.modifiers),
        }));
    }

    pub(crate) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A panel over the page has fields of its own.
        if !self.page_focus.is_focused(window) {
            return;
        }
        // Handled here, so that its text is not typed a second time.
        cx.stop_propagation();
        self.send_to_page(page_key(&event.keystroke, true, event.is_held));
        let Modifiers {
            control,
            alt: false,
            shift,
            ..
        } = page_modifiers(event.keystroke.modifiers)
        else {
            return;
        };
        match (event.keystroke.key.as_str(), control, shift) {
            // Held down, these would each have the page do it all over.
            ("c" | "insert", true, false) if !event.is_held => self.copy_selection(false, cx),
            ("x", true, false) | ("delete", false, true) if !event.is_held => {
                self.copy_selection(true, cx)
            }
            ("v", true, _) | ("insert", false, true) => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                if let Some(text) = text {
                    self.send_to_page(PageInput::Paste(text));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn key_up(&mut self, event: &KeyUpEvent, window: &Window) {
        if self.page_focus.is_focused(window) {
            self.send_to_page(page_key(&event.keystroke, false, false));
        }
    }

    /// Escape is a shortcut everywhere in a workspace, and pages close what
    /// they have open with it.
    pub(crate) fn escape_pressed(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.page_focus.is_focused(window) {
            self.send_to_page(page_key(
                &Keystroke {
                    key: "escape".into(),
                    ..Default::default()
                },
                true,
                false,
            ));
        } else {
            cx.propagate();
        }
    }

    /// A browser with no window has a clipboard of its own, which nothing else
    /// reads.
    fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let page = self.page();
        let Some(page) = page.as_ref().and_then(|page| page.painted()) else {
            return;
        };
        let copied = page.copy(cut);
        let before = cx.read_from_clipboard();
        cx.spawn(async move |this, cx| {
            // A page that closed meanwhile has nothing to give.
            let Ok(copied) = copied.await else {
                return;
            };
            this.update(cx, |this, cx| match copied {
                Ok(Some(text)) => {
                    // The page decides when it answers. What the user copied
                    // elsewhere since then is theirs to paste.
                    let now = cx.read_from_clipboard();
                    let is_own = now.as_ref().and_then(|item| item.text()) == this.painting.copied;
                    if now == before || (is_own && this.painting.copied.is_some()) {
                        this.painting.copied = Some(text.clone());
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    log::error!("copying from a page: {error:#}");
                    this.notice = Some(error_text(&error).into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn typed_text(&self, cx: &mut Context<Self>) -> TypedText {
        TypedText {
            tab: cx.weak_entity(),
        }
    }

    /// The page as its tab draws it, and what takes the user's input for it.
    pub(crate) fn render_painted_page(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.page().filter(|page| page.painted().is_some())?;
        if !self.shows_page() {
            return None;
        }
        let (viewport, rotated) = (self.viewport, self.rotated);
        let tab = cx.weak_entity();
        let focus = self.page_focus.clone();
        let (picture, cursor) = (self.painting.picture.clone(), self.painting.cursor);
        let select = self.painting.select.as_ref().map(|select| {
            deferred(
                anchored()
                    .position(select.position)
                    .child(select.menu.clone()),
            )
            .with_priority(1)
        });
        Some(
            div()
                .size_full()
                .absolute()
                .inset_0()
                .child(
                    canvas(
                        move |bounds, window, _| {
                            if let Some(painted) = page.painted() {
                                painted.set_scale_factor(window.scale_factor());
                            }
                            let bounds = viewport_bounds(bounds, viewport, rotated);
                            window.insert_hitbox(bounds, HitboxBehavior::Normal)
                        },
                        move |_, hitbox, window, cx| {
                            if let Some(picture) = picture {
                                window
                                    .paint_image(
                                        hitbox.bounds,
                                        Corners::default(),
                                        picture,
                                        0,
                                        false,
                                    )
                                    .log_err();
                            }
                            window.set_cursor_style(cursor, &hitbox);
                            let typed = TypedText { tab: tab.clone() };
                            window.handle_input(&focus, typed, cx);
                            listen_to_mouse(tab, hitbox, window);
                        },
                    )
                    .size_full(),
                )
                .children(select)
                .into_any_element(),
        )
    }
}

fn listen_to_mouse(tab: WeakEntity<BrowserView>, hitbox: Hitbox, window: &mut Window) {
    let page = hitbox.bounds;
    window.on_mouse_event({
        let (tab, hitbox) = (tab.clone(), hitbox.clone());
        move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                // The page goes through its own history, not the pane too.
                if matches!(event.button, MouseButton::Navigate(_)) {
                    cx.stop_propagation();
                }
                tab.update(cx, |tab, cx| tab.mouse_down(event, page, cx))
                    .ok();
            }
        }
    });
    window.on_mouse_event({
        let (tab, hitbox) = (tab.clone(), hitbox.clone());
        move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            tab.update(cx, |tab, _| {
                if hitbox.is_hovered(window) || tab.painting.held != 0 {
                    tab.mouse_up(event, page);
                }
            })
            .ok();
        }
    });
    window.on_mouse_event({
        let (tab, hitbox) = (tab.clone(), hitbox.clone());
        move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            tab.update(cx, |tab, _| {
                if hitbox.is_hovered(window) || tab.painting.held != 0 {
                    tab.mouse_moved(event, page);
                }
            })
            .ok();
        }
    });
    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
        if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
            tab.update(cx, |tab, cx| tab.wheel_turned(event, page, cx))
                .ok();
        }
    });
}

/// Takes text from an input method, such as one for Vietnamese or Japanese.
/// The page keeps its text to itself, so there is none to answer with.
pub(crate) struct TypedText {
    tab: WeakEntity<BrowserView>,
}

impl InputHandler for TypedText {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &mut self,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        self.tab
            .read_with(cx, |tab, _| {
                let composing = tab.painting.composing.as_ref()?;
                Some(0..composing.encode_utf16().count())
            })
            .ok()
            .flatten()
    }

    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut App,
    ) {
        self.tab
            .update(cx, |tab, _| {
                let was_composing = tab.painting.composing.take().is_some();
                if !text.is_empty() {
                    tab.send_to_page(PageInput::Text(text.to_string()));
                } else if was_composing {
                    tab.send_to_page(PageInput::Composing(String::new()));
                }
            })
            .ok();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut App,
    ) {
        self.tab
            .update(cx, |tab, _| {
                tab.painting.composing = (!text.is_empty()).then(|| text.to_string());
                tab.send_to_page(PageInput::Composing(text.to_string()));
            })
            .ok();
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        // The word stays as it was last shown.
        self.tab
            .update(cx, |tab, _| {
                if let Some(text) = tab.painting.composing.take() {
                    tab.send_to_page(PageInput::Text(text));
                }
            })
            .ok();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let (clicked, page) = self
            .tab
            .read_with(cx, |tab, _| (tab.painting.clicked, tab.page_bounds_now()))
            .ok()?;
        let page = page?;
        let caret = if page.contains(&clicked) {
            clicked
        } else {
            page.origin
        };
        Some(Bounds::new(caret, size(px(1.), px(20.))))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}
