//! Pages on Linux: an installed Chrome, Chromium or relative runs with no
//! window, one for each profile in use, and its pages are drawn by their tabs.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use browser_data::{Extension, SameSite, data_directory, profiles::ProfileId};
use futures::{
    StreamExt as _,
    channel::{mpsc::UnboundedReceiver, oneshot},
    future::LocalBoxFuture,
};
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Pixels, RenderImage, Task};
use headless_chromium::{
    Area, Browser, FileChooser, Launch, Page, PageSignal, data_directories_of_snaps,
    data_directory_for, find_browser,
};
use i18n::{error_text, mark, tr, tr_message, translate};
use settings::Settings as _;
use util::ResultExt as _;

use crate::{
    browser_downloads::{DownloadNames, keep_download},
    browser_profiles::{all_or_errors, delete},
    browser_settings::BrowserSettings,
    media_file::PageFiles,
    page_messages::PageMessages,
    page_view::{
        BrowserMissing, DevToolsLevel, PageCookie, PageEvent, PageEvents, PageOptions, PageView,
        PageViewFactory, ScreenshotArea,
    },
    painted_page::{PageInput, PaintedEvent, PaintedPage, cursor_style},
};

/// A browser that has just been closed holds on to its profile for a moment,
/// and another cannot start with it until then.
const START_ATTEMPTS: usize = 14;
const START_INTERVAL: Duration = Duration::from_millis(500);
/// A start that failed only after this long failed for another reason.
const QUICK_FAILURE: Duration = Duration::from_secs(5);
/// How much of what a page's script threw is written to the log, in characters.
const MAX_LOGGED_ERROR: usize = 500;
/// The file choosers of all pages are numbered together: an answer asked for
/// one page must not be taken for the next page's.
static FILE_CHOOSERS: AtomicU64 = AtomicU64::new(0);
/// Where in a profile's folder downloads are until they are whole.
const PARTIAL_DOWNLOADS: &str = "zode-downloads";

pub(crate) struct ChromiumPageViewFactory {
    downloads_directory: PathBuf,
    download_names: Arc<DownloadNames>,
    /// The browsers now running. Each ends with the last page it has.
    running: RefCell<HashMap<ProfileId, Weak<ProfileBrowser>>>,
    version: RefCell<Option<String>>,
}

struct ProfileBrowser {
    browser: Browser,
    partial_downloads: PathBuf,
    /// The ids of the extensions it was given.
    extensions: RefCell<HashSet<String>>,
}

