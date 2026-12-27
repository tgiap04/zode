//! A platform whose windows exist only in memory, for running an app on a
//! machine nobody sits at.
//!
//! What has nothing to do with a screen -- the executors, the text system, the
//! credential store -- comes from the platform of the operating system. The rest
//! never reaches it: on macOS so much as asking `NSApplication` for its
//! appearance needs a window server, which a login over SSH does not have.

use crate::{
    Action, AnyWindowHandle, AtlasKey, AtlasTextureId, AtlasTile, BackgroundExecutor, Bounds,
    Capslock, ClipboardItem, CursorStyle, DevicePixels, DispatchEventResult, ForegroundExecutor,
    GpuSpecs, Keymap, Menu, MenuItem, Modifiers, PathPromptOptions, Pixels, Platform,
    PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTextSystem, PlatformWindow, Point, PromptButton, PromptLevel,
    RequestFrameOptions, Scene, Size, SystemWakeLock, Task, ThermalState, TileId, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowParams, size,
};
use anyhow::Result;
use futures::channel::oneshot;
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

/// How often a window that changed is laid out again. Nobody watches, but
/// layout is what gives a terminal its size, so it cannot be left out.
const FRAME_INTERVAL: Duration = Duration::from_millis(250);

/// A [`Platform`] that opens no window on any screen.
///
/// Every question a window would ask is refused, since nobody is there to
/// answer it: see [`refusal`].
pub struct WindowlessPlatform {
    inner: Rc<dyn Platform>,
    quit: Rc<RefCell<Option<Box<dyn FnMut()>>>>,
    clipboard: RefCell<Option<ClipboardItem>>,
}

impl WindowlessPlatform {
    /// Wraps the operating system's platform, which must have been made for
    /// running headless.
    pub fn new(inner: Rc<dyn Platform>) -> Self {
        Self {
            inner,
            quit: Rc::default(),
            clipboard: RefCell::default(),
        }
    }
}

/// The answer that turns `answers` down, `None` when none of them does. The
/// question is then dropped, which whoever asked sees as no answer.
fn refusal(answers: &[PromptButton]) -> Option<usize> {
    answers.iter().position(PromptButton::is_cancel)
}

