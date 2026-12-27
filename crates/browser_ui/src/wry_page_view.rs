use crate::browser_downloads::DownloadNames;
use crate::media_file::{self, PageFiles};
use crate::page_messages::PageMessages;
use crate::page_view::{
    DevToolsLevel, PageCookie, PageEvent, PageOptions, PageView, PageViewFactory, ScreenshotArea,
};
use anyhow::{Context as _, Result};
#[cfg(target_os = "macos")]
use browser_data::ProfileId;
use browser_data::{Extension, SameSite};
use futures::{channel::oneshot, future::LocalBoxFuture};
use gpui::{AnyWindowHandle, AppContext as _, AsyncApp, Bounds, Pixels};
#[cfg(target_os = "macos")]
use gpui::{App, Task};
use i18n::mark;
use std::{cell::Cell, rc::Rc, sync::Arc};
use util::ResultExt as _;
use wry::{
    NewWindowResponse, PageLoadEvent, PermissionResponse, Rect, WebContext, WebView,
    WebViewBuilder,
    dpi::{LogicalPosition, LogicalSize},
    raw_window_handle::{HasWindowHandle, WindowHandle},
};

const PAGE_CLICKED_MESSAGE: &str = "zode:page-clicked";
const URL_CHANGED_MESSAGE: &str = "zode:url-changed";
const CONTEXT_MENU_MESSAGE: &str = "zode:context-menu";

/// Tells the tab about the things a page does that the native callbacks miss: a
/// click into it (to move GPUI's focus) and an address changed by script
/// without a load (single-page apps). The page's own words are never used as
/// the address; the message only prompts the tab to ask the webview.
const PAGE_SCRIPT: &str = r#"
(() => {
  const post = (message) => window.ipc && window.ipc.postMessage(message);
  window.addEventListener('mousedown', () => post('zode:page-clicked'), true);
  window.addEventListener('contextmenu', () => post('zode:context-menu'), true);
  const report = () => post('zode:url-changed');
  for (const name of ['pushState', 'replaceState']) {
    const original = history[name];
    history[name] = function (...args) {
      const result = original.apply(this, args);
      report();
      return result;
    };
  }
  window.addEventListener('popstate', report);
  window.addEventListener('hashchange', report);
})();
"#;

pub(crate) struct WryPageViewFactory {
    downloads_directory: std::path::PathBuf,
    download_names: Arc<DownloadNames>,
}

impl WryPageViewFactory {
    pub(crate) fn new() -> Self {
        Self {
            downloads_directory: dirs::download_dir()
                .unwrap_or_else(|| paths::home_dir().join("Downloads")),
            download_names: Arc::default(),
        }
    }
}

impl PageViewFactory for WryPageViewFactory {
    fn create<'a>(
        &'a self,
        options: PageOptions,
        window: AnyWindowHandle,
        cx: &'a mut AsyncApp,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn PageView>>> {
        Box::pin(async move {
            #[cfg(target_os = "windows")]
            let extensions = options.extensions.clone();
            let page = Rc::new(self.create_now(options, window, cx)?);
            // Once added they come with the profile, so this seldom has
            // anything to do; a page that started without one starts over.
            #[cfg(target_os = "windows")]
            if let Some(extensions) = extensions {
                let (added, synced) = page.sync_extensions(&extensions, None).await;
                synced.log_err();
                if added {
                    page.webview.reload().log_err();
                }
            }
            Ok(page as Rc<dyn PageView>)
        })
    }

    #[cfg(target_os = "macos")]
    fn supports_profiles(&self) -> bool {
        has_data_stores()
    }

    #[cfg(target_os = "windows")]
    fn supports_extensions(&self) -> bool {
        true
    }

    #[cfg(target_os = "windows")]
    fn chromium_version(&self) -> Option<String> {
        crate::browser_extensions_windows::runtime_version().log_err()
    }

    #[cfg(target_os = "macos")]
    fn forget_profile(&self, profile: &ProfileId, cx: &App) -> Task<Result<bool>> {
        use wry::WebViewExtDarwin as _;

        let identifier = profile.data_store_identifier();
        let Some(identifier) = identifier.filter(|_| has_data_stores()) else {
            return Task::ready(Ok(false));
        };
        let (sender, receiver) = oneshot::channel();
        // WebKit refuses while a page still has the store.
        WebView::remove_data_store(&identifier, move |removed| {
            sender
                .send(removed.map_err(|error| anyhow::anyhow!("{error}")))
                .ok();
        });
        cx.background_spawn(async move {
            receiver
                .await
                .context(mark("WebKit did not answer"))?
                .context(mark("WebKit kept the profile's data"))?;
            Ok(false)
        })
    }
}

