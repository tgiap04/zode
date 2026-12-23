//! What one page has told so far, and the signals its events become.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use futures::channel::mpsc::UnboundedSender;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::clipboard::Turns;
use crate::connection::{Connection, lock, parse};
use crate::{Dialog, DialogKind, FileChooser, Frame, PageSignal, SelectMenu, SelectOption};

pub(crate) const IPC_BINDING: &str = "__zodeIpc";
pub(crate) const HELPER_BINDING: &str = "__zodeHelper";
pub(crate) const HELPER_WORLD: &str = "zode-helpers";

/// No reader of a page's messages takes more.
const MESSAGE_LIMIT: usize = 256 * 1024;
/// With this many signals unread, a page's further messages are dropped.
const WAITING_LIMIT: usize = 64;
const HELPER_MESSAGE_LIMIT: usize = 4 * 1024 * 1024;
const ADDRESS_LIMIT: usize = 2 * 1024 * 1024;
const TEXT_LIMIT: usize = 4096;
const MAX_OPTIONS: usize = 1000;
const MAX_FRAMES: usize = 10_000;
/// How long after a press a page may ask for the window it opens.
const PRESS_LASTS: Duration = Duration::from_secs(5);

pub(crate) fn bounded(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => text.get(..end).unwrap_or_default().to_string(),
        None => text.to_string(),
    }
}

/// The scheme, host and port of an address, which says who a dialog is from.
fn origin_of(address: &str) -> String {
    let Some((scheme, rest)) = address.split_once("://") else {
        let scheme = address.split_once(':').map_or("", |(scheme, _)| scheme);
        return bounded(&format!("{scheme}:"), TEXT_LIMIT);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    bounded(&format!("{scheme}://{host}"), TEXT_LIMIT)
}

/// A page's size as the tab has it, and how it is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale: f64,
    pub(crate) zoom: f64,
}

impl View {
    pub(crate) fn new(width: u32, height: u32, scale: f64, zoom: f64) -> Self {
        let factor = |value: f64| {
            if value.is_finite() && value > 0. {
                value.clamp(0.25, 5.)
            } else {
                1.
            }
        };
        Self {
            width: width.clamp(1, 8192),
            height: height.clamp(1, 8192),
            scale: factor(scale),
            zoom: factor(zoom),
        }
    }

    /// The size of the frames, in device pixels.
    fn pixels(&self) -> (u32, u32) {
        let scaled = |length: u32| (f64::from(length) * self.scale).round().max(1.) as u32;
        (scaled(self.width), scaled(self.height))
    }

    /// The size of the viewport, in the page's CSS pixels.
    fn viewport(&self) -> (u32, u32) {
        let zoomed = |length: u32| (f64::from(length) / self.zoom).round().max(1.) as u32;
        (zoomed(self.width), zoomed(self.height))
    }

    pub(crate) fn factor(&self) -> f64 {
        self.scale * self.zoom
    }
}

struct Context {
    origin: String,
    main_frame: bool,
    helper: bool,
}

pub(crate) struct PageData {
    /// `None` once the page is closed or gone.
    pub(crate) signals: Option<UnboundedSender<PageSignal>>,
    pub(crate) view: View,
    /// The window the page is in, whose contents size the frames follow.
    pub(crate) window: Option<i64>,
    /// Whether frames can be drawn at the screen's scale. A browser too old to
    /// size its window's contents draws them at one pixel per CSS pixel.
    pub(crate) sharp: bool,
    pub(crate) visible: bool,
    loading: bool,
    /// The blank page it was made with is still in its history.
    blank_in_history: bool,
    left_blank: bool,
    /// By session, whose own the numbers are.
    contexts: HashMap<(String, i64), Context>,
    /// The last press the editor sent, until a window has been asked for.
    press: Option<Instant>,
    /// A key just sent that cuts, copies or pastes, and when.
    pub(crate) clipboard_key: Option<(String, Instant)>,
    /// It closed itself, and is waited for while it still saves.
    pub(crate) closed_itself: bool,
    /// How many downloads have begun since the last press.
    pub(crate) saved_since_press: usize,
    /// Which document the main frame shows, by the browser's id for its load.
    pub(crate) document: String,
    pub(crate) frames: HashSet<String>,
    /// The browser's id for the load each frame inside the page shows.
    pub(crate) frame_documents: HashMap<String, String>,
    pub(crate) select_context: Option<i64>,
    waiting_frame: Option<Frame>,
    /// How many frames have arrived.
    pub(crate) frame_count: u64,
    /// Screenshots being taken, during which the page may be drawn at another
    /// size than its own.
    pub(crate) capturing: usize,
}