impl ChromiumPageViewFactory {
    pub(crate) fn new() -> Self {
        Self {
            downloads_directory: dirs::download_dir().unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("Downloads")
            }),
            download_names: Arc::default(),
            running: RefCell::default(),
            version: RefCell::default(),
        }
    }

    async fn browser_for(
        &self,
        profile: &ProfileId,
        cx: &mut AsyncApp,
    ) -> Result<Rc<ProfileBrowser>> {
        let running = self.running.borrow().get(profile).and_then(Weak::upgrade);
        if let Some(running) = running.filter(|running| running.browser.is_running()) {
            return Ok(running);
        }
        let configured = cx.update(|cx| BrowserSettings::get_global(cx).chromium_program());
        let wanted = data_directory(paths::data_dir(), profile);
        let (browser, partial_downloads) = cx
            .background_spawn({
                let executor = cx.background_executor().clone();
                async move {
                    let program = find_browser(configured.as_deref()).context(BrowserMissing)?;
                    let data_directory = data_directory_for(&program, &wanted);
                    let partial_downloads = data_directory.join(PARTIAL_DOWNLOADS);
                    let mut attempts = 1;
                    loop {
                        let started = Instant::now();
                        let launched = Browser::launch(Launch {
                            program: program.clone(),
                            data_directory: data_directory.clone(),
                            extra_arguments: Vec::new(),
                        })
                        .await;
                        match launched {
                            Ok(browser) => {
                                // Only now is it certain that no other Zode has
                                // this profile open. What an earlier run did not
                                // finish, no one will.
                                delete(&partial_downloads).log_err();
                                std::fs::create_dir_all(&partial_downloads)?;
                                return Ok((browser, partial_downloads));
                            }
                            Err(error)
                                if attempts == START_ATTEMPTS
                                    || started.elapsed() > QUICK_FAILURE =>
                            {
                                return Err(error);
                            }
                            Err(error) => log::info!("starting the browser again: {error:#}"),
                        }
                        attempts += 1;
                        executor.timer(START_INTERVAL).await;
                    }
                }
            })
            .await?;
        self.version.replace(Some(browser.version().to_string()));
        let running = Rc::new(ProfileBrowser {
            browser,
            partial_downloads,
            extensions: RefCell::default(),
        });
        self.running
            .borrow_mut()
            .insert(profile.clone(), Rc::downgrade(&running));
        Ok(running)
    }

    async fn create_page(
        &self,
        options: PageOptions,
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
    ) -> Result<ChromiumPageView> {
        let browser = self.browser_for(&options.profile, cx).await?;
        if let Some(extensions) = &options.extensions {
            browser.sync_extensions(extensions, None).await.log_err();
        }
        let scale_factor = cx
            .update_window(window, |_, window, _| window.scale_factor())
            .context(mark("the browser's window closed"))?;
        let messages = PageMessages::new(&options);
        let (page, signals) = browser
            .browser
            .new_page(headless_chromium::PageOptions {
                url: options.url,
                size: page_size(options.bounds),
                scale: f64::from(scale_factor),
                user_agent: options.user_agent.map(str::to_string),
                scripts: messages.scripts(),
                downloads: browser.partial_downloads.clone(),
            })
            .await?;
        let shown = Rc::new(Shown::default());
        let listener = Listener {
            shown: shown.clone(),
            events: options.events.clone(),
            messages,
            downloads_directory: self.downloads_directory.clone(),
            download_names: self.download_names.clone(),
            downloads: HashMap::new(),
            files: PageFiles::new(options.events.clone()),
            partial_downloads: browser.partial_downloads.clone(),
            refused: HashMap::new(),
        };
        Ok(ChromiumPageView {
            page,
            shown,
            layout: Cell::new(Layout {
                size: page_size(options.bounds),
                scale_factor: f64::from(scale_factor),
                zoom: 1.,
            }),
            events: options.events,
            downloads_directory: self.downloads_directory.clone(),
            download_names: self.download_names.clone(),
            app: cx.clone(),
            _listening: cx.spawn(async move |cx| listener.listen(signals, cx).await),
            browser,
        })
    }
}

/// Has links go to the system's browser when there is none for tabs to use,
/// before the user finds out by following one.
pub(crate) fn check_for_a_browser(cx: &mut App) {
    let configured = BrowserSettings::get_global(cx).chromium_program();
    let found = cx.background_spawn(async move { find_browser(configured.as_deref()).is_some() });
    cx.spawn(async move |cx| {
        if !found.await {
            cx.update(|cx| crate::mark_available(false, cx));
        }
    })
    .detach();
}

fn page_size(bounds: Bounds<Pixels>) -> (u32, u32) {
    let whole = |length: Pixels| f32::from(length).round().max(1.) as u32;
    (whole(bounds.size.width), whole(bounds.size.height))
}

impl ProfileBrowser {
    async fn sync_extensions(&self, wanted: &[Extension], renewed: Option<&str>) -> Result<()> {
        // Loaded after all, though the load was given up on: one that is not
        // wanted any more is taken out below.
        let late = self.browser.extensions_taken_late();
        self.extensions.borrow_mut().extend(late);
        let given = self.extensions.borrow().clone();
        let mut errors = Vec::new();
        for id in &given {
            if !wanted.iter().any(|extension| extension.id == *id) {
                match self.browser.remove_extension(id).await {
                    Ok(()) => {
                        self.extensions.borrow_mut().remove(id);
                    }
                    Err(error) => errors.push(error.context(mark("The browser kept an extension"))),
                }
            }
        }
        for extension in wanted {
            // Loading it again takes up its new files. Taking it out first
            // would delete what it stored.
            let is_given = self.extensions.borrow().contains(&extension.id);
            if is_given && renewed != Some(extension.id.as_str()) {
                continue;
            }
            match self.browser.load_extension(&extension.folder).await {
                Ok(id) => {
                    self.extensions.borrow_mut().insert(id);
                }
                Err(error) => errors.push(error.context(tr_message!(
                    "The browser did not take {name}",
                    name = extension.name
                ))),
            }
        }
        all_or_errors(errors)
    }
}

