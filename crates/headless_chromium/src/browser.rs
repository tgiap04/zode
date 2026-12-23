//! One running browser and the pages in it.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::mpsc::{self as signals, UnboundedReceiver};
use futures::channel::oneshot;
use serde_json::{Value, json};

use crate::connection::{Connection, Event, LIMITS, lock, within};
use crate::page_events::{
    HELPER_BINDING, HELPER_WORLD, IPC_BINDING, PageState, View, bounded, flush_frames,
};
use crate::process::{self, Launch, Supervise, headed_user_agent};
use crate::{Page, PageOptions, PageSignal};

const START_LIMIT: Duration = Duration::from_secs(20);
/// How long a running browser has to make a page or take an extension.
const PATIENCE: Duration = Duration::from_secs(20);
/// What one page may save at once, and for one press: a script can start
/// downloads for as long as it likes, a few at a time.
const DOWNLOAD_LIMIT: usize = 10;
const HELPERS: &str = include_str!("page_helpers.js");
const BRIDGE: &str = include_str!("page_bridge.js");

/// The user agent each program was found to need, so it is started once only to
/// ask.
static USER_AGENTS: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

/// A running browser. Its process ends with the last clone and its pages.
#[derive(Clone)]
pub struct Browser {
    inner: Arc<Inner>,
}

struct Inner {
    shared: Arc<Shared>,
    version: String,
    user_agent: String,
    data_directory: PathBuf,
    patience: Duration,
    process: Option<mpsc::Sender<Supervise>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Asked to close, it writes out its cookies and storage first.
        self.shared
            .connection
            .notify(None, "Browser.close", json!({}));
        self.shared.connection.close();
        if let Some(process) = &self.process {
            // It is not there to stop when it has already ended.
            process.send(Supervise::Stop).ok();
        }
    }
}

struct Shared {
    connection: Arc<Connection>,
    /// The ids of the extensions the browser took only after their load was
    /// given up on. Apart, as a load still to be answered holds on to it.
    late_extensions: Arc<Mutex<Vec<String>>>,
    registry: Mutex<Registry>,
    behind: mpsc::Sender<Arc<PageState>>,
}

/// A page that waits to be run.
struct Attached {
    session: String,
    /// Another page can reach it, and waits along with it.
    holds_its_opener: bool,
}

#[derive(Default)]
struct Registry {
    /// By session.
    pages: HashMap<String, Arc<PageState>>,
    /// Frames of other sites, by their own sessions: the page each is in, and
    /// the frame's own id.
    frames: HashMap<String, (Arc<PageState>, String)>,
    /// Pages attached while one was being made, by target: the new one among
    /// them.
    unclaimed: HashMap<String, Attached>,
    creating: usize,
    downloads: HashMap<String, (Arc<PageState>, PathBuf)>,
    download_folder: PathBuf,
}

/// Counts a page being made. Pages attached meanwhile that turn out to be
/// nobody's are closed when the last one is made.
struct Creating<'a>(&'a Arc<Shared>);

impl<'a> Creating<'a> {
    fn new(shared: &'a Arc<Shared>) -> Self {
        lock(&shared.registry).creating += 1;
        Self(shared)
    }
}

impl Drop for Creating<'_> {
    fn drop(&mut self) {
        let strays: Vec<(String, Attached)> = {
            let mut registry = lock(&self.0.registry);
            registry.creating = registry.creating.saturating_sub(1);
            if registry.creating > 0 {
                return;
            }
            registry.unclaimed.drain().collect()
        };
        for (target, attached) in strays {
            self.0.turn_away(&target, &attached);
        }
    }
}

impl Shared {
    fn close_target(&self, target: &str) {
        self.connection
            .notify(None, "Target.closeTarget", json!({"targetId": target}));
    }

    /// Closes a page that waits to be run. Closing lets it run for a moment, so
    /// it is first stopped loading and kept from asking or scripting. The page
    /// that can reach it waits along with it, for good unless it is let go.
    fn turn_away(&self, target: &str, attached: &Attached) {
        let session = Some(attached.session.as_str());
        let held = [
            ("Page.stopLoading", json!({})),
            ("Fetch.enable", json!({})),
            (
                "Emulation.setScriptExecutionDisabled",
                json!({"value": true}),
            ),
        ];
        for (method, params) in held {
            self.connection.notify(session, method, params);
        }
        if !attached.holds_its_opener {
            self.close_target(target);
            return;
        }
        // Closed first, as what it holds goes on once it is let go; and both at
        // once, as a close that got well ahead left nobody to let go.
        let close = (None, "Target.closeTarget", json!({"targetId": target}));
        self.connection.send_behind(
            Some(close),
            (session, "Runtime.runIfWaitingForDebugger", json!({})),
            Box::new(|answer| {
                if let Err(error) = answer {
                    log::warn!("headless browser: a window's opener may be stuck: {error:#}");
                }
            }),
        );
    }

    fn handle(self: &Arc<Self>, event: Option<Event>) {
        let Some(event) = event else {
            let (pages, downloads): (Vec<Arc<PageState>>, Vec<PathBuf>) = {
                let mut registry = lock(&self.registry);
                registry.frames.clear();
                let mut pages: Vec<Arc<PageState>> =
                    registry.pages.drain().map(|(_, page)| page).collect();
                let mut files = Vec::new();
                for (_, (page, file)) in registry.downloads.drain() {
                    // One that closed itself is still listened to.
                    pages.push(page);
                    files.push(file);
                }
                (pages, files)
            };
            for file in downloads {
                remove_download(&file);
            }
            for page in pages {
                page.gone();
            }
            return;
        };
        let params = &event.params;
        if let Some(session) = &event.session {
            match event.method.as_str() {
                "Target.attachedToTarget" => self.frame_attached(session, params),
                "Target.detachedFromTarget" => self.frame_detached(params),
                method => {
                    if let Some(page) = self.page_of(session) {
                        page.handle(session, method, params);
                    }
                }
            }
            return;
        }
        match event.method.as_str() {
            "Target.attachedToTarget" => self.attached(params),
            "Target.detachedFromTarget" => self.detached(params),
            "Browser.downloadWillBegin" => self.download_will_begin(params),
            "Browser.downloadProgress" => self.download_progress(params),
            _ => {}
        }
    }

    fn page_of(&self, session: &str) -> Option<Arc<PageState>> {
        let registry = lock(&self.registry);
        registry
            .pages
            .get(session)
            .or_else(|| registry.frames.get(session).map(|(page, _)| page))
            .cloned()
    }

    /// Chromium gives a frame of another site a process and a session of its
    /// own, where the editor's scripts have to be added again.
    fn frame_attached(&self, parent: &str, params: &Value) {
        let Some(session) = params["sessionId"].as_str() else {
            return;
        };
        if let Some(page) = self.page_of(parent) {
            let frame = params["targetInfo"]["targetId"]
                .as_str()
                .unwrap_or_default();
            lock(&self.registry)
                .frames
                .insert(session.to_string(), (page, frame.to_string()));
            for (method, params) in [
                ("Runtime.enable", json!({})),
                ("Page.enable", json!({})),
                ("Runtime.addBinding", helper_binding()),
                ("Page.addScriptToEvaluateOnNewDocument", helper_script()),
                ("Target.setAutoAttach", attach_to("iframe")),
                (
                    "Page.setInterceptFileChooserDialog",
                    json!({"enabled": true}),
                ),
            ] {
                self.connection.notify(Some(session), method, params);
            }
        }
        self.connection
            .notify(Some(session), "Runtime.runIfWaitingForDebugger", json!({}));
    }

    fn frame_detached(&self, params: &Value) {
        let session = params["sessionId"].as_str().unwrap_or_default();
        let frame = lock(&self.registry).frames.remove(session);
        if let Some((page, _)) = frame {
            lock(&page.data).forget_session(session);
        }
    }

    fn detached(self: &Arc<Self>, params: &Value) {
        let session = params["sessionId"].as_str().unwrap_or_default();
        let Some(page) = self.remove_page(session) else {
            return;
        };
        // It crashed, and that has been said.
        if lock(&page.data).signals.is_none() {
            self.discard_downloads_of(session);
            return;
        }
        // A page that closed itself leaves a browser that still answers.
        let shared = self.clone();
        self.connection.send(
            None,
            "Browser.getVersion",
            json!({}),
            Box::new(move |answer| match answer {
                Ok(_) => shared.closed_itself(&page),
                Err(_) => {
                    shared.discard_downloads_of(&page.session);
                    page.gone();
                }
            }),
        );
    }

    /// What it was saving goes on, and is told of before the page's end.
    fn closed_itself(&self, page: &PageState) {
        if self.is_saving(&page.session) {
            let mut data = lock(&page.data);
            data.closed_itself = true;
            data.emit(PageSignal::Closing);
        } else {
            page.closed();
        }
    }

    fn is_saving(&self, session: &str) -> bool {
        lock(&self.registry)
            .downloads
            .values()
            .any(|(page, _)| page.session == session)
    }

    /// Takes a page off the books; what it was saving is left.
    fn remove_page(&self, session: &str) -> Option<Arc<PageState>> {
        let mut registry = lock(&self.registry);
        let page = registry.pages.remove(session)?;
        registry.frames.retain(|_, (of, _)| of.session != session);
        Some(page)
    }

    fn discard_downloads_of(&self, session: &str) {
        let downloads: Vec<(String, PathBuf)> = lock(&self.registry)
            .downloads
            .extract_if(|_, (of, _)| of.session == session)
            .map(|(guid, (_, file))| (guid, file))
            .collect();
        for (guid, file) in downloads {
            self.discard_download(&guid, &file);
        }
    }

    /// Ends a download nobody is to get, and removes what it has written.
    fn discard_download(&self, guid: &str, file: &Path) {
        self.connection
            .notify(None, "Browser.cancelDownload", json!({"guid": guid}));
        remove_download(file);
    }