/// Whether WebKit can keep more than one app-wide set of website data, which
/// came with macOS 14. Asked for one before that, wry silently uses the default.
#[cfg(target_os = "macos")]
fn has_data_stores() -> bool {
    use objc::{
        class, msg_send,
        runtime::{BOOL, YES},
        sel, sel_impl,
    };

    // SAFETY: a plain question to a class every WebKit has.
    let known: BOOL = unsafe {
        msg_send![class!(WKWebsiteDataStore), respondsToSelector: sel!(dataStoreForIdentifier:)]
    };
    known == YES
}

impl WryPageViewFactory {
    fn create_now(
        &self,
        options: PageOptions,
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
    ) -> Result<WryPageView> {
        let messages = PageMessages::new(&options);
        let scripts = messages.scripts();
        let PageOptions {
            url,
            bounds,
            user_agent,
            profile,
            extensions: _,
            events,
            devtools_capture: _,
            sign_in_capture: _,
        } = options;
        // One data directory for every tab of a profile, in every project:
        // cookies and storage are shared, and on Windows their webviews join
        // one browser process. macOS ignores it and goes by an identifier.
        let mut context = WebContext::new(Some(browser_data::data_directory(
            paths::data_dir(),
            &profile,
        )));
        let files = Rc::new(PageFiles::new(events.clone()));
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_bounds(to_rect(bounds))
            .with_devtools(true)
            .with_accept_first_mouse(true)
            .with_back_forward_navigation_gestures(true)
            .with_initialization_script(PAGE_SCRIPT)
            // Without a handler wry grants camera and microphone to every page
            // unasked; `Default` lets the webview ask, naming the origin.
            .with_permission_handler(|_kind| PermissionResponse::Default)
            .with_download_started_handler({
                let events = events.clone();
                let files = files.clone();
                let downloads_dir = self.downloads_directory.clone();
                let names = self.download_names.clone();
                move |url, destination| {
                    if !files.may_download(&url) {
                        return false;
                    }
                    // The folder may have been deleted, or never made.
                    std::fs::create_dir_all(&downloads_dir).log_err();
                    *destination =
                        names.reserve(&downloads_dir, destination, &url, |path| path.exists());
                    events.send(PageEvent::DownloadStarted(destination.clone()));
                    true
                }
            })
            .with_download_completed_handler({
                let events = events.clone();
                let files = files.clone();
                move |url, path, succeeded| {
                    if files.ends_refused_download(&url) {
                        return;
                    }
                    events.send(PageEvent::DownloadFinished {
                        started_as: None,
                        path,
                        succeeded,
                    })
                }
            })
            .with_document_title_changed_handler({
                let events = events.clone();
                move |title| events.send(PageEvent::TitleChanged(title))
            })
            .with_on_page_load_handler({
                let events = events.clone();
                let files = files.clone();
                move |event, url| {
                    if matches!(event, PageLoadEvent::Started) {
                        files.page_shows(&url);
                    }
                    events.send(PageEvent::UrlChanged(url));
                    events.send(match event {
                        PageLoadEvent::Started => PageEvent::LoadStarted,
                        PageLoadEvent::Finished => PageEvent::LoadFinished,
                    });
                }
            })
            .with_navigation_handler(move |url| files.may_navigate(&url))
            .with_new_window_req_handler({
                let events = events.clone();
                move |url, _features| {
                    events.send(PageEvent::NewWindowRequested(url));
                    NewWindowResponse::Deny
                }
            })
            .with_ipc_handler(move |request| {
                // Any frame of any page can post here, so only these exact
                // messages, and those that carry the page's token, mean anything.
                match request.body().as_str() {
                    PAGE_CLICKED_MESSAGE => events.send(PageEvent::PageClicked),
                    CONTEXT_MENU_MESSAGE => events.send(PageEvent::ContextMenuOpened),
                    URL_CHANGED_MESSAGE => events.send(PageEvent::UrlMayHaveChanged),
                    message => messages.receive(message, &request.uri().to_string()),
                }
            });
        for script in scripts {
            builder = builder.with_initialization_script(script);
        }
        #[cfg(target_os = "windows")]
        {
            use wry::WebViewBuilderExtWindows as _;
            // Always, as every webview of one data directory has to be made
            // with the same options.
            builder = builder.with_browser_extensions_enabled(true);
        }
        #[cfg(target_os = "macos")]
        if let Some(identifier) = profile.data_store_identifier() {
            use wry::WebViewBuilderExtDarwin as _;
            anyhow::ensure!(
                has_data_stores(),
                mark("Profiles other than the default one need macOS 14 or later")
            );
            builder = builder.with_data_store_identifier(identifier);
        }
        if let Some(user_agent) = user_agent {
            builder = builder.with_user_agent(user_agent);
        }
        // A local PDF, song or film is loaded once the webview is there.
        let load_later = cfg!(target_os = "macos") && media_file::local_media(&url).is_some();
        if !load_later {
            builder = builder.with_url(url.clone());
        }
        let parent = cx
            .update_window(window, |_, window, _| {
                HasWindowHandle::window_handle(window).map(|handle| handle.as_raw())
            })
            .context(mark("the browser's window closed"))?
            .context(mark("reading the browser window's native handle"))?;
        // SAFETY: GPUI closes a native window from a later task, and none has
        // run since the handle was read, so it is still open. WebView2's
        // start-up loop runs tasks and may close it, but Windows checks the
        // handle on every call made with it.
        let parent = unsafe { WindowHandle::borrow_raw(parent) };
        let webview = builder
            .build_as_child(&parent)
            .context(mark("creating the in-IDE browser's webview"))?;
        if load_later {
            load(&webview, &url);
        }
        Ok(WryPageView {
            webview,
            bounds: Cell::new(bounds),
            #[cfg(target_os = "windows")]
            input_enabled: Cell::new(true),
            #[cfg(target_os = "windows")]
            focus_when_enabled: Cell::new(false),
            _context: context,
        })
    }
}