impl PageViewFactory for ChromiumPageViewFactory {
    fn create<'a>(
        &'a self,
        options: PageOptions,
        window: AnyWindowHandle,
        cx: &'a mut AsyncApp,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn PageView>>> {
        Box::pin(async move {
            let page = self.create_page(options, window, cx).await?;
            Ok(Rc::new(page) as Rc<dyn PageView>)
        })
    }

    fn supports_extensions(&self) -> bool {
        true
    }

    fn supports_devtools(&self) -> bool {
        false
    }

    fn chromium_version(&self) -> Option<String> {
        self.version.borrow().clone()
    }

    /// A snap keeps its data where only it may write, away from Zode's.
    fn forget_profile(&self, profile: &ProfileId, cx: &App) -> Task<Result<bool>> {
        let wanted = data_directory(paths::data_dir(), profile);
        // Of whichever browser had it: another may be in use by now.
        cx.background_spawn(async move {
            let mut found = false;
            for kept in data_directories_of_snaps(&wanted)? {
                found |= delete(&kept)?;
            }
            Ok(found)
        })
    }
}

/// What the tab reads of a page, kept up to date by its [`Listener`].
#[derive(Default)]
struct Shown {
    picture: RefCell<Option<Arc<RenderImage>>>,
    url: RefCell<Option<String>>,
    /// The field that is asking, under the number the tab knows it by, until
    /// the tab answers it.
    file_chooser: RefCell<Option<(u64, FileChooser)>>,
    /// The page closed itself and only its downloads are left of it.
    closing: Cell<bool>,
}

impl Shown {
    /// The field the tab knows as `chooser`, which it answers now.
    fn answered(&self, chooser: u64) -> Option<FileChooser> {
        let asking = self
            .file_chooser
            .borrow_mut()
            .take_if(|(id, _)| *id == chooser);
        asking.map(|(_, asking)| asking)
    }
}

const CLOSING: &str = mark(
    "This page closed itself while it was saving a file. The tab closes when \
    the file is saved. Closing the tab before that stops the download.",
);

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    size: (u32, u32),
    scale_factor: f64,
    zoom: f64,
}

struct ChromiumPageView {
    page: Page,
    shown: Rc<Shown>,
    layout: Cell<Layout>,
    events: PageEvents,
    downloads_directory: PathBuf,
    download_names: Arc<DownloadNames>,
    app: AsyncApp,
    _listening: Task<()>,
    /// After the page, which closes in it.
    browser: Rc<ProfileBrowser>,
}

impl ChromiumPageView {
    fn lay_out(&self, change: impl FnOnce(&mut Layout)) {
        let mut layout = self.layout.get();
        change(&mut layout);
        if layout == self.layout.replace(layout) {
            return;
        }
        let (width, height) = layout.size;
        self.page
            .resize(width, height, layout.scale_factor, layout.zoom);
    }
}

/// Tells the tab what its page says, one thing after another.
struct Listener {
    shown: Rc<Shown>,
    events: PageEvents,
    messages: PageMessages,
    downloads_directory: PathBuf,
    download_names: Arc<DownloadNames>,
    /// Where each download now running goes, by the browser's id for it.
    downloads: HashMap<String, PathBuf>,
    files: PageFiles,
    partial_downloads: PathBuf,
    /// The downloads refused, by the browser's id for them.
    refused: HashMap<String, RefusedDownload>,
}

/// A download refused. What the browser wrote of it goes once it ends, or with
/// the page, which its tab may drop before that.
struct RefusedDownload(PathBuf);

impl Drop for RefusedDownload {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.0) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                log::error!("deleting {}: {error}", self.0.display())
            }
            _ => {}
        }
    }
}

impl Listener {
    async fn listen(mut self, mut signals: UnboundedReceiver<PageSignal>, cx: &mut AsyncApp) {
        while let Some(signal) = signals.next().await {
            self.tell(signal, cx).await;
        }
    }

