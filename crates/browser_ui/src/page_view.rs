use anyhow::Result;
use browser_data::{Extension, profiles::ProfileId};
use futures::channel::{
    mpsc::{self, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use futures::future::LocalBoxFuture;
use gpui::http_client::{Host, Url};
use gpui::{AnyWindowHandle, App, AsyncApp, Bounds, Global, Pixels, Task};
use i18n::mark;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, PoisonError,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use crate::browser_passwords::SignIn;
use crate::devtools::devtools_protocol::{self, DevtoolsBatch};
use crate::painted_page::{PaintedEvent, PaintedPage};

/// A cookie as the storage panel shows and edits it.
pub(crate) use browser_data::Cookie as PageCookie;

/// Batches from the page's capture script the tab has not read yet. A page
/// sends one about four times a second; past this many, the tab is not keeping
/// up and further batches are dropped and counted.
const MAX_QUEUED_DEVTOOLS_BATCHES: usize = 16;

/// What a page tells its tab. Native callbacks only queue these; the tab reads
/// them on the foreground executor, so a callback can never reenter an entity
/// that is mid-update.
// Only real pages send these, and not every system has them.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageEvent {
    TitleChanged(String),
    /// A navigation the webview itself reported.
    UrlChanged(String),
    /// A page's script says its address changed. The script is the page's, so
    /// the message carries no address: the tab asks the webview for its own.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    UrlMayHaveChanged,
    LoadStarted,
    LoadFinished,
    NewWindowRequested(String),
    /// The person clicked into the page, which GPUI cannot see.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    PageClicked,
    /// The page's own context menu opened; one of its items opens the
    /// developer tools without asking GPUI.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    ContextMenuOpened,
    DownloadStarted(std::path::PathBuf),
    /// The page was refused the download of the file it was asked to load: its
    /// web view saves what it cannot show.
    FileNotShown(std::path::PathBuf),
    /// The page was kept from going to another local file, named here.
    FileNotOpened(String),
    DownloadFinished {
        /// What `DownloadStarted` named it, when that is not `path`: a name
        /// taken meanwhile has the file kept under another.
        started_as: Option<std::path::PathBuf>,
        path: Option<std::path::PathBuf>,
        succeeded: bool,
    },
    /// What the page's capture script collected since its last batch.
    Devtools(DevtoolsBatch),
    /// What a page signed in with, for the tab to offer to save.
    SignedIn(SignIn),
    /// What the page's element picker says, unread.
    Design(String),
    /// From a page its tab draws.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    Painted(PaintedEvent),
}

/// How high the developer tools' window sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DevToolsLevel {
    Normal,
    /// Above the editor's windows.
    OnTop,
    /// Above a floating browser window, which is itself above the editor's.
    AboveFloatingWindow,
}

/// The sending half of a page's events, shared with its callbacks. A page can
/// post the same message as fast as its script runs, so the kinds that only
/// say "look again" are queued once until the tab has looked.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
#[derive(Clone)]
pub(crate) struct PageEvents {
    sender: UnboundedSender<PageEvent>,
    pending: Arc<PendingEvents>,
    tab_address: Arc<Mutex<String>>,
    tab_file: Arc<OnceLock<String>>,
    asked: Arc<Mutex<Asked>>,
}

/// What the tab has had the page load. The page's callbacks, and the tab's
/// answer to them, go by this: where a web view says it is can be a blank page
/// by then.
#[derive(Default)]
struct Asked {
    address: String,
    /// The last PDF, audio or video file among those addresses.
    file: Option<std::path::PathBuf>,
}

#[derive(Default)]
struct PendingEvents {
    url_check: AtomicBool,
    context_menu: AtomicBool,
    design: AtomicBool,
    signed_in: AtomicBool,
    picture: AtomicBool,
    devtools_queued: AtomicUsize,
    /// Entries in batches dropped for being over the queue limit, handed to
    /// the next batch that gets through.
    devtools_dropped: AtomicU64,
}

impl PageEvents {
    pub(crate) fn channel() -> (Self, UnboundedReceiver<PageEvent>) {
        let (sender, receiver) = mpsc::unbounded();
        let events = Self {
            sender,
            pending: Arc::default(),
            tab_address: Arc::default(),
            tab_file: Arc::default(),
            asked: Arc::default(),
        };
        (events, receiver)
    }