impl PageData {
    /// Where the editor's own scripts run, one for each frame.
    pub(crate) fn helper_contexts(&self) -> Vec<(String, i64)> {
        self.contexts
            .iter()
            .filter(|(_, context)| context.helper)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(crate) fn pressed(&mut self) {
        self.press = Some(Instant::now());
    }

    /// Whether no frame of these has been replaced or taken out.
    pub(crate) fn still_has(&self, contexts: &[(String, i64)]) -> bool {
        contexts.iter().all(|id| self.contexts.contains_key(id))
    }

    /// The context of the editor's scripts in the page's own main frame.
    pub(crate) fn page_helper(&self) -> Option<i64> {
        self.contexts
            .iter()
            .find(|(_, context)| context.helper && context.main_frame)
            .map(|((_, id), _)| *id)
    }

    pub(crate) fn forget_session(&mut self, session: &str) {
        self.contexts.retain(|(of, _), _| of != session);
    }

    pub(crate) fn emit(&self, signal: PageSignal) {
        if let Some(signals) = &self.signals {
            // A closed channel only means the tab is gone, and the page with it.
            signals.unbounded_send(signal).ok();
        }
    }

    /// Positions in the page's CSS pixels times this are positions in the view.
    pub(crate) fn input_factor(&self) -> f64 {
        if self.sharp && self.window.is_some() {
            self.view.factor()
        } else {
            1.
        }
    }
}

pub(crate) struct PageState {
    pub(crate) connection: Arc<Connection>,
    pub(crate) session: String,
    pub(crate) target: String,
    pub(crate) data: Mutex<PageData>,
    pub(crate) turns: Mutex<Turns>,
    behind: mpsc::Sender<Arc<PageState>>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum FromHelper {
    Cursor {
        cursor: String,
    },
    Title {
        title: String,
    },
    Select {
        options: Vec<(String, bool, Option<String>)>,
        selected: Option<usize>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// The size a JPEG says it is, from its start-of-frame marker.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let number = |at: usize| {
        let pair = bytes.get(at..at + 2)?;
        Some(u16::from_be_bytes(pair.try_into().ok()?))
    };
    let mut at = 2;
    loop {
        let marker = *bytes.get(at + 1)?;
        if matches!(marker, 0xc0..=0xc3) {
            return Some((u32::from(number(at + 7)?), u32::from(number(at + 5)?)));
        }
        at += 2 + usize::from(number(at + 2)?);
    }
}

pub(crate) fn frame_from(data: &str) -> Result<Frame> {
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(data)
        .context("a frame that is not base64")?;
    let (width, height) = jpeg_size(&jpeg).context("a frame that is not a JPEG")?;
    Ok(Frame {
        jpeg,
        width,
        height,
    })
}

impl PageState {
    pub(crate) fn new(
        connection: Arc<Connection>,
        session: String,
        target: String,
        view: View,
        signals: UnboundedSender<PageSignal>,
        behind: mpsc::Sender<Arc<PageState>>,
    ) -> Self {
        Self {
            connection,
            session,
            target,
            data: Mutex::new(PageData {
                signals: Some(signals),
                view,
                window: None,
                sharp: true,
                visible: true,
                loading: false,
                blank_in_history: true,
                left_blank: false,
                contexts: HashMap::new(),
                press: None,
                clipboard_key: None,
                closed_itself: false,
                saved_since_press: 0,
                document: String::new(),
                frames: HashSet::new(),
                frame_documents: HashMap::new(),
                select_context: None,
                waiting_frame: None,
                frame_count: 0,
                capturing: 0,
            }),
            turns: Mutex::default(),
            behind,
        }
    }