fn to_rect(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y))
            .into(),
        size: LogicalSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height)).into(),
    }
}

/// Loads `url`. WebKit has a call of its own for a local file, which says what
/// the page may read: a PDF, song or film gets itself and nothing else.
/// Other files keep the plain request, under which an HTML file still finds the
/// scripts and pictures it takes from folders above its own.
fn load(webview: &WebView, url: &str) {
    #[cfg(target_os = "macos")]
    if media_file::local_media(url).is_some() && load_local_file(webview, url).is_some() {
        return;
    }
    webview.load_url(url).log_err();
}

/// `None` for a path WebKit cannot be given.
#[cfg(target_os = "macos")]
fn load_local_file(webview: &WebView, url: &str) -> Option<()> {
    use wry::WebViewExtMacOS as _;

    let address = local_file_address(url)?;
    // SAFETY: the web view is alive, and the address is of a file.
    unsafe {
        webview
            .webview()
            .loadFileURL_allowingReadAccessToURL(&address, &address)
    };
    Some(())
}

/// Built from the address as it is written. One built from the path would name
/// accented letters in another form, and the tab would not know it again.
#[cfg(target_os = "macos")]
fn local_file_address(url: &str) -> Option<objc2::rc::Retained<objc2_foundation::NSURL>> {
    objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(url))
}

struct WryPageView {
    webview: WebView,
    /// The tab's bounds, put back after WebKit docks or undocks its inspector,
    /// which sizes the page to the whole window each time.
    bounds: Cell<Bounds<Pixels>>,
    /// A disabled window takes no keyboard, so while the page is disabled the
    /// editor's window holds it, and the page takes it back once enabled.
    #[cfg(target_os = "windows")]
    input_enabled: Cell<bool>,
    #[cfg(target_os = "windows")]
    focus_when_enabled: Cell<bool>,
    /// Kept for as long as its webview, which some platforms require.
    _context: WebContext,
}