    async fn tell(&mut self, signal: PageSignal, cx: &mut AsyncApp) {
        let painted = |event| self.events.send(PageEvent::Painted(event));
        match signal {
            PageSignal::Frame(frame) => {
                // Waited for, so that a page faster than this machine draws
                // fewer frames rather than later ones.
                let picture = cx
                    .background_spawn(async move { decode_picture(&frame.jpeg) })
                    .await;
                if let Some(picture) = picture.log_err() {
                    self.shown.picture.replace(Some(Arc::new(picture)));
                    painted(PaintedEvent::NewPicture);
                }
            }
            PageSignal::Title(title) => self.events.send(PageEvent::TitleChanged(title)),
            PageSignal::Url(url) => {
                self.files.page_shows(&url);
                self.shown.url.replace(Some(url.clone()));
                self.events.send(PageEvent::UrlChanged(url));
            }
            PageSignal::LoadStarted => self.events.send(PageEvent::LoadStarted),
            PageSignal::LoadFinished => self.events.send(PageEvent::LoadFinished),
            PageSignal::Message { text, origin } => self.messages.receive(&text, &origin),
            PageSignal::WindowRequested(url) => {
                self.events.send(PageEvent::NewWindowRequested(url))
            }
            PageSignal::Dialog(dialog) => painted(PaintedEvent::Dialog(dialog)),
            PageSignal::FileChooserOpened(chooser) => {
                // A page can ask as often as it likes, and so can a frame in
                // it. The user answers one field at a time: one that asked
                // meanwhile would be given the files chosen for the first.
                let is_free = self.shown.file_chooser.borrow().is_none();
                if is_free {
                    let multiple = chooser.multiple;
                    let id = FILE_CHOOSERS.fetch_add(1, Ordering::Relaxed) + 1;
                    self.shown.file_chooser.replace(Some((id, chooser)));
                    painted(PaintedEvent::FileChooser { id, multiple });
                }
            }
            PageSignal::SelectOpened(select) => painted(PaintedEvent::Select(select)),
            PageSignal::Cursor(css) => painted(PaintedEvent::Cursor(cursor_style(&css))),
            PageSignal::DownloadStarted { id, suggested_name } => {
                if !self.files.may_download_named(&suggested_name) {
                    let written = self.partial_downloads.join(&id);
                    self.refused.insert(id, RefusedDownload(written));
                    return;
                }
                let destination = self.download_names.reserve(
                    &self.downloads_directory,
                    Path::new(&suggested_name),
                    "",
                    |path| path.exists(),
                );
                self.downloads.insert(id, destination.clone());
                self.events.send(PageEvent::DownloadStarted(destination));
            }
            PageSignal::DownloadFinished { id, file } => {
                if let Some(mut refused) = self.refused.remove(&id) {
                    // Deleted, so only a file the browser named for the
                    // download is taken on its word.
                    if let Some(file) = file.filter(|file| file.ends_with(&id)) {
                        refused.0 = file;
                    }
                    return;
                }
                let Some(destination) = self.downloads.remove(&id) else {
                    return;
                };
                let events = self.events.clone();
                // Not waited for: onto another disk it takes a while, and the
                // page goes on meanwhile.
                cx.background_spawn(async move {
                    let kept = file.and_then(|file| {
                        keep_download(&file, &destination)
                            .context("keeping a download")
                            .log_err()
                    });
                    events.send(PageEvent::DownloadFinished {
                        succeeded: kept.is_some(),
                        path: Some(kept.unwrap_or_else(|| destination.clone())),
                        started_as: Some(destination),
                    });
                })
                .detach();
            }
            PageSignal::Closing => {
                self.shown.closing.set(true);
                painted(PaintedEvent::Failed(translate(CLOSING).into()))
            }
            PageSignal::Closed => painted(PaintedEvent::Closed),
            PageSignal::Gone => painted(PaintedEvent::Gone),
        }
    }
}

/// GPUI draws blue first.
fn decode_picture(jpeg: &[u8]) -> Result<RenderImage> {
    let mut picture =
        image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)?.into_rgba8();
    for pixel in picture.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(RenderImage::new(vec![image::Frame::new(picture)]))
}

fn to_chromium_cookie(cookie: PageCookie) -> headless_chromium::Cookie {
    headless_chromium::Cookie {
        name: cookie.name,
        value: cookie.value,
        domain: cookie.domain,
        path: cookie.path,
        http_only: cookie.http_only,
        secure: cookie.secure,
        expires: cookie.expires,
        same_site: cookie.same_site.map(|same_site| match same_site {
            SameSite::Lax => headless_chromium::SameSite::Lax,
            SameSite::Strict => headless_chromium::SameSite::Strict,
            SameSite::None => headless_chromium::SameSite::None,
        }),
    }
}

fn from_chromium_cookie(cookie: headless_chromium::Cookie) -> PageCookie {
    PageCookie {
        name: cookie.name,
        value: cookie.value,
        domain: cookie.domain,
        path: cookie.path,
        http_only: cookie.http_only,
        secure: cookie.secure,
        expires: cookie.expires,
        same_site: cookie.same_site.map(|same_site| match same_site {
            headless_chromium::SameSite::Lax => SameSite::Lax,
            headless_chromium::SameSite::Strict => SameSite::Strict,
            headless_chromium::SameSite::None => SameSite::None,
        }),
    }
}

impl PageView for ChromiumPageView {
    fn set_bounds(&self, bounds: Bounds<Pixels>) {
        self.lay_out(|layout| layout.size = page_size(bounds));
    }