    pub(crate) fn notify(&self, method: &str, params: Value) {
        self.connection.notify(Some(&self.session), method, params);
    }

    /// Sizes the window and the viewport to the view the page has.
    pub(crate) fn apply_view(self: &Arc<Self>) {
        let view = lock(&self.data).view;
        self.size_to(view);
    }

    /// Changes the size and puts it back, which makes the page lay itself out
    /// again: the browser only does so when the size really differs.
    pub(crate) fn lay_out_again(self: &Arc<Self>) {
        let mut view = lock(&self.data).view;
        view.height += 1;
        self.size_to(view);
        self.apply_view();
    }

    fn size_to(self: &Arc<Self>, view: View) {
        let (window, sharp) = {
            let data = lock(&self.data);
            (data.window, data.sharp)
        };
        let sharp = sharp && window.is_some();
        if sharp {
            let (width, height) = view.pixels();
            let page = self.clone();
            self.connection.send(
                None,
                "Browser.setContentsSize",
                json!({"windowId": window, "width": width, "height": height}),
                Box::new(move |result| {
                    if let Err(error) = result {
                        if page.connection.is_closed() {
                            return;
                        }
                        log::warn!("headless browser frames will not be sharp: {error:#}");
                        lock(&page.data).sharp = false;
                        page.apply_view();
                    }
                }),
            );
        }
        let (width, height) = view.viewport();
        let mut metrics = json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": view.factor(),
            "mobile": false,
        });
        if sharp && let Some(metrics) = metrics.as_object_mut() {
            metrics.insert("scale".into(), json!(view.factor()));
            metrics.insert("dontSetVisibleSize".into(), json!(true));
        }
        self.notify("Emulation.setDeviceMetricsOverride", metrics);
    }

    pub(crate) fn start_frames(self: &Arc<Self>) {
        let before = lock(&self.data).frame_count;
        self.notify(
            "Page.startScreencast",
            json!({"format": "jpeg", "quality": 85, "maxWidth": 16384, "maxHeight": 16384}),
        );
        // A page that is not repainting sends no frame of its own accord.
        let page = self.clone();
        self.connection.send(
            Some(&self.session),
            "Page.captureScreenshot",
            json!({"format": "jpeg", "quality": 85, "optimizeForSpeed": true}),
            Box::new(move |result| {
                let frame = result.and_then(|result| frame_from(text(&result["data"])));
                match frame {
                    Ok(frame) => {
                        if lock(&page.data).frame_count == before {
                            page.deliver(frame);
                        }
                    }
                    Err(error) => log::debug!("headless browser first frame: {error:#}"),
                }
            }),
        );
    }

    /// Sends the frame, or keeps it as the newest one while the last has not
    /// been received.
    fn deliver(self: &Arc<Self>, frame: Frame) {
        let mut data = lock(&self.data);
        if !data.visible {
            return;
        }
        let Some(signals) = &data.signals else {
            return;
        };
        let waiting = data.waiting_frame.is_some();
        if !waiting && signals.is_empty() {
            data.emit(PageSignal::Frame(frame));
            return;
        }
        data.waiting_frame = Some(frame);
        drop(data);
        if !waiting && self.behind.send(self.clone()).is_err() {
            log::error!("headless browser frames have no sender left");
        }
    }

    /// Sends the waiting frame if the reader caught up; true while it waits.
    fn flush(&self) -> bool {
        let mut data = lock(&self.data);
        let Some(signals) = &data.signals else {
            return false;
        };
        if signals.is_closed() || data.waiting_frame.is_none() {
            return false;
        }
        if !signals.is_empty() {
            return true;
        }
        if let Some(frame) = data.waiting_frame.take() {
            data.emit(PageSignal::Frame(frame));
        }
        false
    }