    /// Where the tab is, which the page's callbacks have to know and cannot ask
    /// the tab.
    pub(crate) fn tab_address(&self) -> String {
        let address = self.tab_address.lock();
        address.unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn set_tab_address(&self, address: &str) {
        let held = self.tab_address.lock();
        address.clone_into(&mut held.unwrap_or_else(PoisonError::into_inner));
    }

    /// The address of the file the tab was opened for, which it has for good.
    pub(crate) fn tab_file(&self) -> Option<&str> {
        self.tab_file.get().map(String::as_str)
    }

    pub(crate) fn set_tab_file(&self, address: &str) {
        self.tab_file.get_or_init(|| address.to_string());
    }

    pub(crate) fn new_page_asked_for(&self, address: &str) {
        *self.asked() = Asked::default();
        self.page_asked_for(address);
    }

    pub(crate) fn page_asked_for(&self, address: &str) {
        let mut asked = self.asked();
        address.clone_into(&mut asked.address);
        if let Some((file, _)) = crate::media_file::local_media(address) {
            asked.file = Some(file);
        }
    }

    pub(crate) fn asked_address(&self) -> String {
        self.asked().address.clone()
    }

    pub(crate) fn asked_file(&self) -> Option<std::path::PathBuf> {
        self.asked().file.clone()
    }

    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending_flag(&self, event: &PageEvent) -> Option<&AtomicBool> {
        match event {
            PageEvent::UrlMayHaveChanged => Some(&self.pending.url_check),
            PageEvent::ContextMenuOpened => Some(&self.pending.context_menu),
            // The user picks one thing at a time.
            PageEvent::Design(_) => Some(&self.pending.design),
            PageEvent::SignedIn(_) => Some(&self.pending.signed_in),
            PageEvent::Painted(PaintedEvent::NewPicture) => Some(&self.pending.picture),
            _ => None,
        }
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(crate) fn send(&self, mut event: PageEvent) {
        if let Some(flag) = self.pending_flag(&event) {
            if flag.swap(true, Ordering::AcqRel) {
                return;
            }
        }
        if let PageEvent::Devtools(batch) = &mut event {
            let queued = self.pending.devtools_queued.fetch_add(1, Ordering::AcqRel);
            if queued >= MAX_QUEUED_DEVTOOLS_BATCHES {
                self.pending.devtools_queued.fetch_sub(1, Ordering::AcqRel);
                let lost = batch.dropped.saturating_add(batch.entries.len() as u64);
                self.pending
                    .devtools_dropped
                    .fetch_add(lost, Ordering::AcqRel);
                return;
            }
            let earlier = self.pending.devtools_dropped.swap(0, Ordering::AcqRel);
            batch.dropped = batch.dropped.saturating_add(earlier);
        }
        // A closed channel only means the tab is gone, and its webview with it.
        self.sender.unbounded_send(event).ok();
    }

    /// Reads a batch the page's capture script sent, unless the tab is behind
    /// already: then it is dropped before any of the page's text is parsed.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(crate) fn receive_devtools_batch(&self, batch_text: &str) -> anyhow::Result<()> {
        if self.pending.devtools_queued.load(Ordering::Acquire) >= MAX_QUEUED_DEVTOOLS_BATCHES {
            // How many entries it held is not known without reading it.
            self.pending.devtools_dropped.fetch_add(1, Ordering::AcqRel);
            return Ok(());
        }
        let batch = devtools_protocol::parse_batch(batch_text)?;
        self.send(PageEvent::Devtools(batch));
        Ok(())
    }

    /// The tab is about to act on `event`; a later one may be queued again.
    pub(crate) fn received(&self, event: &PageEvent) {
        if let Some(flag) = self.pending_flag(event) {
            flag.store(false, Ordering::Release);
        }
        if matches!(event, PageEvent::Devtools(_)) {
            self.pending.devtools_queued.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// One live page: a native webview owned by a browser tab.
pub(crate) trait PageView {
    fn set_bounds(&self, bounds: Bounds<Pixels>);
    fn set_visible(&self, visible: bool);
    /// Whether the page takes the mouse. Off while something the editor draws
    /// covers it: the page stays on screen beneath, but clicks there belong to
    /// what covers it, or dismiss it.
    fn set_input_enabled(&self, enabled: bool);
    fn load_url(&self, url: &str);
    /// Whether the page still goes where it is sent. One that closed itself
    /// and only saves its files does not.
    fn can_navigate(&self) -> bool {
        true
    }
    /// The address the webview is showing, as the webview itself reports it.
    fn current_url(&self) -> Option<String>;
    fn reload(&self);
    fn stop(&self);
    fn go_back(&self);
    fn go_forward(&self);
    fn focus(&self);
    fn focus_parent(&self);
    /// Opens or closes the developer tools; true when it opened them.
    fn toggle_devtools(&self) -> bool;
    /// Moves developer tools docked into the page out to their own window,
    /// since docked they are laid out against the whole editor window.
    /// Returns whether they are open, or `None` where that cannot be known.
    fn undock_devtools(&self) -> Option<bool>;
    /// Puts the developer tools' window at `level`.
    fn set_devtools_level(&self, level: DevToolsLevel);
    fn set_zoom(&self, zoom: f64);
    fn find(&self, query: &str, backwards: bool);
    fn print(&self);
    fn clear_browsing_data(&self);
    /// Runs `script` in the page and answers with what it evaluated to, as
    /// JSON; WebKit answers an empty string where it has no value. A page
    /// that closes first leaves the receiver cancelled.
    fn evaluate_script(&self, script: &str) -> oneshot::Receiver<String>;
    /// A PNG picture of the page. A page that closes first, or is not being
    /// drawn because its tab is hidden, may never answer.
    fn screenshot(&self, area: ScreenshotArea) -> oneshot::Receiver<Result<Vec<u8>>>;
    /// The cookies the page would send to `url`, HttpOnly ones included. This
    /// and the two below spin the platform's event loop on some platforms, so
    /// none is ever awaited from inside an update.
    fn cookies<'a>(&'a self, url: &'a str) -> LocalBoxFuture<'a, Result<Vec<PageCookie>>>;
    /// Sets each cookie, replacing one with the same name, domain and path,
    /// and answers with how many were taken.
    fn set_cookies(&self, cookies: Vec<PageCookie>) -> LocalBoxFuture<'_, Result<usize>>;
    fn delete_cookie(&self, cookie: PageCookie) -> LocalBoxFuture<'_, Result<()>>;
    /// Makes `extensions` the ones every page of this page's profile has.
    /// `renewed` is one of them whose files were replaced since it was added.
    fn sync_extensions(
        &self,
        extensions: Vec<Extension>,
        renewed: Option<String>,
    ) -> LocalBoxFuture<'_, Result<()>>;
    /// For a page with no view of its own, which its tab draws.
    fn painted(&self) -> Option<&dyn PaintedPage> {
        None
    }
}

/// There is no browser on this computer to show pages with, as opposed to one
/// that did not start this time.
#[cfg_attr(
    not(any(target_os = "linux", test, feature = "test-support")),
    allow(dead_code)
)]
#[derive(Debug)]
pub(crate) struct BrowserMissing;

impl BrowserMissing {
    pub(crate) const REASON: &str = mark(
        "it needs Chrome, Chromium, Edge, Brave or Vivaldi. Install one, or name its program \
         in the setting browser.chromium_path",
    );
}

impl std::fmt::Display for BrowserMissing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(Self::REASON)
    }
}