    fn set_visible(&self, visible: bool) {
        self.page.set_visible(visible);
    }

    /// The tab takes the page's input itself, and knows when it is covered.
    fn set_input_enabled(&self, _enabled: bool) {}

    fn can_navigate(&self) -> bool {
        !self.shown.closing.get()
    }

    fn load_url(&self, url: &str) {
        if self.shown.closing.get() {
            // It can go nowhere any more, and says why rather than nothing.
            self.events.send(PageEvent::Painted(PaintedEvent::Failed(
                translate(CLOSING).into(),
            )));
            return;
        }
        self.page.navigate(url);
    }

    fn current_url(&self) -> Option<String> {
        self.shown.url.borrow().clone()
    }

    fn reload(&self) {
        self.page.reload(false);
    }

    fn stop(&self) {
        self.page.stop();
    }

    fn go_back(&self) {
        self.page.go_back();
    }

    fn go_forward(&self) {
        self.page.go_forward();
    }

    fn focus(&self) {}

    fn focus_parent(&self) {}

    fn toggle_devtools(&self) -> bool {
        false
    }

    fn undock_devtools(&self) -> Option<bool> {
        None
    }

    fn set_devtools_level(&self, _level: DevToolsLevel) {}

    fn set_zoom(&self, zoom: f64) {
        self.lay_out(|layout| layout.zoom = zoom);
    }

    fn find(&self, query: &str, backwards: bool) {
        // Encoded as JSON, so that no text can end the call.
        let query = serde_json::Value::from(query);
        // Whether there was one is not shown on any system.
        drop(self.page.evaluate(&format!(
            "window.find({query}, false, {backwards}, true, false, false, false)"
        )));
    }

    /// There is no print dialog without a window, so the page is saved as the
    /// PDF one would have made.
    fn print(&self) {
        let printed = self.page.print_to_pdf();
        let destination = self.download_names.reserve(
            &self.downloads_directory,
            Path::new("page.pdf"),
            "",
            |path| path.exists(),
        );
        let events = self.events.clone();
        let partial_downloads = self.browser.partial_downloads.clone();
        self.app
            .background_spawn(async move {
                events.send(PageEvent::DownloadStarted(destination.clone()));
                let kept: Result<PathBuf> = async {
                    let pdf = printed.await.context(mark("the page closed"))??;
                    let whole = tempfile::NamedTempFile::new_in(partial_downloads)?;
                    std::fs::write(whole.path(), pdf)?;
                    Ok(keep_download(whole.path(), &destination)?)
                }
                .await;
                let kept = kept.context("printing a page").log_err();
                events.send(PageEvent::DownloadFinished {
                    succeeded: kept.is_some(),
                    path: Some(kept.unwrap_or_else(|| destination.clone())),
                    started_as: Some(destination),
                });
            })
            .detach();
    }

    fn clear_browsing_data(&self) {
        let cleared = self.page.clear_data();
        let events = self.events.clone();
        let browser = self.browser.clone();
        self.app
            .spawn(async move |_| {
                let cleared = cleared.await;
                // Kept until now: a tab opened after the last one closed would
                // otherwise start a second browser on the same data.
                drop(browser);
                if let Ok(Err(error)) = cleared {
                    log::error!("clearing the browser's data: {error:#}");
                    events.send(PageEvent::Painted(PaintedEvent::Failed(tr!(
                        "Not all browsing data was cleared. {error}",
                        error = error_text(&error)
                    ))));
                }
            })
            .detach();
    }

    fn evaluate_script(&self, script: &str) -> oneshot::Receiver<String> {
        let (sender, receiver) = oneshot::channel();
        let answer = self.page.evaluate(script);
        self.app
            .background_spawn(async move {
                // A script that throws answers nothing, as in a webview.
                if let Ok(answer) = answer.await {
                    let answer = answer.unwrap_or_else(|error| {
                        // What a page throws is as long as the page likes.
                        let said = format!("{error:#}");
                        log::error!(
                            "a page's script failed: {}",
                            util::truncate_and_trailoff(&said, MAX_LOGGED_ERROR)
                        );
                        Default::default()
                    });
                    sender.send(answer.to_string()).ok();
                }
            })
            .detach();
        receiver
    }

    fn screenshot(&self, area: ScreenshotArea) -> oneshot::Receiver<Result<Vec<u8>>> {
        self.page.screenshot(match area {
            ScreenshotArea::Visible => Area::Visible,
            ScreenshotArea::WholePage { max_height } => Area::WholePage {
                max_height: max_height as u32,
            },
            ScreenshotArea::Rectangle {
                x,
                y,
                width,
                height,
            } => Area::Rectangle {
                x,
                y,
                width,
                height,
            },
        })
    }