    pub(crate) fn hide(&self) {
        let mut data = lock(&self.data);
        data.visible = false;
        data.waiting_frame = None;
    }

    /// Signals that the page is gone and ends its signals.
    pub(crate) fn gone(&self) {
        self.end(PageSignal::Gone);
    }

    /// Signals that the page closed itself and ends its signals.
    pub(crate) fn closed(&self) {
        self.end(PageSignal::Closed);
    }

    fn end(&self, last: PageSignal) {
        {
            let mut data = lock(&self.data);
            data.emit(last);
            data.signals = None;
            data.waiting_frame = None;
        }
        self.drop_held();
    }

    /// An event of the page's own session, or of a frame of another site in it.
    pub(crate) fn handle(self: &Arc<Self>, session: &str, method: &str, params: &Value) {
        match method {
            "Runtime.bindingCalled" => self.binding_called(session, params),
            "Runtime.executionContextCreated" => self.context_created(session, params),
            "Runtime.executionContextDestroyed" => {
                if let Some(id) = params["executionContextId"].as_i64() {
                    lock(&self.data).contexts.remove(&(session.to_string(), id));
                }
            }
            "Runtime.executionContextsCleared" => lock(&self.data).forget_session(session),
            // Frames of frames of other sites are told of on their sessions.
            "Page.frameAttached" => {
                let mut data = lock(&self.data);
                if data.frames.len() < MAX_FRAMES {
                    data.frames.insert(text(&params["frameId"]).to_string());
                }
            }
            // One that moves to a process of its own is still the same frame.
            "Page.frameDetached" if params["reason"] != "swap" => {
                let frame = text(&params["frameId"]);
                let mut data = lock(&self.data);
                data.frames.remove(frame);
                data.frame_documents.remove(frame);
            }
            "Page.frameNavigated" if params["frame"]["id"] != self.target.as_str() => {
                self.frame_navigated(&params["frame"]);
            }
            // A frame of another site says these three on its own session; its
            // dialogs come on the page's, which alone takes their answer. A
            // window asked for without a gesture is a popup no browser opens.
            "Page.windowOpen" if params["userGesture"] == true => {
                self.window_requested(text(&params["url"]));
            }
            // A link clicked with the middle button or a modifier, which opens
            // no window of the page's own.
            "Page.frameRequestedNavigation"
                if matches!(text(&params["disposition"]), "newTab" | "newWindow") =>
            {
                self.window_requested(text(&params["url"]));
            }
            "Page.fileChooserOpened" => self.file_chooser_opened(session, params),
            _ if session == self.session => self.handle_own(method, params),
            _ => {}
        }
    }

    fn frame_navigated(&self, frame: &Value) {
        let id = text(&frame["id"]);
        let mut data = lock(&self.data);
        if data.frame_documents.len() < MAX_FRAMES || data.frame_documents.contains_key(id) {
            data.frame_documents
                .insert(id.to_string(), text(&frame["loaderId"]).to_string());
        }
    }

    fn file_chooser_opened(&self, session: &str, params: &Value) {
        let Some(node) = params["backendNodeId"].as_i64() else {
            return;
        };
        let frame = text(&params["frameId"]);
        let data = lock(&self.data);
        data.emit(PageSignal::FileChooserOpened(FileChooser {
            multiple: params["mode"] == "selectMultiple",
            node,
            document: data.document.clone(),
            session: session.to_string(),
            frame: frame.to_string(),
            frame_document: data.frame_documents.get(frame).cloned(),
        }));
    }

