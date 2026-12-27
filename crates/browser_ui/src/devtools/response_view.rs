use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use editor::Editor;
use futures::{AsyncReadExt as _, FutureExt as _, future::LocalBoxFuture};
use gpui::http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, http::header::CONTENT_TYPE,
};
use gpui::{
    ClipboardItem, Context, Entity, Image, ImageFormat, ImageSource, ObjectFit, Render, Task,
    WeakEntity, Window, img,
};
use i18n::{error_text, mark, t, tr, tr_message};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;

use crate::browser_url::{is_private_network_url, is_web_url, same_origin};
use crate::browser_view::BrowserView;
use crate::devtools::devtools_protocol::RequestKind;
use crate::devtools::devtools_store::RequestEntry;

/// The most the app reads of a resource it loads again to show it.
pub(crate) const MAX_RESOURCE_BYTES: usize = 20 * 1024 * 1024;
/// The page keeps bodies of at most 64 K characters; more is a page answering
/// for itself, and is refused unread.
pub(crate) const MAX_BODY_ANSWER_BYTES: usize = 1024 * 1024;
/// Copies opened in their apps left by an earlier run go once this old.
const STALE_COPIES_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What the page is asked for to get the body it kept of request `id`.
pub(crate) fn page_body_script(id: u64) -> String {
    format!("window.__zodeDevtools.body({id})")
}

/// Audio, video and fonts carry the extension of the formats their apps
/// read, from a fixed list; one of another format has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentKind {
    Json,
    Text,
    Image(ImageFormat),
    Pdf,
    Audio(Option<&'static str>),
    Video(Option<&'static str>),
    Font(Option<&'static str>),
    Binary,
}

impl ContentKind {
    fn describe(self) -> &'static str {
        match self {
            ContentKind::Json => "JSON",
            ContentKind::Text => t("Text"),
            ContentKind::Image(_) => t("Image"),
            ContentKind::Pdf => t("PDF document"),
            ContentKind::Audio(_) => t("Audio"),
            ContentKind::Video(_) => t("Video"),
            ContentKind::Font(_) => t("Font"),
            ContentKind::Binary => t("Binary file"),
        }
    }

    /// What a web page can show itself when opened on its own.
    fn opens_in_tab(self) -> bool {
        matches!(
            self,
            ContentKind::Pdf
                | ContentKind::Audio(_)
                | ContentKind::Video(_)
                | ContentKind::Image(_)
        )
    }

    /// The extension a copy opened in the system's app for it gets, for a
    /// document that app only shows. Never the address's: a page names its
    /// own, and `.exe`, `.command`, `.terminal` or `.html` would run.
    pub(crate) fn default_app_extension(self) -> Option<&'static str> {
        match self {
            ContentKind::Pdf => Some("pdf"),
            // A browser opens SVG, and runs the scripts in it.
            ContentKind::Image(ImageFormat::Svg) => None,
            ContentKind::Image(_) => Some(self.extension()),
            ContentKind::Audio(extension)
            | ContentKind::Video(extension)
            | ContentKind::Font(extension) => extension,
            ContentKind::Json | ContentKind::Text | ContentKind::Binary => None,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ContentKind::Json => "json",
            ContentKind::Text => "txt",
            ContentKind::Image(format) => match format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpg",
                ImageFormat::Webp => "webp",
                ImageFormat::Gif => "gif",
                ImageFormat::Svg => "svg",
                ImageFormat::Bmp => "bmp",
                ImageFormat::Tiff => "tiff",
                ImageFormat::Ico => "ico",
                ImageFormat::Pnm => "pnm",
            },
            ContentKind::Pdf => "pdf",
            ContentKind::Audio(extension)
            | ContentKind::Video(extension)
            | ContentKind::Font(extension) => extension.unwrap_or("bin"),
            ContentKind::Binary => "bin",
        }
    }
}