    fn cookies<'a>(&'a self, url: &'a str) -> LocalBoxFuture<'a, Result<Vec<PageCookie>>> {
        let cookies = self.page.cookies(Some(url));
        Box::pin(async move {
            let cookies = cookies.await.context(mark("the page closed"))??;
            Ok(cookies.into_iter().map(from_chromium_cookie).collect())
        })
    }

    fn set_cookies(&self, cookies: Vec<PageCookie>) -> LocalBoxFuture<'_, Result<usize>> {
        let cookies = cookies.into_iter().map(to_chromium_cookie).collect();
        let set = self.page.set_cookies(cookies);
        Box::pin(async move { set.await.context(mark("the page closed"))? })
    }

    fn delete_cookie(&self, cookie: PageCookie) -> LocalBoxFuture<'_, Result<()>> {
        let deleted = self.page.delete_cookie(&to_chromium_cookie(cookie));
        Box::pin(async move { deleted.await.context(mark("the page closed"))? })
    }

    fn sync_extensions(
        &self,
        extensions: Vec<Extension>,
        renewed: Option<String>,
    ) -> LocalBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.browser
                .sync_extensions(&extensions, renewed.as_deref())
                .await
        })
    }

    fn painted(&self) -> Option<&dyn PaintedPage> {
        Some(self)
    }
}

impl PaintedPage for ChromiumPageView {
    fn picture(&self) -> Option<Arc<RenderImage>> {
        self.shown.picture.borrow().clone()
    }

    fn set_scale_factor(&self, scale_factor: f32) {
        self.lay_out(|layout| layout.scale_factor = f64::from(scale_factor));
    }

    fn send(&self, input: PageInput) {
        match input {
            PageInput::Mouse(input) => self.page.mouse(input),
            PageInput::Wheel(input) => self.page.wheel(input),
            PageInput::Key(input) => self.page.key(input),
            PageInput::Text(text) => self.page.insert_text(&text),
            PageInput::Paste(text) => self.page.paste(&text),
            PageInput::Composing(text) => self.page.compose(&text),
        }
    }

    fn copy(&self, cut: bool) -> oneshot::Receiver<Result<Option<String>>> {
        self.page.copy(cut)
    }

    fn answer_dialog(&self, accept: bool, text: Option<&str>) {
        self.page.answer_dialog(accept, text);
    }

    fn choose_files(&self, chooser: u64, files: Vec<PathBuf>) {
        if let Some(asking) = self.shown.answered(chooser) {
            self.page.choose_files(asking, files);
        }
    }

