use anyhow::Result;
use futures::channel::{
    mpsc::{self, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use gpui::http_client::{Host, Url};
use gpui::{AnyWindowHandle, App, AsyncApp, Bounds, Global, Pixels};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use crate::devtools::devtools_protocol::{self, DevtoolsBatch};

/// Batches from the page's capture script the tab has not read yet. A page
/// sends one about four times a second; past this many, the tab is not keeping
/// up and further batches are dropped and counted.
const MAX_QUEUED_DEVTOOLS_BATCHES: usize = 16;

/// What a page tells its tab. Native callbacks only queue these; the tab reads
/// them on the foreground executor, so a callback can never reenter an entity
/// that is mid-update.
// Only webview pages send these, and Linux has no webview page yet.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageEvent {
    TitleChanged(String),
    /// A navigation the webview itself reported.
    UrlChanged(String),
    /// A page's script says its address changed. The script is the page's, so
    /// the message carries no address: the tab asks the webview for its own.
    UrlMayHaveChanged,
    LoadStarted,
    LoadFinished,
    NewWindowRequested(String),
    /// The person clicked into the page, which GPUI cannot see.
    PageClicked,
    /// The page's own context menu opened; one of its items opens the
    /// developer tools without asking GPUI.
    ContextMenuOpened,
    DownloadStarted(std::path::PathBuf),
    DownloadFinished {
        path: Option<std::path::PathBuf>,
        succeeded: bool,
    },
    /// What the page's capture script collected since its last batch.
    Devtools(DevtoolsBatch),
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
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
#[derive(Clone)]
pub(crate) struct PageEvents {
    sender: UnboundedSender<PageEvent>,
    pending: Arc<PendingEvents>,
}

#[derive(Default)]
struct PendingEvents {
    url_check: AtomicBool,
    context_menu: AtomicBool,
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
        };
        (events, receiver)
    }

    fn pending_flag(&self, event: &PageEvent) -> Option<&AtomicBool> {
        match event {
            PageEvent::UrlMayHaveChanged => Some(&self.pending.url_check),
            PageEvent::ContextMenuOpened => Some(&self.pending.context_menu),
            _ => None,
        }
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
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
        not(any(target_os = "macos", target_os = "windows", test)),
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
    /// The cookies the page would send to `url`, HttpOnly ones included. Spins
    /// the platform's event loop on some platforms, so never call it from
    /// inside an update.
    fn cookies(&self, url: &str) -> anyhow::Result<Vec<PageCookie>>;
    /// Sets the cookie, replacing one with the same name, domain and path.
    /// Never call it from inside an update.
    fn set_cookie(&self, cookie: &PageCookie) -> anyhow::Result<()>;
    /// Never call it from inside an update.
    fn delete_cookie(&self, cookie: &PageCookie) -> anyhow::Result<()>;
}

/// A cookie as the storage panel shows and edits it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageCookie {
    pub(crate) name: String,
    pub(crate) value: String,
    pub(crate) domain: String,
    pub(crate) path: String,
    pub(crate) http_only: bool,
    pub(crate) secure: bool,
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

/// Makes pages. A global so tests can count what is created without a webview.
pub(crate) trait PageViewFactory {
    /// Called with the app free, never from inside an update: WebView2 runs a
    /// message loop while it starts, and that loop calls back into GPUI.
    fn create(
        &self,
        url: &str,
        bounds: Bounds<Pixels>,
        user_agent: Option<&str>,
        window: AnyWindowHandle,
        events: PageEvents,
        devtools_capture: bool,
        cx: &mut AsyncApp,
    ) -> Result<Box<dyn PageView>>;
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
    use gpui::AppContext as _;
    use std::cell::RefCell;

    #[derive(Default)]
    pub(crate) struct FakePageLog {
        /// Scripts with no queued reply never answer, as a page stuck in a
        /// loop, instead of failing.
        pub(crate) scripts_hang: bool,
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

    impl PageViewFactory for FakePageViewFactory {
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
                anyhow::bail!("no webview runtime");
            }
            log.created.push(url.to_string());
            log.user_agents.push(user_agent.map(str::to_string));
            log.bounds = Some(bounds);
            log.devtools_captures.push(devtools_capture);
            log.events = Some(events);
            drop(log);
            Ok(Box::new(FakePageView {
                log: self.log.clone(),
                app: cx.clone(),
                window,
            }))
        }
    }

    impl PageView for FakePageView {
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
        fn cookies(&self, _url: &str) -> anyhow::Result<Vec<PageCookie>> {
            Ok(self.log.borrow().cookies.clone())
        }
        fn set_cookie(&self, cookie: &PageCookie) -> anyhow::Result<()> {
            self.delete_cookie(cookie)?;
            self.log.borrow_mut().cookies.push(cookie.clone());
            Ok(())
        }
        fn delete_cookie(&self, cookie: &PageCookie) -> anyhow::Result<()> {
            self.log.borrow_mut().cookies.retain(|kept| {
                (&kept.name, &kept.domain, &kept.path)
                    != (&cookie.name, &cookie.domain, &cookie.path)
            });
            Ok(())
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