/// What a response is, by its content type, or by the address's extension
/// when the type says nothing useful.
pub(crate) fn content_kind(content_type: &str, url: &str) -> ContentKind {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let by_type = match mime.as_str() {
        "" | "application/octet-stream" | "binary/octet-stream" => None,
        "application/json" | "text/json" | "application/manifest+json" => Some(ContentKind::Json),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some(ContentKind::Image(ImageFormat::Ico)),
        "application/pdf" => Some(ContentKind::Pdf),
        mime if mime.ends_with("+json") => Some(ContentKind::Json),
        mime if mime.starts_with("image/") => {
            Some(ImageFormat::from_mime_type(mime).map_or(ContentKind::Binary, ContentKind::Image))
        }
        mime if mime.starts_with("text/")
            || mime.ends_with("+xml")
            || mime.ends_with("/xml")
            || mime.ends_with("javascript")
            || mime.ends_with("ecmascript")
            || mime == "application/x-www-form-urlencoded"
            || mime == "application/graphql" =>
        {
            Some(ContentKind::Text)
        }
        mime if mime.starts_with("audio/") => Some(ContentKind::Audio(match mime {
            "audio/mpeg" | "audio/mp3" => Some("mp3"),
            "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
            "audio/ogg" => Some("ogg"),
            "audio/flac" | "audio/x-flac" => Some("flac"),
            "audio/aac" => Some("aac"),
            "audio/mp4" | "audio/x-m4a" => Some("m4a"),
            _ => None,
        })),
        mime if mime.starts_with("video/") => Some(ContentKind::Video(match mime {
            "video/mp4" => Some("mp4"),
            "video/webm" => Some("webm"),
            "video/quicktime" => Some("mov"),
            "video/x-m4v" => Some("m4v"),
            _ => None,
        })),
        mime if mime.starts_with("font/") || mime.starts_with("application/font") => {
            Some(ContentKind::Font(match mime {
                "font/ttf" | "application/font-ttf" => Some("ttf"),
                "font/otf" | "application/font-otf" => Some("otf"),
                "font/woff" | "application/font-woff" => Some("woff"),
                "font/woff2" => Some("woff2"),
                _ => None,
            }))
        }
        _ => Some(ContentKind::Binary),
    };
    by_type.unwrap_or_else(|| kind_by_extension(url))
}

fn kind_by_extension(url: &str) -> ContentKind {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "json" | "map" | "webmanifest" => ContentKind::Json,
        "txt" | "js" | "mjs" | "cjs" | "ts" | "css" | "html" | "htm" | "xml" | "csv" | "md"
        | "yaml" | "yml" => ContentKind::Text,
        "png" => ContentKind::Image(ImageFormat::Png),
        "jpg" | "jpeg" => ContentKind::Image(ImageFormat::Jpeg),
        "gif" => ContentKind::Image(ImageFormat::Gif),
        "webp" => ContentKind::Image(ImageFormat::Webp),
        "svg" => ContentKind::Image(ImageFormat::Svg),
        "bmp" => ContentKind::Image(ImageFormat::Bmp),
        "ico" => ContentKind::Image(ImageFormat::Ico),
        "tif" | "tiff" => ContentKind::Image(ImageFormat::Tiff),
        "pdf" => ContentKind::Pdf,
        "mp3" => ContentKind::Audio(Some("mp3")),
        "wav" => ContentKind::Audio(Some("wav")),
        "ogg" => ContentKind::Audio(Some("ogg")),
        "m4a" => ContentKind::Audio(Some("m4a")),
        "flac" => ContentKind::Audio(Some("flac")),
        "aac" => ContentKind::Audio(Some("aac")),
        "mp4" => ContentKind::Video(Some("mp4")),
        "webm" => ContentKind::Video(Some("webm")),
        "mov" => ContentKind::Video(Some("mov")),
        "m4v" => ContentKind::Video(Some("m4v")),
        "woff" => ContentKind::Font(Some("woff")),
        "woff2" => ContentKind::Font(Some("woff2")),
        "ttf" => ContentKind::Font(Some("ttf")),
        "otf" => ContentKind::Font(Some("otf")),
        _ => ContentKind::Binary,
    }
}