/// What of a page a picture shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScreenshotArea {
    /// The part on screen.
    Visible,
    /// The page from its top, no further down than `max_height` CSS pixels.
    WholePage { max_height: f64 },
    /// A part of what is on screen, in CSS pixels from its top left corner.
    Rectangle {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

/// The most of a page one picture shows, in either direction: the page itself
/// says how large its elements are.
pub(crate) const MAX_SCREENSHOT_SIDE: f64 = 16_384.;

impl ScreenshotArea {
    pub(crate) fn bounded(self) -> Self {
        match self {
            Self::Visible => self,
            Self::WholePage { max_height } => Self::WholePage {
                max_height: max_height.min(MAX_SCREENSHOT_SIDE),
            },
            Self::Rectangle {
                x,
                y,
                width,
                height,
            } => Self::Rectangle {
                x,
                y,
                width: width.min(MAX_SCREENSHOT_SIDE),
                height: height.min(MAX_SCREENSHOT_SIDE),
            },
        }
    }
}

/// Whether a browser sends `cookie` with a request to `url`, as RFC 6265
/// matches them: its domain is the host or a parent of it, its path is the
/// address's path or a parent of it, and a Secure one goes over https only.
///
/// The webviews report a cookie's domain without the leading dot that marks a
/// domain cookie, so a host-only cookie is matched as a domain cookie too.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn cookie_applies_to(cookie: &PageCookie, url: &Url) -> bool {
    if cookie.secure && url.scheme() != "https" {
        return false;
    }
    let domain = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
    let domain_matches = match url.host() {
        Some(Host::Domain(host)) => {
            let host = host.to_ascii_lowercase();
            !domain.is_empty()
                && (host == domain
                    || host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|rest| rest.ends_with('.')))
        }
        // An address is matched only by itself, never by a suffix.
        Some(Host::Ipv4(address)) => domain == address.to_string(),
        Some(Host::Ipv6(address)) => domain.trim_matches(['[', ']']) == address.to_string(),
        None => false,
    };
    domain_matches && path_matches(&cookie.path, url.path())
}

fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    let cookie_path = if cookie_path.starts_with('/') {
        cookie_path
    } else {
        "/"
    };
    match request_path.strip_prefix(cookie_path) {
        Some(rest) => rest.is_empty() || cookie_path.ends_with('/') || rest.starts_with('/'),
        None => false,
    }
}

/// What a page is made with.
#[derive(Clone)]
pub(crate) struct PageOptions {
    pub(crate) url: String,
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) user_agent: Option<&'static str>,
    /// Whose cookies and storage the page has.
    pub(crate) profile: ProfileId,
    /// The extensions its profile has, or `None` to leave those the browser has.
    /// The web view of macOS loads none.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) extensions: Option<Vec<Extension>>,
    pub(crate) events: PageEvents,
    pub(crate) devtools_capture: bool,
    /// Whether the page is watched for what it signs in with.
    pub(crate) sign_in_capture: bool,
}

/// Makes pages. A global so tests can count what is created without a webview.
pub(crate) trait PageViewFactory {
    /// Called with the app free, never from inside an update: WebView2 runs a
    /// message loop while it starts, and that loop calls back into GPUI.
    fn create<'a>(
        &'a self,
        options: PageOptions,
        window: AnyWindowHandle,
        cx: &'a mut AsyncApp,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn PageView>>>;

    /// Whether tabs can have different profiles.
    fn supports_profiles(&self) -> bool {
        true
    }

    fn supports_extensions(&self) -> bool {
        false
    }

    /// Whether the browser's own developer tools can be opened.
    fn supports_devtools(&self) -> bool {
        true
    }

    /// The version of Chromium pages run on, which decides the packages the
    /// Chrome Web Store hands out.
    fn chromium_version(&self) -> Option<String> {
        None
    }

    /// Deletes website data the system keeps for `profile` outside of its
    /// folder, and answers whether files of it were still there. None of the
    /// profile's pages is open.
    fn forget_profile(&self, _profile: &ProfileId, _cx: &App) -> Task<Result<bool>> {
        Task::ready(Ok(false))
    }
}

#[derive(Clone)]
pub(crate) struct GlobalPageViewFactory(pub(crate) Rc<dyn PageViewFactory>);

impl Global for GlobalPageViewFactory {}