impl WryPageView {
    #[cfg(target_os = "windows")]
    async fn sync_extensions(
        &self,
        extensions: &[Extension],
        renewed: Option<&str>,
    ) -> (bool, Result<()>) {
        use wry::WebViewExtWindows as _;
        crate::browser_extensions_windows::sync(&self.webview.webview(), extensions, renewed).await
    }

    fn run_script(&self, script: &str) {
        self.webview.evaluate_script(script).log_err();
    }

    /// The process WebView2's tools windows belong to; every webview made from
    /// one data directory shares it.
    #[cfg(target_os = "windows")]
    fn browser_process_id(&self) -> Option<u32> {
        use wry::WebViewExtWindows as _;
        let mut process_id = 0u32;
        // SAFETY: `process_id` outlives the call, which writes one `u32`.
        unsafe { self.webview.webview().BrowserProcessId(&mut process_id) }
            .log_err()
            .map(|()| process_id)
    }

    #[cfg(not(target_os = "windows"))]
    fn browser_process_id(&self) -> Option<u32> {
        None
    }

    /// AppKit makes the window its own first responder when the view holding
    /// the keyboard is hidden or removed, and GPUI's view never takes it back
    /// from a click, so nothing typed anywhere in the window arrives. The tab's
    /// blur hands the keyboard back, but a closed tab is gone before its blur
    /// runs, so the page hands it back itself.
    #[cfg(target_os = "macos")]
    fn give_keyboard_back(&self) {
        use objc::{
            class, msg_send,
            runtime::{BOOL, Object, YES},
            sel, sel_impl,
        };
        use wry::WebViewExtMacOS as _;

        let webview = self.webview.webview();
        let webview = std::ptr::from_ref(&*webview).cast::<Object>().cast_mut();
        // SAFETY: `webview` is a live WKWebView for the whole block, and these
        // are plain NSView and NSWindow queries.
        let holds_keyboard = unsafe {
            let window: *mut Object = msg_send![webview, window];
            if window.is_null() {
                return;
            }
            let responder: *mut Object = msg_send![window, firstResponder];
            if responder.is_null() {
                return;
            }
            let is_view: BOOL = msg_send![responder, isKindOfClass: class!(NSView)];
            let inside: BOOL = if is_view == YES {
                msg_send![responder, isDescendantOf: webview]
            } else {
                objc::runtime::NO
            };
            inside == YES
        };
        if holds_keyboard {
            self.webview.focus_parent().log_err();
        }
    }

    /// The window wry made to hold the page, which WebView2's own windows are
    /// children of.
    #[cfg(target_os = "windows")]
    fn container_window(&self) -> Option<windows::Win32::Foundation::HWND> {
        use wry::WebViewExtWindows as _;

        // wry and this crate link different versions of `windows`, so the
        // handle is read as the pointer both of their `HWND`s wrap.
        let mut container = std::ptr::null_mut::<std::ffi::c_void>();
        // SAFETY: the controller writes one window handle into `container`.
        let read = unsafe {
            self.webview
                .controller()
                .ParentWindow(std::ptr::from_mut(&mut container).cast())
        };
        read.log_err()?;
        (!container.is_null()).then(|| windows::Win32::Foundation::HWND(container))
    }

    /// Windows hands the keyboard to the parent of a hidden or destroyed child
    /// window on its own, but WebView2's windows live in another process, so
    /// the hand-back is not left to that.
    #[cfg(target_os = "windows")]
    fn give_keyboard_back(&self) {
        if self.holds_keyboard() {
            self.webview.focus_parent().log_err();
        }
    }

    #[cfg(target_os = "windows")]
    fn holds_keyboard(&self) -> bool {
        use windows::Win32::{
            Foundation::HWND,
            UI::{
                Input::KeyboardAndMouse::GetFocus,
                WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo, IsChild},
            },
        };

