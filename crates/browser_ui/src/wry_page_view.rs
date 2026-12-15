use crate::browser_downloads::DownloadNames;
use crate::devtools::devtools_protocol;
use crate::page_view::{
    DevToolsLevel, PageCookie, PageEvent, PageEvents, PageView, PageViewFactory,
};
use anyhow::{Context as _, Result};
use futures::channel::oneshot;
use gpui::{AnyWindowHandle, AppContext as _, AsyncApp, Bounds, Pixels};
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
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

/// Records the page's console, network, resources and vitals for the tab's
/// devtools panels. Injected only while `browser.devtools_capture` is on.
const CAPTURE_SCRIPT: &str = include_str!("devtools/capture.js");

pub(crate) struct WryPageViewFactory {
    data_directory: std::path::PathBuf,
    downloads_directory: std::path::PathBuf,
    download_names: Arc<DownloadNames>,
}

impl WryPageViewFactory {
    pub(crate) fn new() -> Self {
        Self {
            data_directory: paths::data_dir().join("browser"),
            downloads_directory: dirs::download_dir()
                .unwrap_or_else(|| paths::home_dir().join("Downloads")),
            download_names: Arc::default(),
        }
    }
}

impl PageViewFactory for WryPageViewFactory {
    fn create(
        &self,
        url: &str,
        bounds: Bounds<Pixels>,
        user_agent: Option<&str>,
        window: AnyWindowHandle,
        events: PageEvents,
        devtools_capture: bool,
        cx: &mut AsyncApp,
    ) -> Result<Box<dyn PageView>> {
        let token = devtools_protocol::new_page_token();
        // One data directory for every tab of every project: cookies and storage
        // are shared, and on Windows every webview joins one browser process.
        // macOS ignores it and uses the app's default persistent store.
        let mut context = WebContext::new(Some(self.data_directory.clone()));
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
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
                let downloads_dir = self.downloads_directory.clone();
                let names = self.download_names.clone();
                move |url, destination| {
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
                move |_url, path, succeeded| {
                    events.send(PageEvent::DownloadFinished { path, succeeded })
                }
            })
            .with_document_title_changed_handler({
                let events = events.clone();
                move |title| events.send(PageEvent::TitleChanged(title))
            })
            .with_on_page_load_handler({
                let events = events.clone();
                move |event, url| {
                    events.send(PageEvent::UrlChanged(url));
                    events.send(match event {
                        PageLoadEvent::Started => PageEvent::LoadStarted,
                        PageLoadEvent::Finished => PageEvent::LoadFinished,
                    });
                }
            })
            .with_new_window_req_handler({
                let events = events.clone();
                move |url, _features| {
                    events.send(PageEvent::NewWindowRequested(url));
                    NewWindowResponse::Deny
                }
            })
            .with_ipc_handler({
                let reported_bad_batch = AtomicBool::new(false);
                let token = token.clone();
                move |request| {
                    // Any frame of any page can post here, so only these exact
                    // messages mean anything.
                    let message = request.body();
                    if devtools_protocol::is_devtools_message(message) {
                        // Read only while capturing, and only with this page's
                        // token: with capture off nothing of ours posts these,
                        // and no other frame may make us parse.
                        let Some(batch) = devtools_capture
                            .then(|| devtools_protocol::batch_text(message, &token))
                            .flatten()
                        else {
                            return;
                        };
                        if let Err(error) = events.receive_devtools_batch(batch)
                            // Once per page: a page can post these forever.
                            && !reported_bad_batch.swap(true, Ordering::Relaxed)
                        {
                            log::warn!("ignoring the page's devtools messages: {error:#}");
                        }
                    } else if message == PAGE_CLICKED_MESSAGE {
                        events.send(PageEvent::PageClicked);
                    } else if message == CONTEXT_MENU_MESSAGE {
                        events.send(PageEvent::ContextMenuOpened);
                    } else if message == URL_CHANGED_MESSAGE {
                        events.send(PageEvent::UrlMayHaveChanged);
                    }
                }
            });
        if devtools_capture {
            builder = builder.with_initialization_script(devtools_protocol::capture_script(
                CAPTURE_SCRIPT,
                &token,
            ));
        }
        if let Some(user_agent) = user_agent {
            builder = builder.with_user_agent(user_agent);
        }
        let parent = cx
            .update_window(window, |_, window, _| {
                HasWindowHandle::window_handle(window).map(|handle| handle.as_raw())
            })
            .context("the browser's window closed")?
            .context("reading the browser window's native handle")?;
        // SAFETY: GPUI closes a native window from a later task, and none has
        // run since the handle was read, so it is still open. WebView2's
        // start-up loop runs tasks and may close it, but Windows checks the
        // handle on every call made with it.
        let parent = unsafe { WindowHandle::borrow_raw(parent) };
        let webview = builder
            .build_as_child(&parent)
            .context("creating the in-IDE browser's webview")?;
        Ok(Box::new(WryPageView {
            webview,
            bounds: Cell::new(bounds),
            #[cfg(target_os = "windows")]
            input_enabled: Cell::new(true),
            #[cfg(target_os = "windows")]
            focus_when_enabled: Cell::new(false),
            _context: context,
        }))
    }
}

fn to_rect(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y))
            .into(),
        size: LogicalSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height)).into(),
    }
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
        self.webview.load_url(url).log_err();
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

    /// WebView2 matches a cookie to an address as Chromium sends it.
    #[cfg(target_os = "windows")]
    fn cookies(&self, url: &str) -> Result<Vec<PageCookie>> {
        Ok(self
            .webview
            .cookies_for_url(url)?
            .iter()
            .map(page_cookie)
            .collect())
    }

    /// wry's own match on macOS wants the cookie's domain to equal the host,
    /// so a cookie for `.example.com` never reaches `www.example.com`, and it
    /// skips the path; every cookie is read and matched here instead.
    #[cfg(not(target_os = "windows"))]
    fn cookies(&self, url: &str) -> Result<Vec<PageCookie>> {
        let url = gpui::http_client::Url::parse(url)?;
        Ok(self
            .webview
            .cookies()?
            .iter()
            .map(page_cookie)
            .filter(|cookie| crate::page_view::cookie_applies_to(cookie, &url))
            .collect())
    }

    fn set_cookie(&self, cookie: &PageCookie) -> Result<()> {
        Ok(self.webview.set_cookie(&to_wry_cookie(cookie))?)
    }

    fn delete_cookie(&self, cookie: &PageCookie) -> Result<()> {
        Ok(self.webview.delete_cookie(&to_wry_cookie(cookie))?)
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
    }
}

fn to_wry_cookie(cookie: &PageCookie) -> wry::cookie::Cookie<'static> {
    let mut built = wry::cookie::Cookie::build((cookie.name.clone(), cookie.value.clone()))
        .path(cookie.path.clone())
        .http_only(cookie.http_only)
        .secure(cookie.secure);
    if !cookie.domain.is_empty() {
        built = built.domain(cookie.domain.clone());
    }
    built.build()
}