    /// Every new page waits before loading anything, so one a page opened is
    /// closed without a request ever leaving it.
    fn attached(self: &Arc<Self>, params: &Value) {
        let information = &params["targetInfo"];
        let (Some(target), Some(session)) = (
            information["targetId"].as_str(),
            params["sessionId"].as_str(),
        ) else {
            return;
        };
        // A worker the editor attached to itself is not a page to close.
        if information["type"]
            .as_str()
            .is_some_and(|kind| kind != "page")
        {
            return;
        }
        let opener = information["openerId"].as_str();
        let mut registry = lock(&self.registry);
        if registry.pages.values().any(|page| page.target == target) {
            return;
        }
        let opened_by_us =
            opener.is_some_and(|opener| registry.pages.values().any(|page| page.target == opener));
        let attached = Attached {
            session: session.to_string(),
            holds_its_opener: information["canAccessOpener"] == true,
        };
        if opened_by_us || registry.creating == 0 {
            drop(registry);
            self.turn_away(target, &attached);
        } else {
            registry.unclaimed.insert(target.to_string(), attached);
        }
    }

    fn download_will_begin(&self, params: &Value) {
        let (Some(guid), Some(frame)) = (params["guid"].as_str(), params["frameId"].as_str())
        else {
            return;
        };
        let mut registry = lock(&self.registry);
        let page = registry
            .pages
            .values()
            .find(|page| page.target == frame || lock(&page.data).frames.contains(frame))
            .or_else(|| {
                registry
                    .frames
                    .values()
                    .find(|(_, of)| of == frame)
                    .map(|(page, _)| page)
            })
            .cloned();
        let file = registry.download_folder.join(guid);
        let page = page.filter(|page| {
            let running = registry
                .downloads
                .values()
                .filter(|(of, _)| of.session == page.session)
                .count();
            running < DOWNLOAD_LIMIT && lock(&page.data).saved_since_press < DOWNLOAD_LIMIT
        });
        let Some(page) = page else {
            drop(registry);
            self.discard_download(guid, &file);
            return;
        };
        lock(&page.data).saved_since_press += 1;
        registry
            .downloads
            .insert(guid.to_string(), (page.clone(), file));
        drop(registry);
        lock(&page.data).emit(PageSignal::DownloadStarted {
            id: guid.to_string(),
            suggested_name: bounded(
                params["suggestedFilename"].as_str().unwrap_or_default(),
                255,
            ),
        });
    }

    fn download_progress(&self, params: &Value) {
        let guid = params["guid"].as_str().unwrap_or_default();
        let completed = match params["state"].as_str() {
            Some("completed") => true,
            Some("canceled") => false,
            _ => return,
        };
        let (download, folder) = {
            let mut registry = lock(&self.registry);
            (
                registry.downloads.remove(guid),
                registry.download_folder.clone(),
            )
        };
        let Some((page, file)) = download else {
            // Small ones finish before they can be cancelled.
            remove_download(&folder.join(guid));
            return;
        };
        let file = completed.then(|| params["filePath"].as_str().map_or(file, PathBuf::from));
        lock(&page.data).emit(PageSignal::DownloadFinished {
            id: guid.to_string(),
            file,
        });
        let closed = lock(&page.data).closed_itself;
        if closed && !self.is_saving(&page.session) {
            page.closed();
        }
    }
}

impl Browser {
    pub async fn launch(launch: Launch) -> Result<Browser> {
        make_private_folder(&launch.data_directory)?;
        let asked_for = launch
            .extra_arguments
            .iter()
            .any(|argument| argument.starts_with("--user-agent"));
        let known = lock(&USER_AGENTS).get(&launch.program).cloned();
        let (browser, ended) = start(&launch, known.as_deref(), START_LIMIT).await?;
        if known.is_some() || asked_for {
            return Ok(browser);
        }
        let Some(user_agent) = headed_user_agent(&browser.inner.user_agent) else {
            return Ok(browser);
        };
        // Only a switch at start reaches its workers too, and only the running
        // browser can say what to put in it.
        lock(&USER_AGENTS).insert(launch.program.clone(), user_agent.clone());
        browser.end().await;
        // The next one can't have the profile until this one has let go of it.
        ended.await.context("the browser's thread ended")?;
        Ok(start(&launch, Some(&user_agent), START_LIMIT).await?.0)
    }

    /// Talks to a browser over its pipe.
    async fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        process: Option<mpsc::Sender<Supervise>>,
        data_directory: PathBuf,
        patience: Duration,
    ) -> Result<Browser> {
        let connection = Connection::new(writer)?;
        let (behind, behind_receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("headless-browser-frames".into())
            .spawn(move || flush_frames(behind_receiver))
            .context("couldn't start a thread")?;
        let shared = Arc::new(Shared {
            connection: connection.clone(),
            late_extensions: Arc::default(),
            registry: Mutex::default(),
            behind,
        });
        connection.listen(reader, LIMITS, {
            let shared = shared.clone();
            let process = process.clone();
            move |event| {
                if event.is_none()
                    && let Some(process) = &process
                {
                    // Reaps it; it may have been stopped already.
                    process.send(Supervise::Stop).ok();
                }
                shared.handle(event);
            }
        })?;
        let version = connection
            .call(None, "Browser.getVersion", json!({}))
            .await?;
        let product = version["product"].as_str().unwrap_or_default();
        let browser = Browser {
            inner: Arc::new(Inner {
                shared,
                version: product
                    .split_once('/')
                    .map_or(product, |(_, version)| version)
                    .to_string(),
                user_agent: version["userAgent"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                data_directory,
                patience,
                process,
            }),
        };
        connection
            .call(None, "Target.setAutoAttach", attach_to("page"))
            .await?;
        Ok(browser)
    }

    pub fn version(&self) -> &str {
        &self.inner.version
    }

    pub fn is_running(&self) -> bool {
        !self.inner.shared.connection.is_closed()
    }

    pub(crate) fn data_directory(&self) -> &Path {
        &self.inner.data_directory
    }

    pub(crate) async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        self.inner
            .shared
            .connection
            .call(session, method, params)
            .await
    }

    /// An error, rather than waiting for ever, when the browser does not answer.
    pub(crate) async fn in_time<T>(
        &self,
        doing: &str,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        within(self.inner.patience, work)
            .await
            .unwrap_or_else(|| Err(anyhow!("the browser did not answer in time to {doing}")))
    }

    /// As [`Browser::in_time`], and stops a browser that has gone silent. One
    /// that still says other things is only late with this.
    async fn limited<T>(&self, doing: &str, work: impl Future<Output = Result<T>>) -> Result<T> {
        if let Some(result) = within(self.inner.patience, work).await {
            return result;
        }
        let connection = &self.inner.shared.connection;
        if connection.quiet_for() < self.inner.patience / 2 {
            bail!("the browser did not answer in time to {doing}");
        }
        connection.abandon();
        if let Some(process) = &self.inner.process {
            process.send(Supervise::Stop).ok();
        }
        bail!("the browser did not answer in time to {doing}, and was stopped")
    }

    pub async fn new_page(
        &self,
        options: PageOptions,
    ) -> Result<(Page, UnboundedReceiver<PageSignal>)> {
        self.limited("open a page", self.open_page(options)).await
    }

    async fn open_page(
        &self,
        options: PageOptions,
    ) -> Result<(Page, UnboundedReceiver<PageSignal>)> {
        let shared = &self.inner.shared;
        let connection = &shared.connection;
        let creating = Creating::new(shared);
        let created = connection
            .call(
                None,
                "Target.createTarget",
                json!({"url": "about:blank", "newWindow": true}),
            )
            .await?;
        let target = created["targetId"]
            .as_str()
            .context("the browser made no page")?
            .to_string();
        let attached = lock(&shared.registry)
            .unclaimed
            .remove(&target)
            .map(|attached| attached.session);
        let session = match attached {
            Some(session) => session,
            None => connection
                .call(
                    None,
                    "Target.attachToTarget",
                    json!({"targetId": target, "flatten": true}),
                )
                .await?["sessionId"]
                .as_str()
                .context("the browser did not attach to its page")?
                .to_string(),
        };
        let (signals, receiver) = signals::unbounded();
        let (width, height) = options.size;
        let state = Arc::new(PageState::new(
            connection.clone(),
            session.clone(),
            target.clone(),
            View::new(width, height, options.scale, 1.),
            signals,
            shared.behind.clone(),
        ));
        {
            let mut registry = lock(&shared.registry);
            // Attached by hand, it may be listed as nobody's.
            registry.unclaimed.remove(&target);
            registry.pages.insert(session.clone(), state.clone());
            registry.download_folder = options.downloads.clone();
        }
        drop(creating);
        // From here a failure drops the page, which closes it.
        let page = Page::new(state.clone(), self.clone());

        let session = Some(session.as_str());
        let mut setup = vec![
            (session, "Page.enable", json!({})),
            (session, "Runtime.enable", json!({})),
            (session, "Inspector.enable", json!({})),
            (session, "Runtime.addBinding", json!({"name": IPC_BINDING})),
            (session, "Runtime.addBinding", helper_binding()),
            (
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                helper_script(),
            ),
            (session, "Target.setAutoAttach", attach_to("iframe")),
            (
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": BRIDGE}),
            ),
        ];
        setup.extend(options.scripts.iter().map(|script| {
            (
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": script}),
            )
        }));
        setup.push((
            session,
            "Page.setInterceptFileChooserDialog",
            json!({"enabled": true}),
        ));
        setup.push((
            session,
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": true}),
        ));
        if let Some(user_agent) = &options.user_agent {
            setup.push((
                session,
                "Emulation.setUserAgentOverride",
                json!({"userAgent": user_agent}),
            ));
        }
        setup.push((
            None,
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "allowAndName",
                "downloadPath": options.downloads.to_string_lossy(),
                "eventsEnabled": true,
            }),
        ));
        // Sent together: a page that waits may answer some only once it runs.
        let setup: Vec<_> = setup
            .into_iter()
            .map(|(session, method, params)| connection.request(session, method, params))
            .collect();
        let window = connection.request(
            None,
            "Browser.getWindowForTarget",
            json!({"targetId": target}),
        );
        let running = connection.request(session, "Runtime.runIfWaitingForDebugger", json!({}));
        for answer in setup.into_iter().chain([running]) {
            answer.await.context("the browser ended")??;
        }
        let window = window.await.context("the browser ended")??["windowId"].as_i64();
        lock(&state.data).window = window;
        state.apply_view();
        state.start_frames();
        page.navigate(&options.url);
        Ok((page, receiver))
    }

    pub(crate) fn close_page(&self, page: &PageState) {
        let shared = &self.inner.shared;
        shared.remove_page(&page.session);
        shared.discard_downloads_of(&page.session);
        let was_open = lock(&page.data).signals.take().is_some();
        page.drop_held();
        if was_open {
            shared.close_target(&page.target);
        }
    }

    /// Loads an unpacked extension and answers its id. Loading a folder again
    /// takes up its new files and keeps what the extension stored. A browser
    /// forgets these when it ends. One it takes only after this gave up waiting
    /// stays loaded: see [`Self::extensions_taken_late`].
    pub async fn load_extension(&self, folder: &Path) -> Result<String> {
        self.limited("load an extension", self.load_unpacked(folder, false))
            .await
    }

    /// The ids of the extensions this browser took only after
    /// [`Self::load_extension`] had given up on them, each told of once. They
    /// are loaded: one that is not wanted any more is removed like any other.
    pub fn extensions_taken_late(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.inner.shared.late_extensions))
    }

    /// An extension nobody is waiting for by the time the browser has it is
    /// taken out again, with what it stored: so only a `temporary` one. One of
    /// the user's holds what it stored before this browser started, whether
    /// this browser has had it or not, and is kept and told of.
    pub(crate) async fn load_unpacked(&self, folder: &Path, temporary: bool) -> Result<String> {
        let (sender, receiver) = oneshot::channel();
        let connection = self.inner.shared.connection.clone();
        let late = self.inner.shared.late_extensions.clone();
        let params = json!({"path": folder.to_string_lossy()});
        self.inner.shared.connection.send(
            None,
            "Extensions.loadUnpacked",
            params,
            Box::new(move |answer| {
                let Some(loaded) = sender.send(answer).err().and_then(Result::ok) else {
                    return;
                };
                if temporary {
                    let id = json!({"id": loaded["id"]});
                    connection.notify(None, "Extensions.uninstall", id);
                } else if let Some(id) = loaded["id"].as_str() {
                    lock(&late).push(id.to_string());
                }
            }),
        );
        let loaded = receiver.await.context("the browser is gone")??;
        Ok(loaded["id"]
            .as_str()
            .context("the browser gave the extension no id")?
            .to_string())
    }

    /// Takes a loaded extension out, along with what it stored.
    pub async fn remove_extension(&self, id: &str) -> Result<()> {
        self.limited("remove an extension", self.uninstall(id))
            .await
    }

    pub(crate) async fn uninstall(&self, id: &str) -> Result<()> {
        // With no page open Chromium never says that it has done it, so a blank
        // one is open meanwhile; being nobody's, it closes with the guard.
        let _creating = Creating::new(&self.inner.shared);
        let blank = json!({"url": "about:blank", "newWindow": true});
        self.call(None, "Target.createTarget", blank).await?;
        self.call(None, "Extensions.uninstall", json!({"id": id}))
            .await?;
        Ok(())
    }

    /// Asks the browser to close; dropping the handle then stops its process.
    async fn end(self) {
        let closing = self.call(None, "Browser.close", json!({}));
        if let Err(error) = self.limited("close", closing).await {
            log::debug!("headless browser: {error:#}");
        }
        drop(self);
    }
}