        let Some(container) = self.container_window() else {
            return false;
        };
        // GetFocus sees only this thread's input queue; the foreground
        // thread's focus also covers a page window that queue is not linked to.
        let mut foreground = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: plain window queries on handles that may already be gone,
        // which these calls answer without touching them; `foreground` outlives
        // the call that fills it.
        unsafe {
            let inside = |focus: HWND| {
                !focus.is_invalid() && (focus == container || IsChild(container, focus).as_bool())
            };
            inside(GetFocus())
                || (GetGUIThreadInfo(0, &mut foreground).is_ok() && inside(foreground.hwndFocus))
        }
    }
}

// Hands the keyboard back on drop, which moves focus and so runs WebView2's
// message loop: a page must be dropped outside any app update.
impl Drop for WryPageView {
    fn drop(&mut self) {
        self.give_keyboard_back();
    }
}

impl PageView for WryPageView {
    fn set_bounds(&self, bounds: Bounds<Pixels>) {
        self.bounds.set(bounds);
        self.webview.set_bounds(to_rect(bounds)).log_err();
    }

    fn set_visible(&self, visible: bool) {
        if !visible {
            self.give_keyboard_back();
        }
        self.webview.set_visible(visible).log_err();
    }

    /// A disabled window passes the mouse to its parent, the editor's window,
    /// and WebView2's windows are disabled with the container they sit in.
    #[cfg(target_os = "windows")]
    fn set_input_enabled(&self, enabled: bool) {
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;

        let Some(container) = self.container_window() else {
            return;
        };
        if !enabled && self.holds_keyboard() {
            self.focus_when_enabled.set(true);
            self.webview.focus_parent().log_err();
        }
        self.input_enabled.set(enabled);
        // SAFETY: `container` is a window this page owns; the call only
        // reports the previous state, which is not needed.
        let _was_disabled = unsafe { EnableWindow(container, enabled) };
        if enabled && self.focus_when_enabled.replace(false) {
            self.webview.focus().log_err();
        }
    }

    /// The editor's window takes clicks over a covered page away from it
    /// already. WebKit still follows the mouse through its tracking areas,
    /// though, and would set its own cursor over what covers it; this private
    /// switch turns that off, and only that: keys and a drag under way still
    /// reach the page. Without it the cursor only flickers, so a WebKit
    /// without it is left alone.
    #[cfg(target_os = "macos")]
    fn set_input_enabled(&self, enabled: bool) {
        use objc::{
            msg_send,
            runtime::{BOOL, NO, Object, YES},
            sel, sel_impl,
        };
        use wry::WebViewExtMacOS as _;

        let webview = self.webview.webview();
        let webview = std::ptr::from_ref(&*webview).cast::<Object>().cast_mut();
        // SAFETY: `webview` is a live WKWebView, and the setter is only sent
        // when it answers to it.
        unsafe {
            // Deliberate private WebKit API: nothing public stops a webview
            // from tracking the mouse beneath an overlay. Guarded by
            // respondsToSelector, and it would need replacing for Mac App Store builds.
            let switch = sel!(_setIgnoresMouseMoveEvents:);
            let known: BOOL = msg_send![webview, respondsToSelector: switch];
            if known == YES {
                let ignore = if enabled { NO } else { YES };
                let () = msg_send![webview, _setIgnoresMouseMoveEvents: ignore];
            }
        }
    }

    fn load_url(&self, url: &str) {
        load(&self.webview, url);
    }

    fn current_url(&self) -> Option<String> {
        self.webview.url().log_err()
    }

    fn reload(&self) {
        self.webview.reload().log_err();
    }

    fn stop(&self) {
        self.run_script("window.stop()");
    }

    fn go_back(&self) {
        self.run_script("history.back()");
    }

    fn go_forward(&self) {
        self.run_script("history.forward()");
    }

    fn focus(&self) {
        #[cfg(target_os = "windows")]
        if !self.input_enabled.get() {
            self.focus_when_enabled.set(true);
            return;
        }
        self.webview.focus().log_err();
    }