    fn context_created(&self, session: &str, params: &Value) {
        let context = &params["context"];
        let auxiliary = &context["auxData"];
        let Some(id) = context["id"].as_i64() else {
            return;
        };
        let main_frame = auxiliary["frameId"].as_str() == Some(self.target.as_str());
        let helper = text(&context["name"]) == HELPER_WORLD && auxiliary["isDefault"] == false;
        let mut data = lock(&self.data);
        if data.contexts.len() < MAX_FRAMES {
            data.contexts.insert(
                (session.to_string(), id),
                Context {
                    origin: bounded(text(&context["origin"]), TEXT_LIMIT),
                    main_frame,
                    helper,
                },
            );
        }
    }

    fn handle_own(self: &Arc<Self>, method: &str, params: &Value) {
        let main_frame = |frame: &Value| frame.as_str() == Some(self.target.as_str());
        match method {
            "Page.screencastFrame" => {
                self.notify(
                    "Page.screencastFrameAck",
                    json!({"sessionId": params["sessionId"]}),
                );
                match frame_from(text(&params["data"])) {
                    Ok(frame) => {
                        let expected = {
                            let mut data = lock(&self.data);
                            data.frame_count += 1;
                            (data.capturing > 0 && data.sharp).then(|| data.view.pixels())
                        };
                        let odd_size = expected.is_some_and(|(width, height)| {
                            frame.width.abs_diff(width) > 2 || frame.height.abs_diff(height) > 2
                        });
                        if !odd_size {
                            self.deliver(frame);
                        }
                    }
                    Err(error) => log::warn!("headless browser: {error:#}"),
                }
            }
            "Page.frameStartedLoading" if main_frame(&params["frameId"]) => {
                let mut data = lock(&self.data);
                data.loading = true;
                data.emit(PageSignal::LoadStarted);
            }
            "Page.frameStoppedLoading" if main_frame(&params["frameId"]) => {
                let mut data = lock(&self.data);
                if std::mem::take(&mut data.loading) {
                    data.emit(PageSignal::LoadFinished);
                }
                let forget = data.left_blank && std::mem::take(&mut data.blank_in_history);
                drop(data);
                if forget {
                    self.forget_blank_page();
                }
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if main_frame(&frame["id"]) {
                    {
                        // What the user did was with the document before.
                        let mut data = lock(&self.data);
                        data.document = text(&frame["loaderId"]).to_string();
                        data.press = None;
                        data.clipboard_key = None;
                    }
                    self.drop_held();
                    let address = match frame["unreachableUrl"].as_str() {
                        Some(address) => address.to_string(),
                        None => format!("{}{}", text(&frame["url"]), text(&frame["urlFragment"])),
                    };
                    self.address_changed(&address);
                    if address != "about:blank" {
                        lock(&self.data).left_blank = true;
                    }
                }
            }
            "Page.navigatedWithinDocument" if main_frame(&params["frameId"]) => {
                self.address_changed(text(&params["url"]));
            }
            // Too long to have been kept: nobody can be shown it, and the
            // page waits for an answer.
            "Page.javascriptDialogOpening" if params.is_null() => {
                self.notify("Page.handleJavaScriptDialog", json!({"accept": false}));
            }
            "Page.javascriptDialogOpening" => {
                let kind = match text(&params["type"]) {
                    "confirm" => DialogKind::Confirm,
                    "prompt" => DialogKind::Prompt,
                    "beforeunload" => DialogKind::BeforeUnload,
                    _ => DialogKind::Alert,
                };
                lock(&self.data).emit(PageSignal::Dialog(Dialog {
                    url: origin_of(text(&params["url"])),
                    kind,
                    message: bounded(text(&params["message"]), TEXT_LIMIT),
                    default_text: bounded(text(&params["defaultPrompt"]), TEXT_LIMIT),
                }));
            }
            "Inspector.targetCrashed" => {
                self.gone();
                self.connection.notify(
                    None,
                    "Target.closeTarget",
                    json!({"targetId": self.target}),
                );
            }
            _ => {}
        }
    }