impl Platform for WindowlessPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        self.inner.background_executor()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.inner.foreground_executor()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.inner.text_system()
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        self.inner.run(on_finish_launching);
    }

    fn quit(&self) {
        // Later, because whoever asks to quit is still using the app.
        let on_quit = self.quit.clone();
        #[cfg(not(target_os = "macos"))]
        let inner = self.inner.clone();
        self.foreground_executor()
            .spawn(async move {
                let callback = on_quit.borrow_mut().take();
                if let Some(mut callback) = callback {
                    callback();
                }
                // `NSApplication` is what the macOS platform quits with.
                #[cfg(target_os = "macos")]
                exit_process();
                #[cfg(not(target_os = "macos"))]
                inner.quit();
            })
            .detach();
    }

    fn restart(&self, _binary_path: Option<PathBuf>) {
        log::error!("a restart was asked for and not made: this app is run by hand");
    }

    fn activate(&self, _ignoring_other_apps: bool) {}
    fn hide(&self) {}
    fn hide_other_apps(&self) {}
    fn unhide_other_apps(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        Vec::new()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        None
    }

    fn open_window(
        &self,
        _handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        Ok(Box::new(WindowlessWindow::new(
            params.bounds,
            self.background_executor(),
            self.foreground_executor(),
        )))
    }

    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }

    fn open_url(&self, _url: &str) {
        // Not which: a link can carry a sign-in.
        log::warn!("a link was not opened: there is no screen to open it on");
    }

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn register_url_scheme(&self, _scheme: &str) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn prompt_for_paths(
        &self,
        _options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        log::warn!("a question for a file was refused: there is no screen to ask on");
        answered(Ok(None))
    }

    fn prompt_for_new_path(
        &self,
        _directory: &Path,
        _suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        log::warn!("a question for a file name was refused: there is no screen to ask on");
        answered(Ok(None))
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        false
    }

    fn reveal_path(&self, _path: &Path) {}
    fn open_with_system(&self, _path: &Path) {}

    fn on_quit(&self, callback: Box<dyn FnMut()>) {
        *self.quit.borrow_mut() = Some(callback);
    }

    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}
    fn set_menus(&self, _menus: Vec<Menu>, _keymap: &Keymap) {}
    fn set_dock_menu(&self, _menu: Vec<MenuItem>, _keymap: &Keymap) {}
    fn on_app_menu_action(&self, _callback: Box<dyn FnMut(&dyn Action)>) {}
    fn on_will_open_app_menu(&self, _callback: Box<dyn FnMut()>) {}
    fn on_validate_app_menu_command(&self, _callback: Box<dyn FnMut(&dyn Action) -> bool>) {}

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn on_thermal_state_change(&self, _callback: Box<dyn FnMut()>) {}

    fn keep_system_awake(&self, reason: &str) -> Option<SystemWakeLock> {
        self.inner.keep_system_awake(reason)
    }

    fn can_keep_system_awake(&self) -> bool {
        self.inner.can_keep_system_awake()
    }

    fn on_battery(&self) -> Option<bool> {
        self.inner.on_battery()
    }

    fn compositor_name(&self) -> &'static str {
        "windowless"
    }

    fn app_path(&self) -> Result<PathBuf> {
        self.inner.app_path()
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        self.inner.path_for_auxiliary_executable(name)
    }

    fn set_cursor_style(&self, _style: CursorStyle) {}

    fn should_auto_hide_scrollbars(&self) -> bool {
        false
    }

    // The clipboard of whoever is logged in to the machine is not this app's to
    // read or replace, so it keeps one of its own.
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.clipboard.borrow().clone()
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        *self.clipboard.borrow_mut() = Some(item);
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn write_to_primary(&self, _item: ClipboardItem) {}

    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, _item: ClipboardItem) {}

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        self.inner.write_credentials(url, username, password)
    }

    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        self.inner.read_credentials(url)
    }

    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        self.inner.delete_credentials(url)
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_credentials_for_user(
        &self,
        url: &str,
        username: &str,
    ) -> Task<Result<Option<Vec<u8>>>> {
        self.inner.read_credentials_for_user(url, username)
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn delete_credentials_for_user(&self, url: &str, username: &str) -> Task<Result<()>> {
        self.inner.delete_credentials_for_user(url, username)
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        self.inner.keyboard_layout()
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.inner.keyboard_mapper()
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}

/// Ends the process the way `NSApplication` does once it has told the app.
#[cfg(target_os = "macos")]
fn exit_process() {
    // A test's process is not this platform's to end.
    #[cfg(not(test))]
    std::process::exit(0);
}

fn answered<T>(answer: T) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    // The receiver is right here, so the answer cannot be undeliverable.
    sender.send(answer).ok();
    receiver
}

#[derive(Default)]
struct WindowlessWindowState {
    request_frame: RefCell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,
    input_handler: RefCell<Option<PlatformInputHandler>>,
}

struct WindowlessWindow {
    bounds: Cell<Bounds<Pixels>>,
    background: Cell<WindowBackgroundAppearance>,
    state: Rc<WindowlessWindowState>,
    _frames: Task<()>,
}

impl WindowlessWindow {
    fn new(
        bounds: Bounds<Pixels>,
        background_executor: BackgroundExecutor,
        foreground_executor: ForegroundExecutor,
    ) -> Self {
        let state = Rc::<WindowlessWindowState>::default();
        let weak = Rc::downgrade(&state);
        let frames = foreground_executor.spawn(async move {
            loop {
                background_executor.timer(FRAME_INTERVAL).await;
                let Some(state) = weak.upgrade() else {
                    return;
                };
                let callback = state.request_frame.borrow_mut().take();
                if let Some(mut callback) = callback {
                    // Draws only if something changed.
                    callback(RequestFrameOptions::default());
                    state.request_frame.borrow_mut().get_or_insert(callback);
                }
            }
        });
        Self {
            bounds: Cell::new(bounds),
            background: Cell::new(WindowBackgroundAppearance::Opaque),
            state,
            _frames: frames,
        }
    }
}