    fn focus_parent(&self) {
        #[cfg(target_os = "windows")]
        self.focus_when_enabled.set(false);
        self.webview.focus_parent().log_err();
    }

    fn set_devtools_level(&self, level: DevToolsLevel) {
        crate::devtools_window::set_level(level, self.browser_process_id());
    }

    fn toggle_devtools(&self) -> bool {
        if self.webview.is_devtools_open() {
            self.webview.close_devtools();
            false
        } else {
            self.webview.open_devtools();
            true
        }
    }

    #[cfg(target_os = "macos")]
    fn undock_devtools(&self) -> Option<bool> {
        use wry::WebViewExtMacOS as _;
        let webview = self.webview.webview();
        let webview = std::ptr::from_ref(&*webview).cast::<objc::runtime::Object>();
        let open = crate::devtools_window::undock(webview.cast_mut());
        if open {
            self.webview
                .set_bounds(to_rect(self.bounds.get()))
                .log_err();
        }
        Some(open)
    }

    /// WebView2's tools always open in a window of their own, and wry cannot
    /// tell whether they are open there.
    #[cfg(not(target_os = "macos"))]
    fn undock_devtools(&self) -> Option<bool> {
        None
    }

    fn set_zoom(&self, zoom: f64) {
        self.webview.zoom(zoom).log_err();
    }

    fn find(&self, query: &str, backwards: bool) {
        // `window.find` is supported by both WebKit and Chromium; the query is
        // passed as a JSON string so no page text can break out of the call.
        match serde_json::to_string(query) {
            Ok(query) => self.run_script(&format!(
                "window.find({query}, false, {backwards}, true, false, false, false)"
            )),
            Err(error) => log::error!("could not encode the find query: {error}"),
        }
    }

    fn print(&self) {
        self.webview.print().log_err();
    }

    fn clear_browsing_data(&self) {
        self.webview.clear_all_browsing_data().log_err();
    }

    fn evaluate_script(&self, script: &str) -> oneshot::Receiver<String> {
        let (sender, receiver) = oneshot::channel();
        // wry asks for a callback it may call more than once; only the first
        // answer counts.
        let sender = std::sync::Mutex::new(Some(sender));
        self.webview
            .evaluate_script_with_callback(script, move |result| {
                if let Some(sender) = sender.lock().ok().and_then(|mut sender| sender.take()) {
                    sender.send(result).ok();
                }
            })
            .log_err();
        receiver
    }

    fn screenshot(&self, area: ScreenshotArea) -> oneshot::Receiver<Result<Vec<u8>>> {
        crate::page_screenshot::take(&self.webview, area)
    }

    /// WebView2 matches a cookie to an address as Chromium sends it.
    #[cfg(target_os = "windows")]
    fn cookies<'a>(&'a self, url: &'a str) -> LocalBoxFuture<'a, Result<Vec<PageCookie>>> {
        Box::pin(async move {
            let cookies = self.webview.cookies_for_url(url)?;
            Ok(cookies.iter().map(page_cookie).collect())
        })
    }

    /// wry's own match on macOS wants the cookie's domain to equal the host,
    /// so a cookie for `.example.com` never reaches `www.example.com`, and it
    /// skips the path; every cookie is read and matched here instead.
    #[cfg(not(target_os = "windows"))]
    fn cookies<'a>(&'a self, url: &'a str) -> LocalBoxFuture<'a, Result<Vec<PageCookie>>> {
        Box::pin(async move {
            let url = gpui::http_client::Url::parse(url)?;
            let cookies = self.webview.cookies()?;
            let mut cookies: Vec<_> = cookies.iter().map(page_cookie).collect();
            cookies.retain(|cookie| crate::page_view::cookie_applies_to(cookie, &url));
            Ok(cookies)
        })
    }