fn attach_to(kind: &str) -> Value {
    json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
        "filter": [{"type": kind}],
    })
}

fn helper_binding() -> Value {
    json!({"name": HELPER_BINDING, "executionContextName": HELPER_WORLD})
}

fn helper_script() -> Value {
    json!({"source": HELPERS, "worldName": HELPER_WORLD})
}

fn remove_download(file: &Path) {
    if let Err(error) = std::fs::remove_file(file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("couldn't remove {}: {error}", file.display());
    }
}

/// Makes the folder, if it is missing, for its user alone: cookies go there.
fn make_private_folder(folder: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(folder)
        .with_context(|| format!("couldn't make {}", folder.display()))
}

/// The browser and, for when it is gone, how it ended.
async fn start(
    launch: &Launch,
    user_agent: Option<&str>,
    limit: Duration,
) -> Result<(Browser, oneshot::Receiver<String>)> {
    let (reader, writer, process) = process::start(launch, user_agent, limit)?;
    let control = process.control;
    let connected = Browser::connect(
        reader,
        writer,
        Some(control.clone()),
        launch.data_directory.clone(),
        PATIENCE,
    );
    // The pipe alone does not say: something the browser started may hold it.
    let connected = within(limit, connected)
        .await
        .unwrap_or_else(|| Err(anyhow!("the browser did not answer in time to start")));
    match connected {
        Ok(browser) => {
            control
                .send(Supervise::Started)
                .context("the browser ended as it started")?;
            Ok((browser, process.ended))
        }
        Err(error) => {
            // Already stopped when its pipe closed.
            control.send(Supervise::Stop).ok();
            let ended = process.ended.await.unwrap_or_default();
            Err(error.context(format!(
                "{} did not start: {ended}",
                launch.program.display()
            )))
        }
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::connection::tests::{Peer, wait};
    use crate::{
        Area, Cookie, DialogKind, KeyInput, Modifiers, MouseButton, MouseInput, MouseKind,
        PageSignal, SameSite, SelectOption,
    };
    use base64::Engine as _;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    /// A browser that answers every command, and says what it was asked.
    struct Fake {
        commands: Receiver<Value>,
        writer: Arc<Mutex<Option<std::io::PipeWriter>>>,
    }

    fn write(writer: &Mutex<Option<std::io::PipeWriter>>, message: Value) {
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        if let Some(writer) = lock(writer).as_mut() {
            writer.write_all(&bytes).expect("the pipe is open");
        }
    }

    fn jpeg(width: u16, height: u16, mark: u8) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xc0, 0, 8, 8];
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes.extend([1, mark, 0xff, 0xd9]);
        bytes
    }

    fn encoded(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    impl Fake {
        fn start() -> (Self, Browser) {
            Self::start_patient_for(Duration::from_secs(20))
        }

        fn start_patient_for(patience: Duration) -> (Self, Browser) {
            Self::start_in(patience, std::env::temp_dir())
        }

        fn start_in(patience: Duration, data_directory: PathBuf) -> (Self, Browser) {
            let (peer, reader, writer) = Peer::pipes();
            let Peer {
                commands: asked,
                writer: answers,
            } = peer;
            let answers = Arc::new(Mutex::new(Some(answers)));
            let (sender, commands) = std::sync::mpsc::channel();
            std::thread::spawn({
                let answers = answers.clone();
                move || {
                    let mut pages = 0;
                    let mut resets = 0;
                    while let Ok(command) = asked.recv() {
                        let method = command["method"].as_str().unwrap_or_default().to_string();
                        let params = &command["params"];
                        let result = match method.as_str() {
                            "Browser.getVersion" => json!({
                                "product": "Chrome/151.0.7922.34",
                                "userAgent": "Mozilla/5.0 Chrome/151.0.0.0"
                            }),
                            "Target.createTarget" => {
                                pages += 1;
                                write(&answers, attached(&format!("page-{pages}"), None));
                                json!({"targetId": format!("page-{pages}")})
                            }
                            "Browser.getWindowForTarget" => json!({"windowId": 7}),
                            "Target.getTargets" => json!({"targetInfos": [
                                {"targetId": "worker", "url": "chrome-extension://abc/worker.js"},
                            ]}),
                            "Page.getNavigationHistory" => json!({"currentIndex": 2, "entries": [
                                {"id": 10, "url": "about:blank"},
                                {"id": 11, "url": "http://a.test/"},
                                {"id": 12, "url": "http://b.test/"},
                            ]}),
                            "Network.setCookie" => json!({"success": params["name"] != "bad"}),
                            "Network.getCookies" | "Storage.getCookies" => json!({"cookies": [
                                {"name": "a", "value": "secret", "domain": ".a.test", "path": "/",
                                 "httpOnly": true, "secure": true, "expires": 100.5,
                                 "sameSite": "Strict", "session": false},
                                {"name": "b", "value": "2", "domain": "b.test", "path": "/x",
                                 "httpOnly": false, "secure": false, "expires": -1,
                                 "session": true},
                            ]}),
                            "Runtime.evaluate" if params["expression"] == "throw" => json!({
                                "result": {},
                                "exceptionDetails": {"text": "Uncaught",
                                    "exception": {"description": "Error: no"}}
                            }),
                            // The focus is in the frame of context 10, inside
                            // a closed root.
                            "Runtime.evaluate"
                                if params["expression"] == "globalThis.zodeFocused?.()" =>
                            {
                                match params["contextId"].as_i64() {
                                    Some(10) => json!({"result": {"objectId": "host"}}),
                                    _ => json!({"result": {"value": null}}),
                                }
                            }
                            "DOM.describeNode" if params["objectId"] == "host" => json!({
                                "node": {"shadowRoots": [
                                    {"shadowRootType": "closed", "backendNodeId": 5},
                                ]}
                            }),
                            "DOM.resolveNode" => json!({"object": {"objectId": "root"}}),
                            "Runtime.callFunctionOn" => {
                                match params["functionDeclaration"].as_str() {
                                    Some(function) if function.contains("zodeWithin") => {
                                        json!({"result": {"objectId": "field"}})
                                    }
                                    Some(function) if function.contains("zodeCopy") => {
                                        json!({"result": {"value": {"text": "taken"}}})
                                    }
                                    _ => json!({"result": {"value": true}}),
                                }
                            }
                            "Runtime.evaluate" => json!({"result": {"value": [1, "two"]}}),
                            _ => json!({}),
                        };
                        // As while a navigation is moving to another process.
                        if method == "Page.resetNavigationHistory" {
                            resets += 1;
                        }
                        let asks_focus = params["expression"] == "globalThis.zodeFocused?.()";
                        // The page moves on as it is asked about its focus.
                        if asks_focus && params["contextId"] == 77 {
                            let frame = json!({"id": "page-1", "loaderId": "next", "url": "http://b.test/"});
                            write(
                                &answers,
                                json!({"method": "Page.frameNavigated",
                                "params": {"frame": frame}, "sessionId": "session-page-1"}),
                            );
                        }
                        if params["path"]
                            .as_str()
                            .is_some_and(|path| path.contains("silent") || path.contains("late"))
                            || (asks_focus && params["contextId"] == 88)
                        {
                            // Never answered, or by the test itself.
                        } else if method == "Page.resetNavigationHistory" && resets == 1 {
                            let error = json!({"message": "Not attached to an active page"});
                            write(&answers, json!({"id": command["id"], "error": error}));
                        } else {
                            write(&answers, json!({"id": command["id"], "result": result}));
                        }
                        if sender.send(command).is_err() {
                            break;
                        }
                    }
                }
            });
            let browser = wait(Browser::connect(
                reader,
                writer,
                None,
                data_directory,
                patience,
            ))
            .expect("a browser");
            let fake = Self {
                commands,
                writer: answers,
            };
            (fake, browser)
        }

        fn say(&self, message: Value) {
            write(&self.writer, message);
        }

        fn end(&self) {
            lock(&self.writer).take();
        }

        /// The next command of this method, skipping others.
        fn asked(&self, method: &str) -> Value {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.commands.recv_timeout(left) {
                    Ok(command) if command["method"] == method => return command,
                    Ok(_) => {}
                    Err(_) => panic!("never asked {method}"),
                }
            }
        }

        fn sent(&self) -> Vec<Value> {
            let mut commands = Vec::new();
            loop {
                match self.commands.recv_timeout(Duration::from_millis(300)) {
                    Ok(command) => commands.push(command),
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                        return commands;
                    }
                }
            }
        }

        fn event(&self, method: &str, params: Value) {
            self.say(json!({"method": method, "params": params, "sessionId": "session-page-1"}));
        }

        fn context(&self, id: i64, frame: &str, origin: &str, name: &str, default: bool) {
            self.event(
                "Runtime.executionContextCreated",
                json!({"context": {"id": id, "origin": origin, "name": name,
                    "auxData": {"frameId": frame, "isDefault": default}}}),
            );
        }
    }

    fn attached(target: &str, opener: Option<&str>) -> Value {
        let mut info = json!({"targetId": target, "type": "page"});
        if let Some(opener) = opener {
            info["openerId"] = json!(opener);
            info["canAccessOpener"] = json!(true);
        }
        json!({"method": "Target.attachedToTarget", "params": {
            "sessionId": format!("session-{target}"), "targetInfo": info,
            "waitingForDebugger": true}})
    }

    fn options() -> PageOptions {
        PageOptions {
            url: "http://a.test/".into(),
            size: (800, 600),
            scale: 2.,
            user_agent: None,
            scripts: vec!["window.first = 1".into()],
            downloads: PathBuf::from("/downloads"),
        }
    }

    fn open(browser: &Browser) -> (Page, UnboundedReceiver<PageSignal>) {
        let browser = browser.clone();
        wait(async move { browser.new_page(options()).await }).expect("a page")
    }

    fn next(signals: &mut UnboundedReceiver<PageSignal>) -> PageSignal {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match signals.try_recv() {
                Ok(signal) => return signal,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("no signal: {error}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_launch_says_so_and_its_new_profile_is_the_users_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().expect("a folder");
        let data_directory = temporary.path().join("profile");
        let launch = Launch {
            program: PathBuf::from("/bin/false"),
            data_directory: data_directory.clone(),
            extra_arguments: Vec::new(),
        };
        let error = wait(Browser::launch(launch)).err().expect("no browser");
        assert!(
            format!("{error:#}").contains("/bin/false did not start"),
            "{error:#}"
        );
        let mode = std::fs::metadata(&data_directory)
            .expect("made")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_new_page_is_set_up_before_it_loads_its_address() {
        let (fake, browser) = Fake::start();
        assert_eq!(browser.version(), "151.0.7922.34");
        let (_page, _signals) = open(&browser);
        let sent = fake.sent();
        let methods: Vec<&str> = sent.iter().filter_map(|c| c["method"].as_str()).collect();
        let at = |method: &str| {
            methods
                .iter()
                .position(|m| *m == method)
                .unwrap_or_else(|| panic!("{method} in {methods:?}"))
        };
        assert!(at("Target.setAutoAttach") < at("Target.createTarget"));
        assert!(
            at("Page.addScriptToEvaluateOnNewDocument") < at("Runtime.runIfWaitingForDebugger")
        );
        assert!(at("Runtime.runIfWaitingForDebugger") < at("Page.navigate"));
        assert!(at("Emulation.setDeviceMetricsOverride") < at("Page.navigate"));
        let auto = &sent[at("Target.setAutoAttach")]["params"];
        assert_eq!(auto["waitForDebuggerOnStart"], true);
        let size = &sent[at("Browser.setContentsSize")]["params"];
        assert_eq!(
            (size["width"].as_i64(), size["height"].as_i64()),
            (Some(1600), Some(1200))
        );
        assert!(
            sent.iter()
                .any(|c| c["params"]["source"] == "window.first = 1")
        );
        assert_eq!(sent[at("Page.navigate")]["sessionId"], "session-page-1");
        assert_eq!(
            sent[at("Browser.setDownloadBehavior")]["params"]["downloadPath"],
            "/downloads"
        );
    }

    /// What was asked of or about one page, in order.
    fn sent_about(fake: &Fake, target: &str) -> Vec<String> {
        let session = format!("session-{target}");
        fake.sent()
            .iter()
            .filter(|command| {
                command["sessionId"] == *session || command["params"]["targetId"] == target
            })
            .filter_map(|command| command["method"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn a_window_that_cannot_reach_its_opener_is_never_run() {
        let (fake, browser) = Fake::start();
        let (_page, _signals) = open(&browser);
        fake.sent();
        let mut link = attached("link", Some("page-1"));
        link["params"]["targetInfo"]["canAccessOpener"] = json!(false);
        fake.say(link);
        assert_eq!(
            sent_about(&fake, "link"),
            [
                "Page.stopLoading",
                "Fetch.enable",
                "Emulation.setScriptExecutionDisabled",
                "Target.closeTarget",
            ]
        );
    }

    #[test]
    fn a_popup_is_closed_before_it_loads_and_its_address_reported() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.sent();
        fake.say(attached("popup", Some("page-1")));
        press(&_page);
        fake.event(
            "Page.windowOpen",
            json!({"url": "http://pop.test/", "userGesture": true}),
        );
        assert_eq!(
            next(&mut signals),
            PageSignal::WindowRequested("http://pop.test/".into())
        );
        // Kept from running and asking, closed, and only then let go: its opener
        // waits for that.
        assert_eq!(
            sent_about(&fake, "popup"),
            [
                "Page.stopLoading",
                "Fetch.enable",
                "Emulation.setScriptExecutionDisabled",
                "Target.closeTarget",
                "Runtime.runIfWaitingForDebugger",
            ]
        );
    }

    fn press(page: &Page) {
        page.mouse(MouseInput {
            kind: MouseKind::Down,
            x: 1.,
            y: 1.,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: Modifiers::default(),
        });
    }

    fn navigation_asked(fake: &Fake, disposition: &str, address: &str) {
        fake.event(
            "Page.frameRequestedNavigation",
            json!({"frameId": "page-1", "url": address, "disposition": disposition}),
        );
    }

    #[test]
    fn a_link_asked_for_in_a_new_tab_reports_its_address() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        press(&page);
        navigation_asked(&fake, "currentTab", "http://same.test/");
        navigation_asked(&fake, "download", "http://file.test/");
        for (disposition, address) in [
            ("newTab", "http://tab.test/"),
            ("newWindow", "http://window.test/"),
        ] {
            press(&page);
            navigation_asked(&fake, disposition, address);
            assert_eq!(
                next(&mut signals),
                PageSignal::WindowRequested(address.into())
            );
        }
    }

    #[test]
    fn a_window_is_asked_for_once_for_each_press_and_never_without_one() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        let ask = |address: &str| {
            fake.event(
                "Page.windowOpen",
                json!({"url": address, "userGesture": true}),
            );
            navigation_asked(&fake, "newTab", address);
        };
        // The answer to a script comes after the events before it were read.
        let read = || {
            wait(page.evaluate("1")).expect("answered").expect("value");
        };
        ask("http://unasked.test/");
        read();
        press(&page);
        ask("http://first.test/");
        ask("http://second.test/");
        read();
        assert_eq!(
            next(&mut signals),
            PageSignal::WindowRequested("http://first.test/".into())
        );
        page.key(KeyInput {
            down: true,
            key: "Enter".into(),
            text: None,
            repeat: false,
            modifiers: Modifiers::default(),
        });
        ask("http://third.test/");
        assert_eq!(
            next(&mut signals),
            PageSignal::WindowRequested("http://third.test/".into())
        );
        read();
        assert!(signals.try_recv().is_err());
    }

    #[test]
    fn loads_addresses_and_dialogs_are_reported() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        fake.event("Page.frameStoppedLoading", json!({"frameId": "page-1"}));
        fake.event("Page.frameStartedLoading", json!({"frameId": "inner"}));
        fake.event("Page.frameStartedLoading", json!({"frameId": "page-1"}));
        assert_eq!(next(&mut signals), PageSignal::LoadStarted);
        fake.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "inner", "parentId": "page-1", "url": "http://in.test/"}}),
        );
        fake.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "page-1", "url": "http://a.test/", "urlFragment": "#x"}}),
        );
        assert_eq!(
            next(&mut signals),
            PageSignal::Url("http://a.test/#x".into())
        );
        fake.event(
            "Page.navigatedWithinDocument",
            json!({"frameId": "page-1", "url": "http://a.test/y"}),
        );
        assert_eq!(
            next(&mut signals),
            PageSignal::Url("http://a.test/y".into())
        );
        fake.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "page-1", "url": "chrome-error://chromewebdata/",
                "unreachableUrl": "http://down.test/"}}),
        );
        assert_eq!(
            next(&mut signals),
            PageSignal::Url("http://down.test/".into())
        );
        fake.event("Page.frameStoppedLoading", json!({"frameId": "page-1"}));
        assert_eq!(next(&mut signals), PageSignal::LoadFinished);
        fake.event(
            "Page.javascriptDialogOpening",
            json!({"type": "prompt", "message": "name?", "defaultPrompt": "me",
                "url": "http://user:word@in.test:8080/a?b=1#c"}),
        );
        let PageSignal::Dialog(dialog) = next(&mut signals) else {
            panic!("a dialog");
        };
        assert_eq!(dialog.kind, DialogKind::Prompt);
        assert_eq!(dialog.url, "http://in.test:8080");
        assert_eq!(
            (dialog.message.as_str(), dialog.default_text.as_str()),
            ("name?", "me")
        );
        page.answer_dialog(true, Some("you"));
        let answer = fake.asked("Page.handleJavaScriptDialog");
        assert_eq!(
            answer["params"],
            json!({"accept": true, "promptText": "you"})
        );
    }

    fn post(fake: &Fake, context: i64, text: &str) {
        fake.event(
            "Runtime.bindingCalled",
            json!({"name": "__zodeIpc", "payload": text, "executionContextId": context}),
        );
    }

    fn message(text: impl Into<String>) -> PageSignal {
        PageSignal::Message {
            text: text.into(),
            origin: "http://a.test".into(),
        }
    }

    #[test]
    fn only_the_main_frame_is_heard_and_says_its_origin() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.context(1, "page-1", "http://a.test", "", true);
        fake.context(2, "inner", "http://in.test", "", true);
        post(&fake, 2, "inner");
        post(&fake, 3, "nobody");
        post(&fake, 1, "top");
        assert_eq!(next(&mut signals), message("top"));
    }

    #[test]
    fn a_message_no_reader_takes_is_dropped() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.context(1, "page-1", "http://a.test", "", true);
        post(&fake, 1, &"x".repeat(256 * 1024 + 1));
        let largest = "y".repeat(256 * 1024);
        post(&fake, 1, &largest);
        assert_eq!(next(&mut signals), message(largest));
    }

    #[test]
    fn only_so_many_messages_wait_and_the_newest_are_dropped() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        fake.context(1, "page-1", "http://a.test", "", true);
        for number in 0..100 {
            post(&fake, 1, &number.to_string());
        }
        fake.event(
            "Page.navigatedWithinDocument",
            json!({"frameId": "page-1", "url": "http://a.test/#end"}),
        );
        // Its answer comes after the events have been read.
        wait(page.evaluate("1")).expect("answered").expect("value");
        for number in 0..64 {
            assert_eq!(next(&mut signals), message(number.to_string()));
        }
        assert_eq!(
            next(&mut signals),
            PageSignal::Url("http://a.test/#end".into())
        );
    }

    #[test]
    fn a_field_of_a_document_since_replaced_gets_no_files() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        let show = |loader: &str| {
            fake.event(
                "Page.frameNavigated",
                json!({"frame": {"id": "page-1", "loaderId": loader,
                    "url": "http://a.test/", "securityOrigin": "http://a.test"}}),
            );
        };
        let mut chooser = |node: i64| {
            fake.event(
                "Page.fileChooserOpened",
                json!({"mode": "selectSingle", "backendNodeId": node}),
            );
            loop {
                if let PageSignal::FileChooserOpened(chooser) = next(&mut signals) {
                    return chooser;
                }
            }
        };
        show("first");
        let old = chooser(5);
        show("second");
        let (one, two) = (chooser(5), chooser(6));
        page.choose_files(old, vec!["/old".into()]);
        page.choose_files(one, vec!["/one".into()]);
        page.choose_files(two, vec!["/two".into()]);
        let given: Vec<_> = fake
            .sent()
            .into_iter()
            .filter(|command| command["method"] == "DOM.setFileInputFiles")
            .map(|command| command["params"].clone())
            .collect();
        assert_eq!(
            given,
            [
                json!({"files": ["/one"], "backendNodeId": 5}),
                json!({"files": ["/two"], "backendNodeId": 6}),
            ]
        );
    }

    fn pasting_contexts(fake: &Fake, page: &Page) {
        fake.context(1, "page-1", "http://a.test", "", true);
        fake.context(9, "page-1", "http://a.test", "zode-helpers", false);
        fake.context(10, "inner", "http://a.test", "zode-helpers", false);
        wait(page.evaluate("1")).expect("answered").expect("value");
        fake.sent();
    }

    fn type_x(page: &Page) {
        page.insert_text("x");
    }

    #[test]
    fn pasting_is_handed_to_the_element_inside_the_closed_root_before_what_follows() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        pasting_contexts(&fake, &page);

        page.paste("a");
        type_x(&page);
        let sent = fake.sent();
        let given = sent
            .iter()
            .position(|command| {
                command["params"]["functionDeclaration"]
                    .as_str()
                    .is_some_and(|function| function.contains("zodePaste"))
            })
            .expect("given");
        assert_eq!(
            sent[given]["params"]["arguments"],
            json!([{"objectId": "field"}, {"value": {"text": "a", "key": null}}])
        );
        assert_eq!(sent[given]["params"]["executionContextId"], 10);
        let resolved = sent
            .iter()
            .find(|command| command["method"] == "DOM.resolveNode")
            .expect("resolved");
        // In the editor's own world, never the page's.
        assert_eq!(resolved["params"]["executionContextId"], 10);
        let typed: Vec<usize> = sent
            .iter()
            .enumerate()
            .filter(|(_, command)| command["method"] == "Input.insertText")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(typed.len(), 1);
        assert!(typed.first().is_some_and(|typed| *typed > given));

        fake.event(
            "Runtime.executionContextDestroyed",
            json!({"executionContextId": 10}),
        );
        wait(page.evaluate("1")).expect("answered").expect("value");
        page.paste("b");
        assert_eq!(fake.asked("Input.insertText")["params"]["text"], "b");
    }

    #[test]
    fn copying_answers_what_the_focused_element_gave() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        assert_eq!(
            wait(page.copy(false)).expect("answered").expect("no error"),
            None
        );
        pasting_contexts(&fake, &page);
        assert_eq!(
            wait(page.copy(true)).expect("answered").expect("no error"),
            Some("taken".into())
        );
    }

    #[test]
    fn a_frame_of_another_site_gets_the_editors_scripts_on_a_session_of_its_own() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.context(1, "page-1", "http://a.test", "", true);
        fake.sent();
        fake.event(
            "Target.attachedToTarget",
            json!({"sessionId": "session-frame", "waitingForDebugger": true,
                "targetInfo": {"targetId": "inner", "type": "iframe"}}),
        );
        let sent: Vec<Value> = fake
            .sent()
            .into_iter()
            .filter(|command| command["sessionId"] == "session-frame")
            .collect();
        let methods: Vec<&str> = sent.iter().filter_map(|c| c["method"].as_str()).collect();
        assert_eq!(
            methods,
            [
                "Runtime.enable",
                "Page.enable",
                "Runtime.addBinding",
                "Page.addScriptToEvaluateOnNewDocument",
                "Target.setAutoAttach",
                "Page.setInterceptFileChooserDialog",
                "Runtime.runIfWaitingForDebugger",
            ]
        );
        // Its context numbers are its own.
        fake.say(
            json!({"method": "Runtime.executionContextCreated", "sessionId": "session-frame",
            "params": {"context": {"id": 1, "origin": "http://in.test", "name": "zode-helpers",
                "auxData": {"frameId": "inner", "isDefault": false}}}}),
        );
        fake.say(
            json!({"method": "Runtime.bindingCalled", "sessionId": "session-frame",
            "params": {"name": "__zodeHelper", "executionContextId": 1,
                "payload": r#"{"kind":"cursor","cursor":"text"}"#}}),
        );
        assert_eq!(next(&mut signals), PageSignal::Cursor("text".into()));
        post(&fake, 1, "still the page's");
        assert_eq!(next(&mut signals), message("still the page's"));
    }

    fn attach_frame(fake: &Fake) {
        fake.event(
            "Target.attachedToTarget",
            json!({"sessionId": "session-frame", "waitingForDebugger": true,
                "targetInfo": {"targetId": "inner", "type": "iframe"}}),
        );
    }

    fn frame_event(fake: &Fake, method: &str, params: Value) {
        fake.say(json!({"method": method, "params": params, "sessionId": "session-frame"}));
    }

    #[test]
    fn a_dialog_of_a_frame_of_another_site_is_answered_on_the_pages_session() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        attach_frame(&fake);
        // Where the browser says it, and the only place it takes the answer.
        fake.event(
            "Page.javascriptDialogOpening",
            json!({"type": "confirm", "message": "sure?", "frameId": "inner",
                "url": "http://in.test/a"}),
        );
        let PageSignal::Dialog(dialog) = next(&mut signals) else {
            panic!("a dialog");
        };
        assert_eq!(
            (dialog.kind, dialog.url.as_str()),
            (DialogKind::Confirm, "http://in.test")
        );
        page.answer_dialog(true, None);
        let answer = fake.asked("Page.handleJavaScriptDialog");
        assert_eq!(answer["sessionId"], "session-page-1");
    }

    #[test]
    fn a_file_field_of_a_frame_of_another_site_is_given_its_files_on_the_frames_session() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        attach_frame(&fake);
        let show = |loader: &str| {
            frame_event(
                &fake,
                "Page.frameNavigated",
                json!({"frame": {"id": "inner", "parentId": "page-1", "loaderId": loader,
                    "url": "http://in.test/"}}),
            );
        };
        show("first");
        frame_event(
            &fake,
            "Page.fileChooserOpened",
            json!({"frameId": "inner", "mode": "selectMultiple", "backendNodeId": 4}),
        );
        let PageSignal::FileChooserOpened(chooser) = next(&mut signals) else {
            panic!("a file chooser");
        };
        assert!(chooser.multiple);
        page.choose_files(chooser.clone(), vec!["/one".into()]);
        let given = fake.asked("DOM.setFileInputFiles");
        assert_eq!(given["sessionId"], "session-frame");
        assert_eq!(
            given["params"],
            json!({"files": ["/one"], "backendNodeId": 4})
        );

        // The frame may be another site's by now, counting its fields alike.
        show("second");
        wait(page.evaluate("1")).expect("answered").expect("value");
        fake.sent();
        page.choose_files(chooser, vec!["/two".into()]);
        assert!(
            !fake
                .sent()
                .iter()
                .any(|command| command["method"] == "DOM.setFileInputFiles")
        );
    }

    #[test]
    fn a_frame_of_another_site_asks_for_a_window_once_for_each_press() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        attach_frame(&fake);
        let opens = |address: &str| {
            frame_event(
                &fake,
                "Page.windowOpen",
                json!({"url": address, "userGesture": true}),
            );
        };
        let navigates = |address: &str| {
            frame_event(
                &fake,
                "Page.frameRequestedNavigation",
                json!({"frameId": "inner", "url": address, "disposition": "newTab"}),
            );
        };
        opens("http://unasked.test/");
        wait(page.evaluate("1")).expect("answered").expect("value");
        press(&page);
        opens("http://first.test/");
        navigates("http://second.test/");
        assert_eq!(
            next(&mut signals),
            PageSignal::WindowRequested("http://first.test/".into())
        );
        press(&page);
        navigates("http://third.test/");
        assert_eq!(
            next(&mut signals),
            PageSignal::WindowRequested("http://third.test/".into())
        );
    }

    /// Asks for the extension on a thread of its own, as the answer may be late.
    fn loading(browser: &Browser, folder: &'static str) -> Receiver<Result<String>> {
        let asking = browser.clone();
        let (sender, loaded) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let loaded = futures::executor::block_on(asking.load_extension(Path::new(folder)));
            sender.send(loaded).ok();
        });
        loaded
    }

    /// Until nobody waits any more, with a browser that still says other things.
    fn given_up(fake: &Fake, loaded: &Receiver<Result<String>>) {
        loop {
            match loaded.recv_timeout(Duration::from_millis(50)) {
                Ok(loaded) => return assert!(loaded.is_err()),
                Err(RecvTimeoutError::Timeout) => {
                    fake.say(json!({"method": "Nothing.happened", "params": {}}));
                }
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn answer_load(fake: &Fake, command: &Value) {
        fake.say(json!({"id": command["id"], "result": {"id": "abc"}}));
    }

    fn uninstalls(fake: &Fake) -> usize {
        fake.sent()
            .iter()
            .filter(|command| command["method"] == "Extensions.uninstall")
            .count()
    }

    #[test]
    fn an_extension_loaded_again_too_late_keeps_what_it_stored() {
        let (fake, browser) = Fake::start_patient_for(Duration::from_millis(400));
        let loaded = loading(&browser, "late");
        answer_load(&fake, &fake.asked("Extensions.loadUnpacked"));
        let id = loaded.recv_timeout(Duration::from_secs(5)).expect("loaded");
        assert_eq!(id.expect("an id"), "abc");

        let loaded = loading(&browser, "late");
        let command = fake.asked("Extensions.loadUnpacked");
        given_up(&fake, &loaded);
        answer_load(&fake, &command);
        assert_eq!(uninstalls(&fake), 0);
    }

    /// A browser that has just started has had none of the user's extensions,
    /// and they hold what they stored before it did.
    #[test]
    fn an_extension_this_browser_never_had_keeps_what_it_stored_too() {
        let (fake, browser) = Fake::start_patient_for(Duration::from_millis(400));
        for _ in 0..2 {
            let loaded = loading(&browser, "late");
            let command = fake.asked("Extensions.loadUnpacked");
            given_up(&fake, &loaded);
            answer_load(&fake, &command);
            assert_eq!(uninstalls(&fake), 0);
            // Loaded all the same, and so to be removed when it is not wanted.
            assert_eq!(browser.extensions_taken_late(), ["abc"]);
            assert!(browser.extensions_taken_late().is_empty(), "told of once");
        }
    }

    #[test]
    fn a_late_extension_asked_for_again_meanwhile_is_kept() {
        let (fake, browser) = Fake::start_patient_for(Duration::from_millis(400));
        let first = loading(&browser, "late");
        let first_command = fake.asked("Extensions.loadUnpacked");
        given_up(&fake, &first);
        let second = loading(&browser, "late");
        let second_command = fake.asked("Extensions.loadUnpacked");
        answer_load(&fake, &first_command);
        answer_load(&fake, &second_command);
        let id = second.recv_timeout(Duration::from_secs(5)).expect("loaded");
        assert_eq!(id.expect("an id"), "abc");
        assert_eq!(uninstalls(&fake), 0);
    }

    #[test]
    fn the_extension_that_clears_data_is_taken_out_however_late() {
        let temporary = tempfile::tempdir().expect("a folder");
        let data_directory = temporary.path().join("late");
        std::fs::create_dir(&data_directory).expect("made");
        let (fake, browser) = Fake::start_in(Duration::from_millis(400), data_directory);
        let (page, _signals) = open(&browser);

        let cleared = page.clear_data();
        answer_load(&fake, &fake.asked("Extensions.loadUnpacked"));
        // The pretended worker refuses; it was loaded all the same.
        assert!(wait(cleared).expect("answered").is_err());
        assert_eq!(uninstalls(&fake), 1);

        let cleared = page.clear_data();
        let command = fake.asked("Extensions.loadUnpacked");
        assert!(wait(cleared).expect("answered").is_err());
        answer_load(&fake, &command);
        assert_eq!(uninstalls(&fake), 1);
        assert!(
            browser.extensions_taken_late().is_empty(),
            "it is gone again"
        );
    }

    #[test]
    fn an_extension_is_removed_with_a_page_open_to_hear_of_it() {
        let (fake, browser) = Fake::start();
        wait(async move { browser.remove_extension("abc").await }).expect("removed");
        let methods: Vec<String> = fake
            .sent()
            .iter()
            .filter_map(|command| command["method"].as_str().map(str::to_string))
            .filter(|method| method.starts_with("Target.") || method.starts_with("Extensions."))
            .filter(|method| method != "Target.setAutoAttach")
            .collect();
        assert_eq!(
            methods,
            [
                "Target.createTarget",
                "Extensions.uninstall",
                "Target.closeTarget"
            ]
        );
    }

    #[test]
    fn only_the_helper_can_open_a_menu_or_name_the_cursor() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        fake.context(1, "page-1", "http://a.test", "", true);
        fake.context(3, "page-1", "http://a.test", "zode-helpers", false);
        let cursor = |context: i64, name: &str| {
            fake.event(
                "Runtime.bindingCalled",
                json!({"name": "__zodeHelper", "executionContextId": context,
                    "payload": json!({"kind": "cursor", "cursor": name}).to_string()}),
            );
        };
        cursor(1, "forged");
        cursor(3, "pointer");
        assert_eq!(next(&mut signals), PageSignal::Cursor("pointer".into()));
        let options: Vec<Value> = (0..1500)
            .map(|index| json!(["x".repeat(1000), index == 1, (index == 1).then_some("g")]))
            .collect();
        fake.event(
            "Runtime.bindingCalled",
            json!({"name": "__zodeHelper", "executionContextId": 3, "payload": json!({
                "kind": "select", "options": options, "selected": 1,
                "x": 1, "y": 2, "width": 3, "height": 4}).to_string()}),
        );
        let PageSignal::SelectOpened(menu) = next(&mut signals) else {
            panic!("a menu");
        };
        assert_eq!(menu.options.len(), 1000);
        assert_eq!(
            menu.options[1],
            SelectOption {
                label: "x".repeat(300),
                disabled: true,
                group: Some("g".into())
            }
        );
        assert_eq!((menu.selected, menu.x, menu.height), (Some(1), 1., 4.));
        page.choose_option(Some(4));
        let chosen = fake.asked("Runtime.evaluate");
        assert_eq!(chosen["params"]["contextId"], 3);
        assert_eq!(chosen["params"]["expression"], "zodeChooseOption(4)");
    }

    fn frame(fake: &Fake, number: u8) {
        fake.event(
            "Page.screencastFrame",
            json!({"data": encoded(&jpeg(1600, 1200, number)), "sessionId": number,
                "metadata": {}}),
        );
    }

    fn mark(signal: PageSignal) -> u8 {
        let PageSignal::Frame(frame) = signal else {
            panic!("a frame, not {signal:?}");
        };
        assert_eq!((frame.width, frame.height), (1600, 1200));
        frame.jpeg[frame.jpeg.len() - 3]
    }

    #[test]
    fn a_slow_reader_gets_one_queued_frame_and_then_the_newest() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.sent();
        for number in 1..=5 {
            frame(&fake, number);
        }
        let acknowledged = fake
            .sent()
            .iter()
            .filter(|c| c["method"] == "Page.screencastFrameAck")
            .count();
        assert_eq!(acknowledged, 5);
        assert_eq!(mark(next(&mut signals)), 1);
        assert_eq!(mark(next(&mut signals)), 5);
        std::thread::sleep(Duration::from_millis(100));
        assert!(signals.try_recv().is_err(), "the frames between are gone");
    }

    #[test]
    fn a_hidden_page_stops_its_frames() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        fake.sent();
        page.set_visible(false);
        fake.asked("Page.stopScreencast");
        frame(&fake, 1);
        std::thread::sleep(Duration::from_millis(100));
        assert!(signals.try_recv().is_err());
        page.set_visible(true);
        fake.asked("Page.startScreencast");
    }

    #[test]
    fn input_and_size_are_in_the_zoomed_pages_pixels() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        fake.sent();
        page.resize(900, 600, 2., 1.5);
        let size = fake.asked("Browser.setContentsSize");
        assert_eq!(size["params"]["width"], 1800);
        let metrics = fake.asked("Emulation.setDeviceMetricsOverride");
        assert_eq!(metrics["params"]["width"], 600);
        assert_eq!(metrics["params"]["height"], 400);
        assert_eq!(metrics["params"]["scale"].as_f64(), Some(3.));
        page.mouse(MouseInput {
            kind: MouseKind::Down,
            x: 10.,
            y: 20.,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: Modifiers::default(),
        });
        let press = fake.asked("Input.dispatchMouseEvent");
        assert_eq!(press["params"]["x"].as_f64(), Some(30.));
        page.key(KeyInput {
            down: true,
            key: "a".into(),
            text: Some("a".into()),
            repeat: false,
            modifiers: Modifiers::default(),
        });
        assert_eq!(fake.asked("Input.dispatchKeyEvent")["params"]["text"], "a");
        page.insert_text("xin chào");
        assert_eq!(fake.asked("Input.insertText")["params"]["text"], "xin chào");
    }

    #[test]
    fn the_blank_page_it_started_from_is_not_kept_in_history() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        fake.sent();
        let load = |address: &str| {
            fake.event(
                "Page.frameNavigated",
                json!({"frame": {"id": "page-1", "url": address}}),
            );
            fake.event("Page.frameStoppedLoading", json!({"frameId": "page-1"}));
            fake.sent()
                .iter()
                .filter(|c| c["method"] == "Page.resetNavigationHistory")
                .count()
        };
        assert_eq!(load("about:blank"), 0);
        assert_eq!(load("http://a.test/"), 1, "once it has loaded");
        assert_eq!(
            load("http://b.test/"),
            1,
            "again, the first one was refused"
        );
        assert_eq!(load("http://c.test/"), 0);
        page.go_back();
        assert_eq!(
            fake.asked("Page.navigateToHistoryEntry")["params"]["entryId"],
            11
        );
    }

    #[test]
    fn a_composed_word_is_shown_with_the_caret_after_it() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        // Lengths as the browser counts them: UTF-16 units.
        for (text, length) in [("tiế", 3), ("𝄞", 2), ("", 0)] {
            page.compose(text);
            assert_eq!(
                fake.asked("Input.imeSetComposition")["params"],
                json!({"text": text, "selectionStart": length, "selectionEnd": length})
            );
        }
    }

    #[test]
    fn cookies_are_read_set_one_by_one_and_never_shown() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        let cookies = wait(page.cookies(Some("http://a.test/")))
            .expect("answered")
            .expect("cookies");
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].expires, Some(100));
        assert_eq!(cookies[0].same_site, Some(SameSite::Strict));
        assert_eq!(cookies[1].expires, None);
        assert!(!format!("{cookies:?}").contains("secret"));
        assert_eq!(
            fake.asked("Network.getCookies")["params"]["urls"],
            json!(["http://a.test/"])
        );
        let host_only = Cookie {
            name: "bad".into(),
            domain: "a.test".into(),
            path: "/p".into(),
            ..Cookie::default()
        };
        let taken = wait(page.set_cookies(vec![cookies[0].clone(), host_only, cookies[1].clone()]))
            .expect("answered")
            .expect("set");
        assert_eq!(taken, 2);
        let first = fake.asked("Network.setCookie")["params"].clone();
        assert_eq!(first["domain"], ".a.test");
        assert_eq!(first["sameSite"], "Strict");
        assert_eq!(first["expires"], 100);
        let second = fake.asked("Network.setCookie")["params"].clone();
        assert_eq!(second["url"], "http://a.test/p");
        assert!(second.get("domain").is_none());
        assert!(second.get("expires").is_none());
        assert_eq!(
            wait(page.set_cookies(Vec::new()))
                .expect("answered")
                .expect("set"),
            0
        );
    }

    #[test]
    fn a_script_answers_its_value_or_its_throw() {
        let (_fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        let value = wait(page.evaluate("[1,'two']"))
            .expect("answered")
            .expect("a value");
        assert_eq!(value, json!([1, "two"]));
        let error = wait(page.evaluate("throw"))
            .expect("answered")
            .expect_err("a throw");
        assert!(error.to_string().contains("Error: no"), "{error:#}");
    }

    #[test]
    fn a_rectangle_is_measured_from_the_scrolled_corner() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        fake.sent();
        let empty = page.screenshot(Area::Rectangle {
            x: 0.,
            y: 0.,
            width: 0.,
            height: 5.,
        });
        assert!(wait(empty).expect("answered").is_err());
    }

    #[test]
    fn downloads_report_where_they_were_saved() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        for (guid, state) in [("g1", "completed"), ("g2", "canceled")] {
            fake.say(json!({"method": "Browser.downloadWillBegin", "params": {
                "frameId": "page-1", "guid": guid, "suggestedFilename": "a.txt", "url": "u"}}));
            assert_eq!(
                next(&mut signals),
                PageSignal::DownloadStarted {
                    id: guid.into(),
                    suggested_name: "a.txt".into()
                }
            );
            fake.say(json!({"method": "Browser.downloadProgress", "params": {
                "guid": guid, "state": state}}));
            assert_eq!(
                next(&mut signals),
                PageSignal::DownloadFinished {
                    id: guid.into(),
                    file: (state == "completed").then(|| PathBuf::from("/downloads").join(guid))
                }
            );
        }
    }

    fn begin_download(fake: &Fake, guid: &str) {
        fake.say(json!({"method": "Browser.downloadWillBegin", "params": {
            "frameId": "page-1", "guid": guid, "suggestedFilename": "a.txt", "url": "u"}}));
    }

    fn cancelled(fake: &Fake) -> Vec<String> {
        let mut guids: Vec<String> = fake
            .sent()
            .iter()
            .filter(|command| command["method"] == "Browser.cancelDownload")
            .filter_map(|command| command["params"]["guid"].as_str().map(str::to_string))
            .collect();
        guids.sort();
        guids
    }

    fn started(signals: &mut UnboundedReceiver<PageSignal>) -> String {
        match next(signals) {
            PageSignal::DownloadStarted { id, .. } => id,
            signal => panic!("{signal:?}"),
        }
    }

    #[test]
    fn a_page_saves_only_so_much_at_once_and_closing_it_ends_that() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        for number in 0..11 {
            begin_download(&fake, &format!("g{number:02}"));
        }
        for number in 0..10 {
            assert_eq!(started(&mut signals), format!("g{number:02}"));
        }
        assert_eq!(cancelled(&fake), ["g10"]);

        // A press allows more, but not more at once.
        press(&page);
        begin_download(&fake, "after-a-press");
        assert_eq!(cancelled(&fake), ["after-a-press"]);
        fake.say(json!({"method": "Browser.downloadProgress",
            "params": {"guid": "g00", "state": "completed"}}));
        assert!(matches!(
            next(&mut signals),
            PageSignal::DownloadFinished { .. }
        ));
        begin_download(&fake, "in-its-place");
        assert_eq!(started(&mut signals), "in-its-place");

        page.close();
        assert_eq!(cancelled(&fake).len(), 10);
    }

    #[test]
    fn what_no_page_will_take_is_deleted() {
        let (fake, browser) = Fake::start();
        let temporary = tempfile::tempdir().expect("a folder");
        let mut options = options();
        options.downloads = temporary.path().to_path_buf();
        let asking = browser;
        let (page, _signals) = wait(async move { asking.new_page(options).await }).expect("a page");
        std::fs::write(temporary.path().join("gone"), "x").expect("written");
        fake.say(json!({"method": "Browser.downloadProgress",
            "params": {"guid": "gone", "state": "completed"}}));
        wait(page.evaluate("1")).expect("answered").expect("value");
        assert!(!temporary.path().join("gone").exists());
    }

    fn inserted(commands: &[Value]) -> Vec<String> {
        commands
            .iter()
            .filter(|command| command["method"] == "Input.insertText")
            .filter_map(|command| command["params"]["text"].as_str().map(str::to_string))
            .collect()
    }

    /// Everything sent until the queue behind a paste has long been let go.
    fn sent_for(fake: &Fake, time: Duration) -> Vec<Value> {
        let until = Instant::now() + time;
        let mut commands = Vec::new();
        while let Ok(command) = fake
            .commands
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            commands.push(command);
        }
        commands
    }

    #[test]
    fn a_paste_is_not_typed_into_the_document_that_came_meanwhile() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        fake.context(77, "page-1", "http://a.test", "zode-helpers", false);
        wait(page.evaluate("1")).expect("answered").expect("value");
        fake.sent();
        page.paste("secret");
        assert_eq!(inserted(&fake.sent()), [""; 0]);
    }

    /// A page whose focus takes a second to be found, which holds input back.
    fn slow_to_paste(fake: &Fake, page: &Page) {
        fake.context(1, "page-1", "http://a.test", "zode-helpers", false);
        fake.context(88, "inner", "http://a.test", "zode-helpers", false);
        wait(page.evaluate("1")).expect("answered").expect("value");
        fake.sent();
    }

    #[test]
    fn what_waits_behind_a_paste_is_dropped_with_its_document_or_page() {
        for close in [false, true] {
            let (fake, browser) = Fake::start();
            let (page, _signals) = open(&browser);
            slow_to_paste(&fake, &page);
            page.paste("a");
            page.insert_text("held");
            if close {
                page.close();
            } else {
                fake.event(
                    "Page.frameNavigated",
                    json!({"frame": {"id": "page-1", "loaderId": "next", "url": "http://b.test/"}}),
                );
            }
            assert_eq!(
                inserted(&sent_for(&fake, Duration::from_millis(1800))),
                [""; 0]
            );
        }
    }

    #[test]
    fn only_so_much_waits_behind_a_paste_and_not_for_long() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        slow_to_paste(&fake, &page);
        for _ in 0..8 {
            page.paste("a");
        }
        for _ in 0..1000 {
            page.insert_text("x");
        }
        let typed = inserted(&sent_for(&fake, Duration::from_millis(6500)));
        let held = typed.iter().filter(|text| *text == "x").count();
        assert!((1..=256).contains(&held), "{held}");
    }

    #[test]
    fn only_a_click_or_enter_allows_a_page_more_downloads() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        for number in 0..10 {
            let guid = format!("g{number}");
            begin_download(&fake, &guid);
            started(&mut signals);
            fake.say(json!({"method": "Browser.downloadProgress",
                "params": {"guid": guid, "state": "completed"}}));
            next(&mut signals);
        }
        let key = |key: &str| {
            page.key(KeyInput {
                down: true,
                key: key.into(),
                text: None,
                repeat: false,
                modifiers: Modifiers::default(),
            });
        };
        key("a");
        begin_download(&fake, "after-a-letter");
        assert_eq!(cancelled(&fake), ["after-a-letter"]);
        key("Enter");
        begin_download(&fake, "after-enter");
        assert_eq!(started(&mut signals), "after-enter");
    }

    #[test]
    fn a_page_cannot_give_itself_more_downloads_by_loading_again() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        for number in 0..10 {
            let guid = format!("g{number}");
            begin_download(&fake, &guid);
            started(&mut signals);
            fake.say(json!({"method": "Browser.downloadProgress",
                "params": {"guid": guid, "state": "completed"}}));
            next(&mut signals);
        }
        fake.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "page-1", "loaderId": "next", "url": "http://b.test/"}}),
        );
        assert!(matches!(next(&mut signals), PageSignal::Url(_)));
        begin_download(&fake, "after-its-own-reload");
        assert_eq!(cancelled(&fake), ["after-its-own-reload"]);
        page.reload(false);
        begin_download(&fake, "after-the-editor's");
        assert_eq!(started(&mut signals), "after-the-editor's");
    }

    #[test]
    fn a_frame_that_does_not_answer_has_nothing_typed_into_it() {
        for silent in [false, true] {
            let (fake, browser) = Fake::start();
            let (page, _signals) = open(&browser);
            if silent {
                slow_to_paste(&fake, &page);
            } else {
                fake.context(1, "page-1", "http://a.test", "zode-helpers", false);
                wait(page.evaluate("1")).expect("answered").expect("value");
            }
            page.paste("a");
            let typed = inserted(&sent_for(&fake, Duration::from_millis(1800)));
            assert_eq!(typed, if silent { vec![] } else { vec!["a"] });
            if silent {
                let error = wait(page.copy(false))
                    .expect("answered")
                    .expect_err("nothing told");
                assert!(error.to_string().contains("too long"), "{error}");
            }
        }
    }

    #[test]
    fn a_late_answer_stops_only_a_browser_that_has_gone_silent() {
        let (fake, browser) = Fake::start_patient_for(Duration::from_millis(400));
        let (_page, mut signals) = open(&browser);
        let asking = browser.clone();
        let (sender, loaded) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let loaded = futures::executor::block_on(asking.load_extension(Path::new("silent")));
            sender.send(loaded).ok();
        });
        let loaded = loop {
            match loaded.recv_timeout(Duration::from_millis(50)) {
                Ok(loaded) => break loaded,
                Err(RecvTimeoutError::Timeout) => {
                    fake.event("Page.frameStartedLoading", json!({"frameId": "page-1"}));
                    assert_eq!(next(&mut signals), PageSignal::LoadStarted);
                }
                Err(error) => panic!("{error}"),
            }
        };
        assert!(loaded.is_err());
        assert!(browser.is_running());
    }

    #[test]
    fn clearing_data_never_stops_the_browser() {
        let temporary = tempfile::tempdir().expect("a folder");
        let data_directory = temporary.path().join("silent");
        std::fs::create_dir(&data_directory).expect("made");
        let (_fake, browser) = Fake::start_in(Duration::from_millis(300), data_directory);
        let (page, _signals) = open(&browser);
        assert!(wait(page.clear_data()).expect("answered").is_err());
        assert!(browser.is_running());
    }

    #[test]
    fn a_very_large_picture_is_taken_smaller() {
        let (fake, browser) = Fake::start();
        let (page, _signals) = open(&browser);
        fake.sent();
        let _picture = page.screenshot(Area::Rectangle {
            x: 0.,
            y: 0.,
            width: 10_000.,
            height: 10_000.,
        });
        let clip = fake
            .sent()
            .into_iter()
            .find_map(|command| command["params"]["clip"].as_object().cloned())
            .expect("a clip");
        // Two device pixels for each of the page's.
        assert_eq!(clip["scale"].as_f64(), Some(0.4));
    }

    #[test]
    fn an_extension_the_browser_never_takes_ends_it() {
        let (_fake, browser) = Fake::start_patient_for(Duration::from_millis(300));
        let asking = browser.clone();
        let error = wait(async move { asking.load_extension(Path::new("silent")).await })
            .expect_err("no answer");
        assert!(error.to_string().contains("did not answer"), "{error:#}");
        assert!(!browser.is_running());
    }

    #[test]
    fn a_page_that_closes_itself_is_closed_and_not_gone() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        fake.say(json!({"method": "Target.detachedFromTarget",
            "params": {"sessionId": "session-page-1"}}));
        assert_eq!(next(&mut signals), PageSignal::Closed);
        assert!(browser.is_running());
    }

    fn leave(fake: &Fake) {
        fake.say(json!({"method": "Target.detachedFromTarget",
            "params": {"sessionId": "session-page-1"}}));
    }

    fn progress(fake: &Fake, guid: &str, state: &str) {
        fake.say(json!({"method": "Browser.downloadProgress",
            "params": {"guid": guid, "state": state}}));
    }

    fn saved(guid: &str) -> PageSignal {
        PageSignal::DownloadFinished {
            id: guid.into(),
            file: Some(PathBuf::from("/downloads").join(guid)),
        }
    }

    fn ended(signals: &mut UnboundedReceiver<PageSignal>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match signals.try_recv() {
                Ok(signal) => panic!("{signal:?}"),
                Err(error) if error.is_closed() => return,
                Err(_) => assert!(Instant::now() < deadline, "the signals end"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_page_that_closed_itself_is_closed_once_its_file_is_saved() {
        let (fake, browser) = Fake::start();
        let (_page, mut signals) = open(&browser);
        begin_download(&fake, "g1");
        assert_eq!(started(&mut signals), "g1");
        leave(&fake);
        assert_eq!(next(&mut signals), PageSignal::Closing);
        progress(&fake, "g1", "completed");
        assert_eq!(next(&mut signals), saved("g1"));
        assert_eq!(next(&mut signals), PageSignal::Closed);
        ended(&mut signals);
        assert_eq!(cancelled(&fake), [""; 0]);
    }

    #[test]
    fn a_page_that_closed_itself_waits_for_the_last_of_its_files() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        for guid in ["g1", "g2"] {
            begin_download(&fake, guid);
            assert_eq!(started(&mut signals), guid);
        }
        leave(&fake);
        assert_eq!(next(&mut signals), PageSignal::Closing);
        progress(&fake, "g1", "completed");
        assert_eq!(next(&mut signals), saved("g1"));
        // Its answer comes after what was said before it has been read.
        wait(page.evaluate("1")).expect("answered").expect("value");
        assert!(signals.try_recv().is_err_and(|error| !error.is_closed()));
        progress(&fake, "g2", "canceled");
        assert_eq!(
            next(&mut signals),
            PageSignal::DownloadFinished {
                id: "g2".into(),
                file: None
            }
        );
        assert_eq!(next(&mut signals), PageSignal::Closed);
        ended(&mut signals);
    }

    #[test]
    fn a_browser_that_ends_while_a_closed_page_saves_leaves_it_gone_and_no_part_file() {
        let (fake, browser) = Fake::start();
        let temporary = tempfile::tempdir().expect("a folder");
        let mut options = options();
        options.downloads = temporary.path().to_path_buf();
        let asking = browser;
        let (_page, mut signals) =
            wait(async move { asking.new_page(options).await }).expect("a page");
        for guid in ["g1", "g2"] {
            std::fs::write(temporary.path().join(guid), "part").expect("written");
            begin_download(&fake, guid);
            assert_eq!(started(&mut signals), guid);
        }
        leave(&fake);
        assert_eq!(next(&mut signals), PageSignal::Closing);
        fake.end();
        assert_eq!(next(&mut signals), PageSignal::Gone);
        ended(&mut signals);
        assert!(!temporary.path().join("g1").exists());
        assert!(!temporary.path().join("g2").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_browser_that_never_answers_is_ended_along_with_what_it_started() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().expect("a folder");
        let child = temporary.path().join("child");
        // As a wrapper script that does not `exec` its browser.
        let program = temporary.path().join("wrapper");
        let script = format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
            child.display()
        );
        std::fs::write(&program, script).expect("written");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))
            .expect("runnable");
        let launch = Launch {
            program,
            data_directory: temporary.path().join("profile"),
            extra_arguments: Vec::new(),
        };
        let error =
            wait(async move { start(&launch, None, Duration::from_millis(500)).await }).err();
        let error = format!("{:#}", error.expect("no browser"));
        assert!(error.contains("did not start"), "{error}");

        let child = std::fs::read_to_string(child).expect("it started");
        let status = PathBuf::from("/proc").join(child.trim()).join("status");
        let deadline = Instant::now() + Duration::from_secs(2);
        // Gone, or dead and not yet collected.
        while std::fs::read_to_string(&status).is_ok_and(|status| !status.contains("State:\tZ")) {
            assert!(Instant::now() < deadline, "its child is still running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_page_is_gone_when_it_crashes_or_its_browser_ends() {
        let (fake, browser) = Fake::start();
        let (_first, mut first) = open(&browser);
        let (second_page, mut second) = open(&browser);
        fake.event("Inspector.targetCrashed", json!({}));
        assert_eq!(next(&mut first), PageSignal::Gone);
        assert!(browser.is_running());
        fake.end();
        assert_eq!(next(&mut second), PageSignal::Gone);
        assert!(!browser.is_running());
        assert!(wait(second_page.evaluate("1")).expect("answered").is_err());
    }

    #[test]
    fn closing_the_last_clone_closes_the_page() {
        let (fake, browser) = Fake::start();
        let (page, mut signals) = open(&browser);
        let clone = page.clone();
        drop(page);
        assert!(
            !fake
                .sent()
                .iter()
                .any(|c| c["method"] == "Target.closeTarget")
        );
        drop(clone);
        assert_eq!(
            fake.asked("Target.closeTarget")["params"]["targetId"],
            "page-1"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(signals.try_recv(), Err(error) if error.is_closed()) {
            assert!(Instant::now() < deadline, "the signals end");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