impl HasWindowHandle for WindowlessWindow {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl HasDisplayHandle for WindowlessWindow {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl PlatformWindow for WindowlessWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds.get()
    }

    fn is_maximized(&self) -> bool {
        false
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.bounds.set(Bounds {
            size,
            ..self.bounds()
        });
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }

    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn mouse_position(&self) -> Point<Pixels> {
        Point::default()
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        *self.state.input_handler.borrow_mut() = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.state.input_handler.borrow_mut().take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        message: &str,
        _detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        log::warn!("a question was refused, with no screen to ask it on: {message}");
        let (sender, receiver) = oneshot::channel();
        if let Some(refusal) = refusal(answers) {
            // The receiver is right here, so the answer cannot be undeliverable.
            sender.send(refusal).ok();
        }
        Some(receiver)
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        false
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.background.get()
    }

    fn set_title(&mut self, _title: &str) {}

    fn set_background_appearance(&self, background: WindowBackgroundAppearance) {
        self.background.set(background);
    }

    fn minimize(&self) {}
    fn zoom(&self) {}
    fn toggle_fullscreen(&self) {}

    fn is_fullscreen(&self) -> bool {
        false
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        *self.state.request_frame.borrow_mut() = Some(callback);
    }

    fn on_input(&self, _callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}
    fn on_active_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}
    fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}
    fn on_resize(&self, _callback: Box<dyn FnMut(Size<Pixels>, f32)>) {}
    fn on_moved(&self, _callback: Box<dyn FnMut()>) {}
    fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}
    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }
    fn on_close(&self, _callback: Box<dyn FnOnce()>) {}
    fn on_appearance_changed(&self, _callback: Box<dyn FnMut()>) {}
    fn draw(&self, _scene: &Scene) {}

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        Arc::new(EmptyAtlas)
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    #[cfg(target_os = "windows")]
    fn get_raw_handle(&self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND::default()
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}
}

/// Says of every glyph and picture that it is there, without making or keeping
/// it: an app that runs for months must not collect what nobody will see.
struct EmptyAtlas;