    fn set_cookies(&self, cookies: Vec<PageCookie>) -> LocalBoxFuture<'_, Result<usize>> {
        Box::pin(async move {
            let taken = cookies.iter().filter(|cookie| {
                // wry aborts the app where WebKit finds one of these missing.
                !cookie.name.is_empty()
                    && !cookie.domain.is_empty()
                    && self.webview.set_cookie(&to_wry_cookie(cookie)).is_ok()
            });
            Ok(taken.count())
        })
    }

    fn delete_cookie(&self, cookie: PageCookie) -> LocalBoxFuture<'_, Result<()>> {
        Box::pin(async move { Ok(self.webview.delete_cookie(&to_wry_cookie(&cookie))?) })
    }

    #[cfg(target_os = "windows")]
    fn sync_extensions(
        &self,
        extensions: Vec<Extension>,
        renewed: Option<String>,
    ) -> LocalBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let (_, synced) =
                WryPageView::sync_extensions(self, &extensions, renewed.as_deref()).await;
            synced
        })
    }

    #[cfg(not(target_os = "windows"))]
    fn sync_extensions(
        &self,
        _extensions: Vec<Extension>,
        _renewed: Option<String>,
    ) -> LocalBoxFuture<'_, Result<()>> {
        Box::pin(async {
            anyhow::bail!(mark("This system's webview has no support for extensions"))
        })
    }
}

fn page_cookie(cookie: &wry::cookie::Cookie<'static>) -> PageCookie {
    PageCookie {
        name: cookie.name().to_string(),
        value: cookie.value().to_string(),
        domain: cookie.domain().unwrap_or_default().to_string(),
        path: cookie.path().unwrap_or("/").to_string(),
        http_only: cookie.http_only().unwrap_or(false),
        secure: cookie.secure().unwrap_or(false),
        expires: cookie
            .expires_datetime()
            .map(|expires| expires.unix_timestamp()),
        same_site: cookie.same_site().map(|same_site| match same_site {
            wry::cookie::SameSite::Lax => SameSite::Lax,
            wry::cookie::SameSite::Strict => SameSite::Strict,
            wry::cookie::SameSite::None => SameSite::None,
        }),
    }
}

fn to_wry_cookie(cookie: &PageCookie) -> wry::cookie::Cookie<'static> {
    // wry aborts the app where WebKit takes a cookie for incomplete.
    let path = match cookie.path.starts_with('/') {
        true => cookie.path.clone(),
        false => "/".to_string(),
    };
    let mut built = wry::cookie::Cookie::build((cookie.name.clone(), cookie.value.clone()))
        .path(path)
        .http_only(cookie.http_only)
        .secure(cookie.secure);
    if !cookie.domain.is_empty() {
        // The builder takes one leading dot off, and without it a cookie is
        // for that host alone.
        built = built.domain(match cookie.domain.starts_with('.') {
            true => format!(".{}", cookie.domain),
            false => cookie.domain.clone(),
        });
    }
    let expires = cookie
        .expires
        .and_then(|expires| wry::cookie::time::OffsetDateTime::from_unix_timestamp(expires).ok());
    if let Some(expires) = expires {
        built = built.expires(expires);
    }
    if let Some(same_site) = cookie.same_site {
        built = built.same_site(match same_site {
            SameSite::Lax => wry::cookie::SameSite::Lax,
            SameSite::Strict => wry::cookie::SameSite::Strict,
            SameSite::None => wry::cookie::SameSite::None,
        });
    }
    built.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn webkit_is_given_the_very_address_the_tab_holds() {
        for path in ["/tmp/tài liệu.pdf", "/tmp/a b#c%.pdf", "/tmp/x[1]^|.mp4"] {
            let url = media_file::file_url(std::path::Path::new(path)).expect("an address");
            let given = local_file_address(&url)
                .and_then(|address| address.absoluteString())
                .expect("WebKit takes it");
            assert_eq!(given.to_string(), url, "{path}");
        }
    }

    #[test]
    fn a_cookie_for_a_whole_site_stays_one() {
        let domain = |domain: &str| {
            let cookie = PageCookie {
                name: "name".into(),
                value: "value".into(),
                domain: domain.into(),
                path: "/".into(),
                ..Default::default()
            };
            to_wry_cookie(&cookie).domain().map(str::to_string)
        };
        assert_eq!(domain(".a.test").as_deref(), Some(".a.test"));
        assert_eq!(domain("a.test").as_deref(), Some("a.test"));
        assert_eq!(domain(""), None);
    }
}