pub(crate) fn page_view_factory(cx: &App) -> Option<Rc<dyn PageViewFactory>> {
    cx.try_global::<GlobalPageViewFactory>()
        .map(|factory| factory.0.clone())
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod fake {
    use super::*;
    use crate::painted_page::PageInput;
    use gpui::AppContext as _;
    use std::cell::RefCell;

    #[derive(Default)]
    pub(crate) struct FakePageLog {
        /// Scripts with no queued reply never answer, as a page stuck in a
        /// loop, instead of failing.
        pub(crate) scripts_hang: bool,
        /// As a page that closed itself and has only its downloads left.
        pub(crate) closing: bool,
        pub(crate) unanswered: Vec<oneshot::Sender<String>>,
        pub(crate) created: Vec<String>,
        pub(crate) loaded: Vec<String>,
        pub(crate) visible: Option<bool>,
        /// How many times any page was hidden.
        pub(crate) hides: usize,
        /// Every switch of a page's input, in order.
        pub(crate) inputs: Vec<bool>,
        pub(crate) dropped: usize,
        pub(crate) focused: usize,
        pub(crate) zoom: Option<f64>,
        pub(crate) user_agents: Vec<Option<String>>,
        pub(crate) bounds: Option<Bounds<Pixels>>,
        pub(crate) finds: Vec<(String, bool)>,
        pub(crate) devtools_toggles: usize,
        pub(crate) devtools_levels: Vec<DevToolsLevel>,
        /// What `current_url` answers.
        pub(crate) current_url: Option<String>,
        /// What `undock_devtools` answers, and how often it was asked.
        pub(crate) devtools_open: Option<bool>,
        pub(crate) undocks: usize,
        /// For each page made, whether the app could be updated from inside
        /// the factory, as WebView2's message loop does while it starts.
        pub(crate) app_free_at_creation: Vec<bool>,
        /// The same, for each page call that runs WebView2's message loop:
        /// loading an address, taking or giving up focus, and closing.
        pub(crate) app_free_at_load: Vec<bool>,
        pub(crate) app_free_at_focus: Vec<bool>,
        pub(crate) app_free_at_drop: Vec<bool>,
        /// Hiding a focused WebView2 window moves focus to the editor's window,
        /// and opening or closing its tools runs its message loop, so these are
        /// made with the app free as well.
        pub(crate) app_free_at_visibility: Vec<bool>,
        pub(crate) app_free_at_input: Vec<bool>,
        pub(crate) app_free_at_devtools: Vec<bool>,
        /// Runs the app's queued tasks while a page is made, as WebView2's
        /// message loop does.
        pub(crate) run_tasks_while_creating: bool,
        creating_now: usize,
        /// Pages started while another was still being made.
        pub(crate) nested_creations: usize,
        /// The window a page asks whether the app could be updated, in place
        /// of its own, for a test that closes the page's window.
        pub(crate) probe_window: Option<AnyWindowHandle>,
        /// Whether each page made had the capture script.
        pub(crate) devtools_captures: Vec<bool>,
        /// The events channel of the page made last, for a test to post on as
        /// the page would.
        pub(crate) events: Option<PageEvents>,
        /// Every script a page ran, and the answers to give, in order.
        pub(crate) scripts: Vec<String>,
        pub(crate) script_replies: std::collections::VecDeque<String>,
        pub(crate) cookies: Vec<PageCookie>,
        /// Every picture asked for, and the answers to give, in order; with
        /// none queued the picture never comes, as from a page not drawn.
        pub(crate) screenshots: Vec<ScreenshotArea>,
        pub(crate) screenshot_replies: std::collections::VecDeque<Vec<u8>>,
        pub(crate) unanswered_screenshots: Vec<oneshot::Sender<Result<Vec<u8>>>>,
        pub(crate) profiles: Vec<ProfileId>,
        /// Whether each page made watches for sign-ins.
        pub(crate) sign_in_captures: Vec<bool>,
        /// The extensions each page was made with, or was later told to have.
        pub(crate) extensions: Vec<Vec<String>>,
        pub(crate) renewed_extensions: Vec<Option<String>>,
        /// What a painted page gives the clipboard next.
        pub(crate) copied: Option<String>,
        pub(crate) answers_copies_late: bool,
        pub(crate) unanswered_copies: Vec<oneshot::Sender<Result<Option<String>>>>,
        pub(crate) forgotten_profiles: Vec<ProfileId>,
        /// Whether pages are drawn by their tabs.
        pub(crate) painted: bool,
        pub(crate) picture: Option<Arc<gpui::RenderImage>>,
        /// What the tab sent and answered, as text, in order.
        pub(crate) painted_calls: Vec<String>,
    }

    fn names(extensions: &[Extension]) -> Vec<String> {
        let names = extensions.iter().map(|extension| extension.name.clone());
        names.collect()
    }

    pub(crate) struct FakePageViewFactory {
        pub(crate) log: Rc<RefCell<FakePageLog>>,
        pub(crate) fail: bool,
    }

    struct FakePageView {
        log: Rc<RefCell<FakePageLog>>,
        app: AsyncApp,
        window: AnyWindowHandle,
    }

    impl FakePageView {
        /// Whether the app could be updated now, as WebView2's message loop
        /// would. Asked before the log is borrowed, since an update that goes
        /// through can call this page again.
        fn app_is_free(&self) -> bool {
            let window = self.log.borrow().probe_window.unwrap_or(self.window);
            self.app.clone().update_window(window, |_, _, _| ()).is_ok()
        }
    }

    impl Drop for FakePageView {
        fn drop(&mut self) {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.dropped += 1;
            log.app_free_at_drop.push(free);
        }
    }

    impl FakePageViewFactory {
        fn create_now(
            &self,
            options: PageOptions,
            window: AnyWindowHandle,
            cx: &mut AsyncApp,
        ) -> Result<Rc<dyn PageView>> {
            let free = cx.update_window(window, |_, _, _| ()).is_ok();
            let run_tasks = {
                let mut log = self.log.borrow_mut();
                log.app_free_at_creation.push(free);
                log.creating_now += 1;
                if log.creating_now > 1 {
                    log.nested_creations += 1;
                }
                log.run_tasks_while_creating
            };
            if run_tasks {
                cx.background_executor().run_until_parked();
            }
            let mut log = self.log.borrow_mut();
            log.creating_now -= 1;
            if self.fail {
                return Err(anyhow::anyhow!("no webview runtime").context(BrowserMissing));
            }
            log.created.push(options.url);
            log.user_agents.push(options.user_agent.map(str::to_string));
            log.bounds = Some(options.bounds);
            log.devtools_captures.push(options.devtools_capture);
            log.events = Some(options.events);
            log.profiles.push(options.profile);
            log.sign_in_captures.push(options.sign_in_capture);
            log.extensions
                .push(names(options.extensions.as_deref().unwrap_or_default()));
            drop(log);
            Ok(Rc::new(FakePageView {
                log: self.log.clone(),
                app: cx.clone(),
                window,
            }))
        }
    }

    impl PageViewFactory for FakePageViewFactory {
        fn create<'a>(
            &'a self,
            options: PageOptions,
            window: AnyWindowHandle,
            cx: &'a mut AsyncApp,
        ) -> LocalBoxFuture<'a, Result<Rc<dyn PageView>>> {
            Box::pin(async move { self.create_now(options, window, cx) })
        }

        fn supports_extensions(&self) -> bool {
            true
        }

        fn chromium_version(&self) -> Option<String> {
            Some("140.0.1.2".to_string())
        }

        fn forget_profile(&self, profile: &ProfileId, _cx: &App) -> Task<Result<bool>> {
            self.log
                .borrow_mut()
                .forgotten_profiles
                .push(profile.clone());
            Task::ready(Ok(false))
        }
    }

    impl FakePageView {
        fn painted_call(&self, call: String) {
            self.log.borrow_mut().painted_calls.push(call);
        }
    }

    impl PaintedPage for FakePageView {
        fn picture(&self) -> Option<Arc<gpui::RenderImage>> {
            self.log.borrow().picture.clone()
        }
        fn set_scale_factor(&self, _scale_factor: f32) {}
        fn send(&self, input: PageInput) {
            self.painted_call(match input {
                PageInput::Mouse(input) => format!(
                    "{:?} {} {} {:?} {}",
                    input.kind, input.x, input.y, input.button, input.buttons
                ),
                PageInput::Wheel(input) => format!("wheel {} {}", input.delta_x, input.delta_y),
                PageInput::Key(input) => format!(
                    "{} {} {:?}",
                    if input.down { "down" } else { "up" },
                    input.key,
                    input.text
                ),
                PageInput::Text(text) => format!("text {text}"),
                PageInput::Paste(text) => format!("paste {text}"),
                PageInput::Composing(text) => format!("composing {text}"),
            });
        }
        fn copy(&self, cut: bool) -> oneshot::Receiver<Result<Option<String>>> {
            self.painted_call(format!("copy, cut {cut}"));
            let (sender, receiver) = oneshot::channel();
            let mut log = self.log.borrow_mut();
            if log.answers_copies_late {
                log.unanswered_copies.push(sender);
            } else {
                sender.send(Ok(log.copied.take())).ok();
            }
            receiver
        }
        fn answer_dialog(&self, accept: bool, text: Option<&str>) {
            self.painted_call(format!("dialog {accept} {text:?}"));
        }
        fn choose_files(&self, chooser: u64, files: Vec<std::path::PathBuf>) {
            self.painted_call(format!("files of {chooser}: {}", files.len()));
        }
        fn choose_option(&self, index: Option<usize>) {
            self.painted_call(format!("option {index:?}"));
        }
    }

    impl PageView for FakePageView {
        fn painted(&self) -> Option<&dyn PaintedPage> {
            self.log
                .borrow()
                .painted
                .then_some(self as &dyn PaintedPage)
        }
        fn set_bounds(&self, bounds: Bounds<Pixels>) {
            self.log.borrow_mut().bounds = Some(bounds);
        }
        fn set_visible(&self, visible: bool) {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.visible = Some(visible);
            log.hides += usize::from(!visible);
            log.app_free_at_visibility.push(free);
        }
        fn set_input_enabled(&self, enabled: bool) {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.inputs.push(enabled);
            log.app_free_at_input.push(free);
        }
        fn load_url(&self, url: &str) {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.loaded.push(url.to_string());
            log.app_free_at_load.push(free);
        }
        fn can_navigate(&self) -> bool {
            !self.log.borrow().closing
        }
        fn current_url(&self) -> Option<String> {
            self.log.borrow().current_url.clone()
        }
        fn reload(&self) {}
        fn stop(&self) {}
        fn go_back(&self) {}
        fn go_forward(&self) {}
        fn focus(&self) {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.focused += 1;
            log.app_free_at_focus.push(free);
        }
        fn focus_parent(&self) {
            let free = self.app_is_free();
            self.log.borrow_mut().app_free_at_focus.push(free);
        }
        fn toggle_devtools(&self) -> bool {
            let free = self.app_is_free();
            let mut log = self.log.borrow_mut();
            log.devtools_toggles += 1;
            log.app_free_at_devtools.push(free);
            true
        }
        fn undock_devtools(&self) -> Option<bool> {
            let mut log = self.log.borrow_mut();
            log.undocks += 1;
            log.devtools_open
        }
        fn set_devtools_level(&self, level: DevToolsLevel) {
            self.log.borrow_mut().devtools_levels.push(level);
        }
        fn set_zoom(&self, zoom: f64) {
            self.log.borrow_mut().zoom = Some(zoom);
        }
        fn find(&self, query: &str, backwards: bool) {
            self.log
                .borrow_mut()
                .finds
                .push((query.to_string(), backwards));
        }
        fn print(&self) {}
        fn clear_browsing_data(&self) {}
        fn evaluate_script(&self, script: &str) -> oneshot::Receiver<String> {
            let (sender, receiver) = oneshot::channel();
            let mut log = self.log.borrow_mut();
            log.scripts.push(script.to_string());
            if let Some(reply) = log.script_replies.pop_front() {
                sender.send(reply).ok();
            } else if log.scripts_hang {
                log.unanswered.push(sender);
            }
            receiver
        }
        fn screenshot(&self, area: ScreenshotArea) -> oneshot::Receiver<Result<Vec<u8>>> {
            let (sender, receiver) = oneshot::channel();
            let mut log = self.log.borrow_mut();
            log.screenshots.push(area);
            match log.screenshot_replies.pop_front() {
                Some(picture) => {
                    sender.send(Ok(picture)).ok();
                }
                None => log.unanswered_screenshots.push(sender),
            }
            receiver
        }
        fn cookies<'a>(&'a self, _url: &'a str) -> LocalBoxFuture<'a, Result<Vec<PageCookie>>> {
            let cookies = self.log.borrow().cookies.clone();
            Box::pin(async move { Ok(cookies) })
        }
        fn set_cookies(&self, cookies: Vec<PageCookie>) -> LocalBoxFuture<'_, Result<usize>> {
            Box::pin(async move {
                let mut taken = 0;
                for cookie in cookies {
                    // As a browser refuses one with no name.
                    if cookie.name.is_empty() {
                        continue;
                    }
                    self.delete_cookie(cookie.clone()).await?;
                    self.log.borrow_mut().cookies.push(cookie);
                    taken += 1;
                }
                Ok(taken)
            })
        }
        fn delete_cookie(&self, cookie: PageCookie) -> LocalBoxFuture<'_, Result<()>> {
            self.log.borrow_mut().cookies.retain(|kept| {
                (&kept.name, &kept.domain, &kept.path)
                    != (&cookie.name, &cookie.domain, &cookie.path)
            });
            Box::pin(async { Ok(()) })
        }
        fn sync_extensions(
            &self,
            extensions: Vec<Extension>,
            renewed: Option<String>,
        ) -> LocalBoxFuture<'_, Result<()>> {
            let mut log = self.log.borrow_mut();
            log.extensions.push(names(&extensions));
            log.renewed_extensions.push(renewed);
            Box::pin(async { Ok(()) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(receiver: &mut UnboundedReceiver<PageEvent>) -> Vec<PageEvent> {
        std::iter::from_fn(|| receiver.try_recv().ok()).collect()
    }

    #[test]
    fn a_flood_of_look_again_messages_queues_one_of_each_kind() {
        let (events, mut receiver) = PageEvents::channel();
        for _ in 0..1000 {
            events.send(PageEvent::UrlMayHaveChanged);
            events.send(PageEvent::ContextMenuOpened);
        }
        assert_eq!(
            queued(&mut receiver),
            vec![PageEvent::UrlMayHaveChanged, PageEvent::ContextMenuOpened]
        );

        // Once the tab has looked, a later message is news again.
        events.received(&PageEvent::UrlMayHaveChanged);
        events.send(PageEvent::UrlMayHaveChanged);
        events.send(PageEvent::ContextMenuOpened);
        assert_eq!(queued(&mut receiver), vec![PageEvent::UrlMayHaveChanged]);
    }

    #[test]
    fn other_events_are_all_delivered_in_order() {
        let (events, mut receiver) = PageEvents::channel();
        events.send(PageEvent::LoadStarted);
        events.send(PageEvent::UrlChanged("https://a.test/".into()));
        events.send(PageEvent::UrlChanged("https://a.test/".into()));
        events.send(PageEvent::LoadFinished);
        assert_eq!(queued(&mut receiver).len(), 4);
    }

    fn batch(entries: usize) -> PageEvent {
        use crate::devtools::devtools_protocol::{ConsoleLevel, DevtoolsEntry};
        PageEvent::Devtools(DevtoolsBatch {
            dropped: 0,
            document: None,
            entries: (0..entries)
                .map(|_| DevtoolsEntry::Console {
                    level: ConsoleLevel::Log,
                    text: "x".into(),
                    stack: None,
                    source: None,
                    time: 0.,
                })
                .collect(),
        })
    }

    #[test]
    fn a_page_flooding_batches_has_the_excess_dropped_and_counted() {
        let (events, mut receiver) = PageEvents::channel();
        for _ in 0..MAX_QUEUED_DEVTOOLS_BATCHES + 3 {
            events.send(batch(2));
        }
        let delivered = queued(&mut receiver);
        assert_eq!(delivered.len(), MAX_QUEUED_DEVTOOLS_BATCHES);
        for event in &delivered {
            events.received(event);
        }

        // The next batch that gets through carries the count of what was lost.
        events.send(batch(1));
        let next = queued(&mut receiver);
        let [PageEvent::Devtools(next)] = next.as_slice() else {
            panic!("one batch delivered");
        };
        assert_eq!(next.dropped, 6);
        assert_eq!(next.entries.len(), 1);
    }

    #[test]
    fn a_batch_past_a_full_queue_is_counted_without_being_parsed() {
        let (events, mut receiver) = PageEvents::channel();
        for _ in 0..MAX_QUEUED_DEVTOOLS_BATCHES {
            events
                .receive_devtools_batch(r#"{"entries":[]}"#)
                .expect("readable");
        }
        assert!(
            events.receive_devtools_batch("not json").is_ok(),
            "dropped before it is read, so never found unreadable"
        );
        let delivered = queued(&mut receiver);
        assert_eq!(delivered.len(), MAX_QUEUED_DEVTOOLS_BATCHES);
        for event in &delivered {
            events.received(event);
        }
        assert!(events.receive_devtools_batch("not json").is_err());
        events
            .receive_devtools_batch(r#"{"entries":[]}"#)
            .expect("readable");
        let next = queued(&mut receiver);
        let [PageEvent::Devtools(next)] = next.as_slice() else {
            panic!("one devtools batch");
        };
        assert_eq!(next.dropped, 1, "the batch dropped unread is counted");
    }

    fn cookie(domain: &str, path: &str, secure: bool) -> PageCookie {
        PageCookie {
            name: "n".into(),
            value: "v".into(),
            domain: domain.into(),
            path: path.into(),
            http_only: true,
            secure,
            ..PageCookie::default()
        }
    }

    fn applies(cookie: &PageCookie, url: &str) -> bool {
        cookie_applies_to(cookie, &Url::parse(url).expect("an address"))
    }

    #[test]
    fn a_cookie_goes_to_its_domain_and_the_hosts_below_it() {
        let domain_cookie = cookie(".example.com", "/", false);
        assert!(applies(&domain_cookie, "https://www.example.com/"));
        assert!(applies(&domain_cookie, "https://example.com/"));
        assert!(applies(&domain_cookie, "https://a.b.EXAMPLE.com/x"));
        assert!(!applies(&domain_cookie, "https://badexample.com/"));
        assert!(!applies(&domain_cookie, "https://example.com.evil.test/"));
        let bare = cookie("example.com", "/", false);
        assert!(applies(&bare, "https://www.example.com/"));
        assert!(!applies(&cookie("", "/", false), "https://example.com/"));
        let address = cookie("127.0.0.1", "/", false);
        assert!(applies(&address, "http://127.0.0.1:8080/"));
        assert!(!applies(&cookie("0.0.1", "/", false), "http://127.0.0.1/"));
    }

    #[test]
    fn a_cookie_goes_to_its_path_and_below_it_only() {
        let docs = cookie("example.com", "/docs", false);
        assert!(applies(&docs, "https://example.com/docs"));
        assert!(applies(&docs, "https://example.com/docs/a"));
        assert!(!applies(&docs, "https://example.com/docsearch"));
        assert!(!applies(&docs, "https://example.com/"));
        let slash = cookie("example.com", "/docs/", false);
        assert!(applies(&slash, "https://example.com/docs/a"));
        assert!(applies(
            &cookie("example.com", "", false),
            "https://example.com/any"
        ));
    }

    #[test]
    fn a_secure_cookie_goes_over_https_only() {
        let secure = cookie("example.com", "/", true);
        assert!(applies(&secure, "https://example.com/"));
        assert!(!applies(&secure, "http://example.com/"));
        assert!(applies(
            &cookie("example.com", "/", false),
            "http://example.com/"
        ));
    }

    #[test]
    fn sending_after_the_tab_is_gone_is_harmless() {
        let (events, receiver) = PageEvents::channel();
        drop(receiver);
        events.send(PageEvent::PageClicked);
    }
}