/// The JSON laid out over lines, its keys in their own order, or `None`
/// when the text is not JSON.
pub(crate) fn pretty_json(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

/// The name of a copy opened in the system's app, or `None` for a kind that
/// is only saved: its extension is its kind's, never the address's.
pub(crate) fn open_file_name(sequence: u64, kind: ContentKind) -> Option<String> {
    let extension = kind.default_app_extension()?;
    Some(format!("response-{sequence}.{extension}"))
}

/// A name to save a response under, offered to the person who picks where:
/// the address's last segment, given the extension its kind has when it has
/// none.
pub(crate) fn file_name(url: &str, kind: ContentKind) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    // Past the host: a bare host is no file name.
    let path = match path.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None => path,
    };
    let last = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let mut name: String = last
        .chars()
        .filter(|character| !matches!(character, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    if name.trim_matches('.').is_empty() {
        name = "response".to_string();
    }
    if !name.contains('.') {
        name.push('.');
        name.push_str(kind.extension());
    }
    name
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BodySource {
    /// The page kept the body; it is asked for it.
    Page,
    /// The app loads the address again.
    Load,
}

/// How the app may load a request's address again. The list of requests is
/// the page's word, and any frame in it can add to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadAgain {
    /// The page's own origin: loaded as the page would, with its cookies.
    WithCookies,
    WithoutCookies,
    /// A web page named an address on this machine or its network, which the
    /// app is not made to call for it.
    Refused,
}

pub(crate) fn load_again(request_url: &str, page_url: &str) -> LoadAgain {
    if same_origin(request_url, page_url) {
        LoadAgain::WithCookies
    } else if is_private_network_url(request_url) && !is_private_network_url(page_url) {
        LoadAgain::Refused
    } else {
        LoadAgain::WithoutCookies
    }
}

/// Where a request's body can come from, if anywhere: only a GET is sent
/// again, as sending anything else again could change something.
pub(crate) fn body_source(request: &RequestEntry) -> Option<BodySource> {
    if request.has_body {
        return Some(BodySource::Page);
    }
    let answered = request.status.is_some() && request.error.is_none();
    (answered
        && request.method.eq_ignore_ascii_case("GET")
        && request.kind != RequestKind::WebSocket
        && is_web_url(&request.url))
    .then_some(BodySource::Load)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Body {
    Loading,
    Text {
        raw: SharedString,
        pretty: Option<SharedString>,
    },
    Image(Arc<Image>),
    File {
        kind: ContentKind,
        bytes: Arc<[u8]>,
    },
    /// The page no longer holds it: replaced by newer ones, or the page moved on.
    Gone,
    TooLarge,
    Failed(SharedString),
}

/// A body read from its bytes and the type the server gave them, with the
/// bytes themselves for text that is not UTF-8, which is shown with
/// replacement characters but saved as it came.
pub(crate) fn body_from_bytes(
    content_type: &str,
    url: &str,
    bytes: Vec<u8>,
) -> (Body, Option<Arc<[u8]>>) {
    match content_kind(content_type, url) {
        ContentKind::Json | ContentKind::Text => match String::from_utf8(bytes) {
            Ok(text) => (text_body(text), None),
            Err(error) => {
                let bytes = error.into_bytes();
                let text = String::from_utf8_lossy(&bytes).into_owned();
                (text_body(text), Some(Arc::from(bytes)))
            }
        },
        ContentKind::Image(format) => (
            Body::Image(Arc::new(Image::from_bytes(format, bytes))),
            None,
        ),
        kind => (
            Body::File {
                kind,
                bytes: Arc::from(bytes),
            },
            None,
        ),
    }
}

/// Any text that reads as JSON is laid out as JSON, whatever its type said.
pub(crate) fn text_body(raw: String) -> Body {
    let looks_like_json = matches!(raw.trim_start().chars().next(), Some('{' | '['));
    Body::Text {
        pretty: looks_like_json
            .then(|| pretty_json(&raw))
            .flatten()
            .map(SharedString::from),
        raw: raw.into(),
    }
}

#[derive(Debug)]
pub(crate) struct ResourceTooLarge;

impl std::fmt::Display for ResourceTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the resource is larger than the viewer reads")
    }
}

impl std::error::Error for ResourceTooLarge {}

/// Loads `url` again for its body and its content type, reading at most
/// `limit` bytes.
pub(crate) async fn load_resource(
    http: Arc<dyn HttpClient>,
    url: String,
    cookie: Option<String>,
    limit: usize,
) -> anyhow::Result<(String, Vec<u8>)> {
    let mut request = gpui::http_client::Request::builder()
        .method("GET")
        .uri(url.as_str())
        .follow_redirects(RedirectPolicy::FollowAll);
    if let Some(cookie) = cookie {
        request = request.header("Cookie", cookie);
    }
    let mut response = http
        .send(request.body(AsyncBody::empty())?)
        .await
        .context(mark("Loading it again failed"))?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!(tr_message!(
            "Loading it again was answered {status}",
            status
        ));
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let mut bytes = Vec::new();
    response
        .body_mut()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(ResourceTooLarge.into());
    }
    Ok((content_type, bytes))
}

pub(crate) struct ResponseView {
    request: RequestEntry,
    tab: WeakEntity<BrowserView>,
    body: Body,
    /// The bytes as they came, where the text on show is not them.
    original: Option<Arc<[u8]>>,
    loaded_without_cookies: bool,
    show_pretty: bool,
    editor: Option<(bool, Entity<Editor>)>,
    _load: Task<()>,
    _save: Task<()>,
}