impl PlatformAtlas for EmptyAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: &AtlasKey,
        _build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        Ok(Some(AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: key.texture_kind(),
            },
            tile_id: TileId(0),
            padding: 0,
            bounds: Bounds {
                origin: Point::default(),
                size: size(DevicePixels(1), DevicePixels(1)),
            },
        }))
    }

    fn remove(&self, _key: &AtlasKey) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        App, AppCell, AppContext as _, Context, Empty, InteractiveElement as _, IntoElement,
        ParentElement as _, Render, Styled as _, TestDispatcher, Window, WindowHandle,
        WindowOptions, canvas, div, px, svg,
    };
    use std::cell::Cell;

    fn app() -> (Rc<AppCell>, BackgroundExecutor) {
        let dispatcher = Arc::new(TestDispatcher::new(0));
        let background = BackgroundExecutor::new(dispatcher.clone());
        let foreground = ForegroundExecutor::new(dispatcher);
        let inner = crate::platform::TestPlatform::new(background.clone(), foreground);
        let app = App::new_app(
            Rc::new(WindowlessPlatform::new(inner)),
            Arc::new(()),
            Arc::new(http_client::BlockedHttpClient::new()),
        );
        (app, background)
    }

    fn open(app: &Rc<AppCell>) -> WindowHandle<Empty> {
        app.borrow_mut()
            .open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty))
            .expect("a window that is only in memory opens anywhere")
    }

    fn ask(app: &Rc<AppCell>, answers: &[PromptButton]) -> oneshot::Receiver<usize> {
        open(app)
            .update(&mut **app.borrow_mut(), |_, window, cx| {
                window.prompt(PromptLevel::Warning, "Go on?", None, answers, cx)
            })
            .expect("the window is open")
    }

    #[test]
    fn a_question_with_a_way_out_is_turned_down_at_once() {
        let (app, executor) = app();
        let mut answer = ask(
            &app,
            &[
                PromptButton::ok("Delete"),
                PromptButton::new("Keep a copy"),
                PromptButton::cancel("Cancel"),
            ],
        );
        executor.run_until_parked();
        assert_eq!(answer.try_recv(), Ok(Some(2)));
    }

    #[test]
    fn a_question_without_a_way_out_is_dropped_and_never_agreed_to() {
        let (app, executor) = app();
        let mut answer = ask(&app, &[PromptButton::ok("Delete")]);
        executor.run_until_parked();
        assert_eq!(answer.try_recv(), Err(oneshot::Canceled));
    }

    #[test]
    fn a_question_for_a_file_is_answered_with_none() {
        let (app, _) = app();
        let platform = app.borrow().platform.clone();
        let mut paths = platform.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            show_hidden: false,
            prompt: None,
        });
        assert!(matches!(paths.try_recv(), Ok(Some(Ok(None)))));
        let mut path = platform.prompt_for_new_path(Path::new("/"), None);
        assert!(matches!(path.try_recv(), Ok(Some(Ok(None)))));
    }

    struct Measured {
        width: Rc<Cell<Option<Pixels>>>,
        draws: Rc<Cell<usize>>,
    }

    impl Render for Measured {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.draws.set(self.draws.get() + 1);
            let width = self.width.clone();
            div()
                .id("measured")
                .size_full()
                .child("some text")
                .child(svg().path("missing.svg").size_4())
                .child(
                    canvas(
                        move |bounds, _, _| width.set(Some(bounds.size.width)),
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
        }
    }

    #[test]
    fn a_window_is_laid_out_when_it_changes_and_not_otherwise() {
        let (app, executor) = app();
        let width = Rc::new(Cell::new(None));
        let draws = Rc::new(Cell::new(0));
        let window = app
            .borrow_mut()
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(900.), px(600.)),
                    })),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| Measured {
                        width: width.clone(),
                        draws: draws.clone(),
                    })
                },
            )
            .expect("opens");
        width.set(None);
        window
            .update(&mut **app.borrow_mut(), |_, _, cx| cx.notify())
            .expect("the window is open");
        executor.advance_clock(FRAME_INTERVAL);
        executor.run_until_parked();
        assert_eq!(width.get(), Some(px(900.)), "layout reached the content");

        let settled = draws.get();
        for _ in 0..20 {
            executor.advance_clock(FRAME_INTERVAL);
            executor.run_until_parked();
        }
        assert_eq!(draws.get(), settled, "nothing changed, so nothing is drawn");
    }

    #[test]
    fn no_window_ever_counts_as_being_looked_at() {
        let (app, executor) = app();
        let window = open(&app);
        window
            .update(&mut **app.borrow_mut(), |_, window, _| {
                window.activate_window()
            })
            .expect("the window is open");
        executor.advance_clock(FRAME_INTERVAL);
        executor.run_until_parked();
        assert!(app.borrow().active_window().is_none());
        assert_eq!(window.is_active(&mut app.borrow_mut()), Some(false));
        assert!(app.borrow().displays().is_empty());
        assert!(!app.borrow().can_post_notifications());
    }

    #[test]
    fn quitting_tells_the_app_once_and_after_the_caller_is_done_with_it() {
        let (app, executor) = app();
        let told = Rc::new(Cell::new(0));
        app.borrow_mut()
            .on_app_quit({
                let told = told.clone();
                move |_| {
                    told.set(told.get() + 1);
                    async {}
                }
            })
            .detach();
        app.borrow().quit();
        app.borrow().quit();
        assert_eq!(told.get(), 0);
        executor.run_until_parked();
        assert_eq!(told.get(), 1);
    }
}