    fn choose_option(&self, index: Option<usize>) {
        self.page.choose_option(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn listener(downloads: &Path) -> (Listener, Rc<Shown>, UnboundedReceiver<PageEvent>) {
        let (events, received) = PageEvents::channel();
        let options = PageOptions {
            url: "about:blank".into(),
            bounds: Bounds::default(),
            user_agent: None,
            profile: ProfileId::default(),
            extensions: None,
            events: events.clone(),
            devtools_capture: false,
            sign_in_capture: false,
        };
        let shown = Rc::new(Shown::default());
        let listener = Listener {
            shown: shown.clone(),
            events,
            messages: PageMessages::new(&options),
            downloads_directory: downloads.to_path_buf(),
            download_names: Arc::default(),
            downloads: HashMap::new(),
            files: PageFiles::new(options.events.clone()),
            partial_downloads: downloads.join(PARTIAL_DOWNLOADS),
            refused: HashMap::new(),
        };
        (listener, shown, received)
    }

    fn told(received: &mut UnboundedReceiver<PageEvent>) -> Vec<PageEvent> {
        std::iter::from_fn(|| received.try_recv().ok()).collect()
    }

    #[gpui::test]
    async fn a_page_that_closes_while_it_saves_says_so_and_goes_nowhere(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (mut listener, shown, mut received) = listener(folder.path());
        let mut app = cx.to_async();

        listener.tell(PageSignal::Closing, &mut app).await;

        assert!(shown.closing.get(), "which is what refuses an address");
        let said = told(&mut received);
        assert!(
            matches!(&said[..], [PageEvent::Painted(PaintedEvent::Failed(why))] if why == CLOSING)
        );
        listener.tell(PageSignal::Closed, &mut app).await;
        let said = told(&mut received);
        assert!(matches!(
            &said[..],
            [PageEvent::Painted(PaintedEvent::Closed)]
        ));
    }

    /// The tab counts a download under the name it began with, and shows where
    /// the file is.
    #[gpui::test]
    async fn a_download_is_told_of_by_the_name_it_began_with(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let downloads = folder.path().join("downloads");
        let (mut listener, _shown, mut received) = listener(&downloads);
        let mut app = cx.to_async();
        let mut finish = async |id: &str, file: Option<PathBuf>| {
            let started = PageSignal::DownloadStarted {
                id: id.into(),
                suggested_name: "report.pdf".into(),
            };
            listener.tell(started, &mut app).await;
            let began_as = match &told(&mut received)[..] {
                [PageEvent::DownloadStarted(path)] => path.clone(),
                _ => panic!("a download that starts is told of once"),
            };
            // Another program saves a file of that name meanwhile.
            std::fs::create_dir_all(&downloads).unwrap();
            std::fs::write(&began_as, "theirs").unwrap();
            let finished = PageSignal::DownloadFinished {
                id: id.into(),
                file,
            };
            listener.tell(finished.clone(), &mut app).await;
            // Told twice by the browser, it is told of once.
            listener.tell(finished, &mut app).await;
            // The file is moved without the page waiting for it.
            cx.run_until_parked();
            let mut said = told(&mut received);
            match said.pop() {
                Some(PageEvent::DownloadFinished {
                    started_as,
                    path,
                    succeeded,
                }) if said.is_empty() => {
                    assert_eq!(started_as.as_ref(), Some(&began_as));
                    assert_eq!(std::fs::read_to_string(&began_as).unwrap(), "theirs");
                    (began_as, path.unwrap(), succeeded)
                }
                _ => panic!("a download that ends is told of once"),
            }
        };

        let whole = folder.path().join("whole");
        std::fs::write(&whole, "ours").unwrap();
        let (began_as, kept, succeeded) = finish("one", Some(whole.clone())).await;
        assert!(succeeded && kept != began_as, "{kept:?}");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "ours");
        assert!(!whole.exists(), "moved, not copied");

        let (began_as, shown_as, succeeded) = finish("two", None).await;
        assert!(!succeeded);
        assert_eq!(shown_as, began_as);
    }

    /// The number the tab was asked by for one.
    fn asked_for_files(said: &[PageEvent], of_many: bool) -> Option<u64> {
        match said {
            [PageEvent::Painted(PaintedEvent::FileChooser { id, multiple })]
                if *multiple == of_many =>
            {
                Some(*id)
            }
            _ => None,
        }
    }

    /// The tab answers by number, and has one answer open at a time.
    #[gpui::test]
    async fn no_two_pages_number_a_file_chooser_alike(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = cx.to_async();
        let mut numbers = Vec::new();
        for _ in 0..2 {
            let (mut listener, _shown, mut received) = listener(folder.path());
            let asked = PageSignal::FileChooserOpened(FileChooser::of_no_page(false));
            listener.tell(asked, &mut app).await;
            numbers.push(asked_for_files(&told(&mut received), false).expect("asked once"));
        }
        assert_ne!(numbers[0], numbers[1]);
    }

    /// A page can ask for files as often as it likes, and so can a frame in
    /// it. What the user chooses is for the field that asked first.
    #[gpui::test]
    async fn the_files_chosen_go_to_the_field_that_asked_first(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (mut listener, shown, mut received) = listener(folder.path());
        let mut app = cx.to_async();
        let mut ask = async |multiple: bool| {
            let asked = PageSignal::FileChooserOpened(FileChooser::of_no_page(multiple));
            listener.tell(asked, &mut app).await;
            told(&mut received)
        };

        let first = asked_for_files(&ask(true).await, true).expect("the tab is asked");
        assert!(
            ask(false).await.is_empty(),
            "the user is still answering the first"
        );
        assert_eq!(shown.answered(first), Some(FileChooser::of_no_page(true)));
        assert_eq!(shown.answered(first), None, "it is answered once");

        // Answered, with files or with none, the page may ask again.
        let again = asked_for_files(&ask(false).await, false).expect("the tab is asked again");
        assert_ne!(again, first);
    }

    /// A browser downloads what it cannot show, and would keep a copy of the
    /// tab's own file in the downloads folder.
    #[gpui::test]
    async fn the_tabs_own_file_is_not_kept_as_a_download(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let downloads = folder.path().join("downloads");
        let (mut listener, _shown, mut received) = listener(&downloads);
        let mut app = cx.to_async();
        let file = folder.path().join("song.mov");
        let address = crate::media_file::file_url(&file).unwrap();
        listener.events.new_page_asked_for(&address);
        let written = downloads.join(PARTIAL_DOWNLOADS).join("one");
        std::fs::create_dir_all(written.parent().unwrap()).unwrap();

        let started = |id: &str| PageSignal::DownloadStarted {
            id: id.into(),
            suggested_name: "song.mov".into(),
        };
        listener.tell(started("one"), &mut app).await;
        assert_eq!(told(&mut received), [PageEvent::FileNotShown(file)]);
        std::fs::write(&written, "ours").unwrap();
        let finished = PageSignal::DownloadFinished {
            id: "one".into(),
            file: Some(written.clone()),
        };
        listener.tell(finished, &mut app).await;
        cx.run_until_parked();

        assert!(told(&mut received).is_empty());
        assert!(!written.exists(), "what was written of it is left");
        assert!(!downloads.join("song.mov").exists());

        // One that the page is dropped before the end of.
        let written = downloads.join(PARTIAL_DOWNLOADS).join("two");
        listener.tell(started("two"), &mut app).await;
        std::fs::write(&written, "ours").unwrap();
        drop(listener);
        assert!(!written.exists(), "what was written of it is left");
    }

    /// The path of a finished download is the browser's word, and what is
    /// refused gets deleted.
    #[gpui::test]
    async fn a_refused_download_never_takes_the_file_it_was_of(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let downloads = folder.path().join("downloads");
        let (mut listener, _shown, _received) = listener(&downloads);
        let mut app = cx.to_async();
        let source = folder.path().join("song.mov");
        std::fs::write(&source, "the user's").unwrap();
        let address = crate::media_file::file_url(&source).unwrap();
        listener.events.new_page_asked_for(&address);

        let started = PageSignal::DownloadStarted {
            id: "one".into(),
            suggested_name: "song.mov".into(),
        };
        listener.tell(started, &mut app).await;
        let finished = PageSignal::DownloadFinished {
            id: "one".into(),
            file: Some(source.clone()),
        };
        listener.tell(finished, &mut app).await;
        cx.run_until_parked();

        assert!(source.exists(), "the file itself is deleted");
    }

    /// Without being told what the page shows, a PDF viewer's own button to
    /// save it would be refused.
    #[gpui::test]
    async fn a_file_the_page_has_shown_may_be_saved(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let downloads = folder.path().join("downloads");
        let (mut listener, _shown, mut received) = listener(&downloads);
        let mut app = cx.to_async();
        let file = folder.path().join("doc.pdf");
        std::fs::write(&file, "").unwrap();
        let address = crate::media_file::file_url(&file).unwrap();
        listener.events.new_page_asked_for(&address);

        listener
            .tell(PageSignal::Url(address.clone()), &mut app)
            .await;
        let started = PageSignal::DownloadStarted {
            id: "one".into(),
            suggested_name: "doc.pdf".into(),
        };
        listener.tell(started, &mut app).await;

        assert_eq!(
            told(&mut received),
            [
                PageEvent::UrlChanged(address),
                PageEvent::DownloadStarted(downloads.join("doc.pdf")),
            ]
        );
    }

    #[test]
    fn a_picture_is_turned_to_the_order_gpui_draws() {
        let mut jpeg = Vec::new();
        let red = image::RgbImage::from_pixel(16, 8, image::Rgb([250, 10, 20]));
        red.write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let picture = decode_picture(&jpeg).unwrap();
        assert_eq!(picture.size(0).width.0, 16);
        let pixel = &picture.as_bytes(0).unwrap()[..4];
        assert!(pixel[2] > 200 && pixel[0] < 60 && pixel[3] == 255);
        assert!(decode_picture(b"not a picture").is_err());
    }

    #[test]
    fn a_cookie_keeps_everything_on_its_way_to_the_browser_and_back() {
        let cookie = PageCookie {
            name: "a".into(),
            value: "b".into(),
            domain: ".a.test".into(),
            path: "/x".into(),
            http_only: true,
            secure: true,
            expires: Some(2_000_000_000),
            same_site: Some(SameSite::Strict),
        };
        assert_eq!(
            from_chromium_cookie(to_chromium_cookie(cookie.clone())),
            cookie
        );
    }

    #[test]
    fn a_page_never_has_no_size() {
        assert_eq!(page_size(Bounds::default()), (1, 1));
    }
}