impl ResponseView {
    pub(crate) fn new(
        request: RequestEntry,
        tab: WeakEntity<BrowserView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            request,
            tab,
            body: Body::Loading,
            original: None,
            loaded_without_cookies: false,
            show_pretty: true,
            editor: None,
            _load: Task::ready(()),
            _save: Task::ready(()),
        };
        this.load(cx);
        this
    }

    pub(crate) fn request_id(&self) -> u64 {
        self.request.id
    }

    #[cfg(test)]
    pub(crate) fn body(&self) -> &Body {
        &self.body
    }

    #[cfg(test)]
    pub(crate) fn loaded_without_cookies(&self) -> bool {
        self.loaded_without_cookies
    }

    /// The text on show, as the copy buttons copy it.
    pub(crate) fn shown_text(&self) -> Option<SharedString> {
        match &self.body {
            Body::Text { raw, pretty } => Some(
                pretty
                    .clone()
                    .filter(|_| self.show_pretty)
                    .unwrap_or_else(|| raw.clone()),
            ),
            _ => None,
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            self.body = Body::Gone;
            return;
        };
        let content_type = self.response_header("content-type");
        let url = self.request.url.to_string();
        let background = cx.background_executor().clone();
        let answer: LocalBoxFuture<'static, (Body, Option<Arc<[u8]>>)> =
            match body_source(&self.request) {
                Some(BodySource::Page) => {
                    let tab = tab.read(cx);
                    let Some(id) = tab.devtools.read(cx).page_body_id(&self.request) else {
                        self.body = Body::Gone;
                        return;
                    };
                    let answer =
                        tab.run_page_script(&page_body_script(id), MAX_BODY_ANSWER_BYTES, cx);
                    async move {
                        match answer.await {
                            Ok(Some(text)) => {
                                (background.spawn(async move { text_body(text) }).await, None)
                            }
                            Ok(None) => (Body::Gone, None),
                            Err(error) => {
                                log::debug!("reading a request body from the page: {error:#}");
                                (Body::Gone, None)
                            }
                        }
                    }
                    .boxed_local()
                }
                Some(BodySource::Load) => {
                    let tab = tab.read(cx);
                    let cookie =
                        match load_again(&url, tab.url()) {
                            LoadAgain::Refused => {
                                self.body = Body::Failed(
                                t("Not loaded again: a page on the web named an address on this \
                                 machine or its network")
                                    .into(),
                            );
                                return;
                            }
                            LoadAgain::WithCookies => tab.cookie_header(&url, cx),
                            LoadAgain::WithoutCookies => {
                                self.loaded_without_cookies = true;
                                Task::ready(Ok(None))
                            }
                        };
                    let http = cx.http_client();
                    async move {
                        let cookie = cookie.await.log_err().flatten();
                        background
                            .spawn(async move {
                                match load_resource(http, url.clone(), cookie, MAX_RESOURCE_BYTES)
                                    .await
                                {
                                    Ok((served_type, bytes)) => {
                                        let content_type = if served_type.is_empty() {
                                            content_type
                                        } else {
                                            served_type
                                        };
                                        body_from_bytes(&content_type, &url, bytes)
                                    }
                                    Err(error) if error.is::<ResourceTooLarge>() => {
                                        (Body::TooLarge, None)
                                    }
                                    Err(error) => (Body::Failed(error_text(&error).into()), None),
                                }
                            })
                            .await
                    }
                    .boxed_local()
                }
                None => {
                    self.body = Body::Gone;
                    return;
                }
            };
        self._load = cx.spawn(async move |this, cx| {
            let (body, original) = answer.await;
            this.update(cx, |this, cx| {
                this.body = body;
                this.original = original;
                this.editor = None;
                cx.notify();
            })
            .ok();
        });
    }

    fn response_header(&self, name: &str) -> String {
        self.request
            .response_headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.to_string())
            .unwrap_or_default()
    }

    fn kind(&self) -> ContentKind {
        match &self.body {
            Body::Text {
                pretty: Some(_), ..
            } => ContentKind::Json,
            Body::Text { .. } => ContentKind::Text,
            Body::Image(image) => ContentKind::Image(image.format),
            Body::File { kind, .. } => *kind,
            _ => content_kind(&self.response_header("content-type"), &self.request.url),
        }
    }

    /// The bytes to save or open, as the server sent them. Copied, so only
    /// made when asked for.
    fn bytes_to_save(&self) -> Option<Arc<[u8]>> {
        match &self.body {
            Body::Text { raw, .. } => Some(
                self.original
                    .clone()
                    .unwrap_or_else(|| Arc::from(raw.as_bytes())),
            ),
            Body::Image(image) => Some(Arc::from(image.bytes.as_slice())),
            Body::File { bytes, .. } => Some(bytes.clone()),
            _ => None,
        }
    }

    fn body_size(&self) -> Option<usize> {
        match &self.body {
            Body::Text { raw, .. } => Some(
                self.original
                    .as_ref()
                    .map_or(raw.len(), |original| original.len()),
            ),
            Body::Image(image) => Some(image.bytes.len()),
            Body::File { bytes, .. } => Some(bytes.len()),
            _ => None,
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        match &self.body {
            Body::Image(image) => cx.write_to_clipboard(ClipboardItem::new_image(image)),
            _ => {
                if let Some(text) = self.shown_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                }
            }
        }
    }

    fn open_in_new_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.request.url.to_string();
        if let Some(tab) = self.tab.upgrade().filter(|_| is_web_url(&url)) {
            tab.update(cx, |tab, cx| tab.open_requested_window(url, window, cx));
        }
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let Some(bytes) = self.bytes_to_save() else {
            return;
        };
        let name = file_name(&self.request.url, self.kind());
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let chosen = cx.prompt_for_new_path(&directory, Some(&name));
        self._save = cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            cx.background_spawn(async move { std::fs::write(&path, &bytes) })
                .await
                .context(mark("saving a response"))
                .log_err();
        });
    }

    /// Opens a copy in the app the system keeps for its kind, as a PDF or a
    /// document needs a reader the panel is not. Only a document that app
    /// shows is opened: anything else is only saved, where the person picks.
    fn open_in_default_app(&mut self, cx: &mut Context<Self>) {
        let kind = self.kind();
        if kind.default_app_extension().is_none() {
            return;
        }
        let Some(bytes) = self.bytes_to_save() else {
            return;
        };
        self._save = cx.spawn(async move |_, cx| {
            let written = cx
                .background_spawn(async move { write_copy_to_open(kind, &bytes) })
                .await;
            match written {
                Ok(path) => cx.update(|cx| cx.open_with_system(&path)),
                Err(error) => log::error!("writing a response to open it: {error:#}"),
            }
        });
    }

    fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Editor>> {
        let text = self.shown_text()?;
        let pretty = self.show_pretty;
        if let Some((built_pretty, editor)) = &self.editor
            && *built_pretty == pretty
        {
            return Some(editor.clone());
        }
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_text(text.to_string(), window, cx);
            editor.set_read_only(true);
            editor.set_show_gutter(false, cx);
            editor
        });
        self.editor = Some((pretty, editor.clone()));
        Some(editor)
    }

    #[cfg(test)]
    pub(crate) fn set_pretty_for_test(&mut self, pretty: bool, cx: &mut Context<Self>) {
        self.show_pretty = pretty;
        cx.notify();
    }
}