    /// Left in the history, "back" would lead to the blank page, and the page
    /// could not close itself as one a person opened can.
    fn forget_blank_page(self: &Arc<Self>) {
        let page = self.clone();
        self.connection.send(
            Some(&self.session),
            "Page.resetNavigationHistory",
            json!({}),
            Box::new(move |result| {
                // Refused while a navigation moves to another process.
                if let Err(error) = result {
                    log::debug!("headless browser: {error:#}");
                    lock(&page.data).blank_in_history = true;
                }
            }),
        );
    }

    /// A page gets one window for one press: a script can ask for any number.
    fn window_requested(&self, address: &str) {
        if matches!(address, "" | "about:blank") {
            return;
        }
        let mut data = lock(&self.data);
        if data
            .press
            .take()
            .is_some_and(|at| at.elapsed() < PRESS_LASTS)
        {
            data.emit(PageSignal::WindowRequested(bounded(address, ADDRESS_LIMIT)));
        }
    }

    fn address_changed(&self, address: &str) {
        lock(&self.data).emit(PageSignal::Url(bounded(address, ADDRESS_LIMIT)));
    }

    fn binding_called(&self, session: &str, params: &Value) {
        let payload = text(&params["payload"]);
        let context = params["executionContextId"].as_i64().unwrap_or_default();
        let context = (session.to_string(), context);
        let own = session == self.session;
        let mut data = lock(&self.data);
        match text(&params["name"]) {
            IPC_BINDING if payload.len() <= MESSAGE_LIMIT => {
                let Some(origin) = data
                    .contexts
                    .get(&context)
                    .filter(|context| context.main_frame)
                    .map(|context| context.origin.clone())
                else {
                    return;
                };
                let waiting = data.signals.as_ref().map_or(0, UnboundedSender::len);
                if waiting < WAITING_LIMIT {
                    data.emit(PageSignal::Message {
                        text: payload.to_string(),
                        origin,
                    });
                }
            }
            HELPER_BINDING if payload.len() <= HELPER_MESSAGE_LIMIT => {
                let Some(main_frame) = data
                    .contexts
                    .get(&context)
                    .filter(|context| context.helper)
                    .map(|context| context.main_frame)
                else {
                    return;
                };
                match parse::<FromHelper>(payload.as_bytes()) {
                    Ok(FromHelper::Cursor { cursor }) => {
                        data.emit(PageSignal::Cursor(bounded(&cursor, 32)));
                    }
                    Ok(FromHelper::Title { title }) => {
                        if main_frame && own {
                            data.emit(PageSignal::Title(bounded(&title, TEXT_LIMIT)));
                        }
                    }
                    Ok(FromHelper::Select {
                        options,
                        selected,
                        x,
                        y,
                        width,
                        height,
                    }) => {
                        data.select_context = Some(context.1);
                        data.emit(PageSignal::SelectOpened(SelectMenu {
                            options: options
                                .into_iter()
                                .take(MAX_OPTIONS)
                                .map(|(label, disabled, group)| SelectOption {
                                    label: bounded(&label, 300),
                                    disabled,
                                    group: group.map(|group| bounded(&group, 200)),
                                })
                                .collect(),
                            selected,
                            x,
                            y,
                            width,
                            height,
                        }));
                    }
                    Err(error) => log::warn!("headless browser helper: {error}"),
                }
            }
            _ => {}
        }
    }
}

/// Delivers the frames that waited for their reader, on a thread of its own:
/// nothing says when a channel was read.
pub(crate) fn flush_frames(behind: mpsc::Receiver<Arc<PageState>>) {
    const SOONEST: Duration = Duration::from_millis(2);
    const LATEST: Duration = Duration::from_millis(32);
    let mut waiting: Vec<Arc<PageState>> = Vec::new();
    let mut pause = SOONEST;
    loop {
        let next = if waiting.is_empty() {
            behind.recv().map_err(mpsc::RecvTimeoutError::from)
        } else {
            behind.recv_timeout(pause)
        };
        match next {
            Ok(page) => {
                waiting.push(page);
                pause = SOONEST;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => pause = (pause * 2).min(LATEST),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        waiting.retain(|page| page.flush());
    }
}