/// Writes a copy to open under a name no earlier copy has, in this run's
/// own folder.
fn write_copy_to_open(kind: ContentKind, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    static CLEANED_UP: AtomicBool = AtomicBool::new(false);
    static NEXT_COPY: AtomicU64 = AtomicU64::new(1);
    let clean_up = !CLEANED_UP.swap(true, Ordering::AcqRel);
    let directory = copies_directory(
        &paths::temp_dir().join("devtools-responses"),
        std::process::id(),
        clean_up.then_some(STALE_COPIES_AGE),
    )?;
    let name = open_file_name(NEXT_COPY.fetch_add(1, Ordering::Relaxed), kind)
        .context(mark("this kind is only saved"))?;
    let path = directory.join(name);
    write_new_file(&path, bytes)?;
    Ok(path)
}

/// This process's folder of copies under `root`, made if missing. With
/// `stale_after`, copies of other runs older than that go first, and so does
/// whatever an earlier process with this id left.
fn copies_directory(
    root: &Path,
    process_id: u32,
    stale_after: Option<Duration>,
) -> std::io::Result<PathBuf> {
    let own = root.join(process_id.to_string());
    if let Some(stale_after) = stale_after
        && let Ok(entries) = std::fs::read_dir(root)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            let stale = path == own
                || entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age >= stale_after);
            if !stale {
                continue;
            }
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(error) = removed {
                log::warn!("removing an old response copy {path:?}: {error}");
            }
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&own)?;
    Ok(own)
}

/// Never over an existing file, and never runnable.
fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn format_bytes(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

impl Render for ResponseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.kind();
        let size = self.body_size().map(format_bytes);
        let opens_in_tab = is_web_url(&self.request.url);
        let has_pretty = matches!(
            &self.body,
            Body::Text {
                pretty: Some(_),
                ..
            }
        );
        let loaded = size.is_some();
        let opens_in_app = kind.default_app_extension().is_some();
        let message = |text: SharedString| {
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element()
        };
        let content = match self.body.clone() {
            Body::Loading => message(t("Loading…").into()),
            Body::Text { .. } => match self.editor(window, cx) {
                Some(editor) => div().size_full().child(editor).into_any_element(),
                None => message(t("Nothing to show").into()),
            },
            Body::Image(image) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(ImageSource::Image(image))
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Body::File { kind, .. } => v_flex()
                .gap_1()
                .child(Icon::new(IconName::File).color(Color::Muted))
                .child(message(
                    match (kind.opens_in_tab(), opens_in_app) {
                        (true, true) => tr!(
                            "{kind} — the panel cannot show this; open it in a new tab, in its app or save it",
                            kind = kind.describe()
                        ),
                        (true, false) => tr!(
                            "{kind} — the panel cannot show this; open it in a new tab or save it",
                            kind = kind.describe()
                        ),
                        (false, true) => tr!(
                            "{kind} — the panel cannot show this; open it in its app or save it",
                            kind = kind.describe()
                        ),
                        (false, false) => tr!(
                            "{kind} — the panel cannot show this; save it",
                            kind = kind.describe()
                        ),
                    }
                    .into(),
                ))
                .into_any_element(),
            Body::Gone => message(t("The page no longer holds this body").into()),
            Body::TooLarge => message(
                tr!("Larger than {size} — open it in a new tab instead", size = format_bytes(MAX_RESOURCE_BYTES))
                .into(),
            ),
            Body::Failed(error) => message(error),
        };
        let button = |id: &'static str, icon: IconName, tip: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::XSmall)
                .tooltip(Tooltip::text(tip))
        };
        v_flex()
            .size_full()
            .gap_1()
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        Label::new({
                            let mut header = kind.describe().to_string();
                            if let Some(size) = &size {
                                header.push_str(" · ");
                                header.push_str(size);
                            }
                            if self.loaded_without_cookies {
                                header.push_str(t(" · loaded without cookies"));
                            }
                            header
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .when(has_pretty, |this| {
                        this.child(
                            Button::new("response-pretty", t("Pretty"))
                                .label_size(LabelSize::XSmall)
                                .toggle_state(self.show_pretty)
                                .tooltip(Tooltip::text(t("Lay the JSON out over lines")))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_pretty = !this.show_pretty;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(
                        matches!(self.body, Body::Text { .. } | Body::Image(_)),
                        |this| {
                            this.child(
                                button(
                                    "response-copy",
                                    IconName::Copy,
                                    if matches!(self.body, Body::Image(_)) {
                                        t("Copy Image")
                                    } else {
                                        t("Copy")
                                    },
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                            )
                        },
                    )
                    .when(opens_in_tab && (kind.opens_in_tab() || !loaded), |this| {
                        this.child(
                            button(
                                "response-open-tab",
                                IconName::ArrowUpRight,
                                t("Open in New Tab"),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_in_new_tab(window, cx)),
                            ),
                        )
                    })
                    .when(
                        matches!(self.body, Body::File { .. }) && opens_in_app,
                        |this| {
                            this.child(
                                button(
                                    "response-open-app",
                                    IconName::FileDoc,
                                    t("Open in Default App"),
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.open_in_default_app(cx)),
                                ),
                            )
                        },
                    )
                    .when(loaded, |this| {
                        this.child(
                            button("response-save", IconName::Download, t("Save As…"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_as(cx))),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::http_client::{FakeHttpClient, Response};

    #[test]
    fn a_response_is_known_by_its_type_then_its_extension() {
        let url = "https://a.test/x";
        assert_eq!(
            content_kind("application/json; charset=utf-8", url),
            ContentKind::Json
        );
        assert_eq!(
            content_kind("application/problem+json", url),
            ContentKind::Json
        );
        assert_eq!(content_kind("text/html", url), ContentKind::Text);
        assert_eq!(
            content_kind("application/javascript", url),
            ContentKind::Text
        );
        assert_eq!(content_kind("application/atom+xml", url), ContentKind::Text);
        assert_eq!(
            content_kind("IMAGE/PNG", url),
            ContentKind::Image(ImageFormat::Png)
        );
        assert_eq!(
            content_kind("image/svg+xml", url),
            ContentKind::Image(ImageFormat::Svg)
        );
        assert_eq!(
            content_kind("image/x-icon", url),
            ContentKind::Image(ImageFormat::Ico)
        );
        assert_eq!(
            content_kind("image/avif", url),
            ContentKind::Binary,
            "one the panel cannot draw"
        );
        assert_eq!(content_kind("application/pdf", url), ContentKind::Pdf);
        assert_eq!(
            content_kind("video/mp4", url),
            ContentKind::Video(Some("mp4"))
        );
        assert_eq!(
            content_kind("video/x-unknown", url),
            ContentKind::Video(None)
        );
        assert_eq!(
            content_kind("font/woff2", url),
            ContentKind::Font(Some("woff2"))
        );
        assert_eq!(
            content_kind("", "https://a.test/a.wav"),
            ContentKind::Audio(Some("wav"))
        );
        assert_eq!(content_kind("application/zip", url), ContentKind::Binary);
        assert_eq!(
            content_kind("", "https://a.test/doc.PDF?x=1"),
            ContentKind::Pdf
        );
        assert_eq!(
            content_kind("application/octet-stream", "https://a.test/a.jpeg#top"),
            ContentKind::Image(ImageFormat::Jpeg)
        );
        assert_eq!(content_kind("", "https://a.test/"), ContentKind::Binary);
    }

    #[test]
    fn json_is_laid_out_in_its_own_order_and_other_text_is_not() {
        assert_eq!(
            pretty_json(" {\"z\":1,\"a\":{\"k\":null}} ").as_deref(),
            Some("{\n  \"z\": 1,\n  \"a\": {\n    \"k\": null\n  }\n}")
        );
        assert_eq!(pretty_json("{oops"), None);
        assert_eq!(pretty_json(""), None);
        assert_eq!(
            text_body("[1]".into()),
            Body::Text {
                raw: "[1]".into(),
                pretty: Some("[\n  1\n]".into())
            },
            "JSON sent as text is still laid out"
        );
        assert_eq!(
            text_body("hello".into()),
            Body::Text {
                raw: "hello".into(),
                pretty: None
            }
        );
    }

    #[test]
    fn a_saved_response_is_named_by_its_address() {
        assert_eq!(
            file_name("https://a.test/files/report.pdf?v=2", ContentKind::Pdf),
            "report.pdf"
        );
        assert_eq!(
            file_name("https://a.test/api/users", ContentKind::Json),
            "users.json"
        );
        assert_eq!(
            file_name("https://a.test/", ContentKind::Text),
            "response.txt"
        );
        assert_eq!(
            file_name("https://a.test", ContentKind::Json),
            "response.json"
        );
        assert_eq!(
            file_name("https://a.test/..", ContentKind::Binary),
            "response.bin"
        );
        assert_eq!(
            file_name("https://a.test/a%3Fb:c", ContentKind::Binary),
            "a%3Fbc.bin"
        );
        assert_eq!(
            file_name("", ContentKind::Image(ImageFormat::Png)),
            "response.png"
        );
    }

    #[test]
    fn only_a_document_opens_in_its_app_and_its_name_never_comes_from_the_address() {
        let opened =
            |content_type: &str, url: &str| open_file_name(7, content_kind(content_type, url));
        assert_eq!(
            opened("application/pdf", "https://a.test/evil.command").as_deref(),
            Some("response-7.pdf")
        );
        assert_eq!(
            opened("image/png", "https://a.test/a.app").as_deref(),
            Some("response-7.png")
        );
        assert_eq!(
            opened("audio/mpeg", "https://a.test/x.lnk").as_deref(),
            Some("response-7.mp3")
        );
        assert_eq!(
            opened("font/ttf", "https://a.test/x.terminal").as_deref(),
            Some("response-7.ttf")
        );
        for (content_type, url) in [
            ("application/octet-stream", "https://a.test/setup.exe"),
            ("application/x-msdownload", "https://a.test/setup.exe"),
            ("", "https://a.test/run.command"),
            ("text/html", "https://a.test/page.html"),
            ("application/json", "https://a.test/a.json"),
            ("image/svg+xml", "https://a.test/a.svg"),
            ("video/x-unknown", "https://a.test/a.mp4"),
            ("application/zip", "https://a.test/a.zip"),
        ] {
            assert_eq!(opened(content_type, url), None, "{content_type} {url}");
        }
        assert_eq!(
            file_name("https://a.test/setup.exe", ContentKind::Binary),
            "setup.exe",
            "Save As still offers the address's name: the person picks the path"
        );
    }

    #[test]
    fn the_pages_cookies_go_to_its_own_origin_only() {
        let page = "https://app.test/home";
        assert_eq!(
            load_again("https://app.test/api/x", page),
            LoadAgain::WithCookies
        );
        assert_eq!(
            load_again("https://cdn.other.test/a.png", page),
            LoadAgain::WithoutCookies
        );
        assert_eq!(
            load_again("http://app.test/api/x", page),
            LoadAgain::WithoutCookies,
            "another scheme is another origin"
        );
        for local in [
            "http://localhost:8080/admin",
            "http://127.0.0.1/",
            "http://192.168.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://nas.local/",
        ] {
            assert_eq!(load_again(local, page), LoadAgain::Refused, "{local}");
        }
        assert_eq!(
            load_again("http://localhost:8080/api", "http://localhost:3000/"),
            LoadAgain::WithoutCookies,
            "a page served from this machine may name its own services"
        );
        assert_eq!(
            load_again("http://localhost:3000/api", "http://localhost:3000/"),
            LoadAgain::WithCookies
        );
    }

    #[test]
    fn text_that_is_not_utf8_is_shown_mended_but_kept_as_it_came() {
        let latin1 = b"r\xe9sum\xe9".to_vec();
        let (body, original) = body_from_bytes("text/plain", "https://a.test/x", latin1.clone());
        assert_eq!(
            body,
            Body::Text {
                raw: "r\u{fffd}sum\u{fffd}".into(),
                pretty: None
            }
        );
        assert_eq!(original.as_deref(), Some(latin1.as_slice()));
        let (_, original) = body_from_bytes("text/plain", "https://a.test/x", b"fine".to_vec());
        assert_eq!(original, None, "UTF-8 text is its own bytes");
    }

    fn scratch_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "browser-ui-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        directory
    }

    #[test]
    fn a_copy_to_open_never_replaces_a_file_and_cannot_run() {
        let directory = scratch_directory("copy");
        let path = directory.join("response-1.pdf");
        write_new_file(&path, b"%PDF").expect("written");
        assert_eq!(std::fs::read(&path).expect("readable"), b"%PDF");
        assert!(
            write_new_file(&path, b"other").is_err(),
            "an existing file, or a link planted there, is not written through"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .expect("there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&directory).expect("removed");
    }

    #[test]
    fn copies_of_earlier_runs_are_removed_on_the_first_open_of_a_run() {
        let root = scratch_directory("copies");
        std::fs::create_dir_all(root.join("1")).expect("another run's folder");
        std::fs::write(root.join("1").join("response-1.pdf"), b"x").expect("written");
        std::fs::write(root.join("3-setup.exe"), b"x").expect("an old copy");
        std::fs::create_dir_all(root.join("42")).expect("this id's folder");
        std::fs::write(root.join("42").join("response-1.pdf"), b"x").expect("written");

        let kept = copies_directory(&root, 42, Some(Duration::from_secs(3600))).expect("made");
        assert_eq!(kept, root.join("42"));
        assert!(root.join("1").exists(), "a recent run's copies stay");
        assert!(
            !root.join("42").join("response-1.pdf").exists(),
            "an earlier process with this id is gone"
        );

        copies_directory(&root, 42, None).expect("made");
        assert!(
            root.join("1").exists(),
            "nothing is removed after the first open"
        );

        copies_directory(&root, 42, Some(Duration::ZERO)).expect("made");
        assert!(!root.join("1").exists());
        assert!(!root.join("3-setup.exe").exists());
        assert!(root.join("42").is_dir());
        std::fs::remove_dir_all(&root).expect("removed");
    }

    fn request(
        method: &str,
        kind: RequestKind,
        status: Option<u16>,
        has_body: bool,
    ) -> RequestEntry {
        RequestEntry {
            id: 1,
            epoch: 0,
            method: method.to_string().into(),
            url: "https://a.test/x".into(),
            kind,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            status,
            status_assumed: false,
            status_text: "".into(),
            error: None,
            size: None,
            start: 0.,
            duration: None,
            has_body,
            frames: None,
        }
    }

    #[test]
    fn only_a_kept_body_or_an_answered_get_is_shown() {
        assert_eq!(
            body_source(&request("POST", RequestKind::Fetch, Some(200), true)),
            Some(BodySource::Page)
        );
        assert_eq!(
            body_source(&request("get", RequestKind::Image, Some(200), false)),
            Some(BodySource::Load)
        );
        assert_eq!(
            body_source(&request("POST", RequestKind::Xhr, Some(200), false)),
            None
        );
        assert_eq!(
            body_source(&request("GET", RequestKind::Fetch, None, false)),
            None
        );
        assert_eq!(
            body_source(&request("GET", RequestKind::WebSocket, Some(101), false)),
            None
        );
        let mut failed = request("GET", RequestKind::Fetch, Some(200), false);
        failed.error = Some("blocked".into());
        assert_eq!(body_source(&failed), None);
        let mut local = request("GET", RequestKind::Document, Some(200), false);
        local.url = "file:///etc/hosts".into();
        assert_eq!(body_source(&local), None, "only web addresses are loaded");
    }

    fn serving(status: u16, body: &'static [u8]) -> Arc<dyn HttpClient> {
        FakeHttpClient::create(move |_| async move {
            Ok(Response::builder()
                .status(status)
                .header("content-type", "text/plain")
                .body(AsyncBody::from(body.to_vec()))?)
        })
    }

    #[test]
    fn a_resource_is_read_up_to_its_limit_and_no_further() {
        let url = "https://a.test/x".to_string();
        let (content_type, bytes) =
            futures::executor::block_on(load_resource(serving(200, b"abcd"), url.clone(), None, 4))
                .expect("loaded");
        assert_eq!(
            (content_type.as_str(), bytes.as_slice()),
            ("text/plain", &b"abcd"[..])
        );
        let too_large = futures::executor::block_on(load_resource(
            serving(200, b"abcde"),
            url.clone(),
            None,
            4,
        ))
        .expect_err("over the limit");
        assert!(too_large.is::<ResourceTooLarge>());
        let refused = futures::executor::block_on(load_resource(serving(404, b""), url, None, 4))
            .expect_err("a 404");
        assert!(format!("{refused:#}").contains("404"));
    }
}
