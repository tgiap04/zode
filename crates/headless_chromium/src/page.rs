//! What a tab asks of its page.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use futures::channel::oneshot;
use serde_json::{Value, json};

use crate::connection::{Connection, lock};
use crate::input::{self, KeyInput, MouseButton, MouseInput, MouseKind, WheelInput};
use crate::page_events::{PageState, View};
use crate::{Area, Browser, Cookie, FileChooser, SameSite};

/// A page of the browser. Commands are queued at once and never block; the page
/// closes with [`Page::close`] or its last clone.
#[derive(Clone)]
pub struct Page {
    handle: Arc<Handle>,
}

struct Handle {
    state: Arc<PageState>,
    /// Keeps the browser running while the page is open.
    browser: Browser,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.browser.close_page(&self.state);
    }
}

type Answer<T> = oneshot::Receiver<Result<T>>;
type Command = (Option<String>, &'static str, Value);

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// The most device pixels a picture of an area has.
const PICTURE_PIXELS: f64 = 64_000_000.;
/// How soon after its key a cut, copy or paste is asked for.
const ASKS_RIGHT_AWAY: Duration = Duration::from_millis(500);

/// Sends every command and calls `done` with their answers, in order.
fn send_all(
    connection: &Arc<Connection>,
    commands: Vec<Command>,
    done: impl FnOnce(Vec<Result<Value>>) + Send + 'static,
) {
    if commands.is_empty() {
        done(Vec::new());
        return;
    }
    type Done = Box<dyn FnOnce(Vec<Result<Value>>) + Send>;
    let answers: Vec<Option<Result<Value>>> = commands.iter().map(|_| None).collect();
    let pending = Arc::new(Mutex::new((
        answers,
        commands.len(),
        Some(Box::new(done) as Done),
    )));
    for (index, (session, method, params)) in commands.into_iter().enumerate() {
        let pending = pending.clone();
        connection.send(
            session.as_deref(),
            method,
            params,
            Box::new(move |result| {
                let finished = {
                    let mut pending = lock(&pending);
                    let (answers, left, done) = &mut *pending;
                    if let Some(answer) = answers.get_mut(index) {
                        *answer = Some(result);
                    }
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        done.take()
                            .map(|done| (done, answers.drain(..).flatten().collect()))
                    } else {
                        None
                    }
                };
                if let Some((done, answers)) = finished {
                    done(answers);
                }
            }),
        );
    }
}

fn picture(result: Result<Value>) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(text(&result?["data"]))
        .context("the browser's data is not base64")
}

fn cookie_from(value: &Value) -> Cookie {
    let session = value["session"] == true;
    Cookie {
        name: text(&value["name"]).to_string(),
        value: text(&value["value"]).to_string(),
        domain: text(&value["domain"]).to_string(),
        path: text(&value["path"]).to_string(),
        http_only: value["httpOnly"] == true,
        secure: value["secure"] == true,
        expires: value["expires"]
            .as_f64()
            .filter(|expires| !session && *expires >= 0.)
            .map(|expires| expires as i64),
        same_site: match text(&value["sameSite"]) {
            "Lax" => Some(SameSite::Lax),
            "Strict" => Some(SameSite::Strict),
            "None" => Some(SameSite::None),
            _ => None,
        },
    }
}

/// The address of a domain, with an IPv6 one in brackets.
fn origin_of(domain: &str, secure: bool) -> String {
    let scheme = if secure { "https" } else { "http" };
    if domain.contains(':') && !domain.starts_with('[') {
        format!("{scheme}://[{domain}]")
    } else {
        format!("{scheme}://{domain}")
    }
}

fn cookie_parameters(cookie: &Cookie) -> Value {
    let path = if cookie.path.is_empty() {
        "/"
    } else {
        &cookie.path
    };
    let mut parameters = serde_json::Map::new();
    parameters.insert("name".into(), json!(cookie.name));
    parameters.insert("value".into(), json!(cookie.value));
    parameters.insert("path".into(), json!(path));
    parameters.insert("secure".into(), json!(cookie.secure));
    parameters.insert("httpOnly".into(), json!(cookie.http_only));
    // A domain without its leading dot is one host's alone, which the browser
    // only takes from an address.
    if cookie.domain.starts_with('.') {
        parameters.insert("domain".into(), json!(cookie.domain));
    } else {
        let url = format!("{}{path}", origin_of(&cookie.domain, cookie.secure));
        parameters.insert("url".into(), json!(url));
    }
    if let Some(expires) = cookie.expires {
        parameters.insert("expires".into(), json!(expires));
    }
    if let Some(same_site) = cookie.same_site {
        let name = match same_site {
            SameSite::Lax => "Lax",
            SameSite::Strict => "Strict",
            SameSite::None => "None",
        };
        parameters.insert("sameSite".into(), json!(name));
    }
    Value::Object(parameters)
}

impl Page {
    pub(crate) fn new(state: Arc<PageState>, browser: Browser) -> Self {
        Self {
            handle: Arc::new(Handle { state, browser }),
        }
    }

    fn state(&self) -> &Arc<PageState> {
        &self.handle.state
    }

    fn notify(&self, method: &str, params: Value) {
        self.state().notify(method, params);
    }

    fn ask<T: Send + 'static>(
        &self,
        session: bool,
        method: &str,
        params: Value,
        read: impl FnOnce(Result<Value>) -> Result<T> + Send + 'static,
    ) -> Answer<T> {
        let (sender, receiver) = oneshot::channel();
        let state = self.state();
        state.connection.send(
            session.then_some(state.session.as_str()),
            method,
            params,
            Box::new(move |result| {
                sender.send(read(result)).ok();
            }),
        );
        receiver
    }

    pub fn navigate(&self, url: &str) {
        self.asked_for_a_document();
        self.notify("Page.navigate", json!({"url": url}));
    }

    pub fn reload(&self, ignore_cache: bool) {
        self.asked_for_a_document();
        self.notify("Page.reload", json!({"ignoreCache": ignore_cache}));
    }

    pub fn stop(&self) {
        self.notify("Page.stopLoading", json!({}));
    }

    pub fn go_back(&self) {
        self.go(-1);
    }

    pub fn go_forward(&self) {
        self.go(1);
    }

    /// What the editor asks for may save again; what a page does to itself
    /// may not.
    fn asked_for_a_document(&self) {
        lock(&self.state().data).saved_since_press = 0;
    }

    fn go(&self, step: i64) {
        self.asked_for_a_document();
        let state = self.state().clone();
        self.state().connection.send(
            Some(&self.state().session),
            "Page.getNavigationHistory",
            json!({}),
            Box::new(move |result| {
                let Ok(history) = result else { return };
                let Some(index) = history["currentIndex"]
                    .as_i64()
                    .and_then(|current| usize::try_from(current + step).ok())
                else {
                    return;
                };
                let Some(entry) = history["entries"].get(index) else {
                    return;
                };
                state.notify(
                    "Page.navigateToHistoryEntry",
                    json!({"entryId": entry["id"]}),
                );
            }),
        );
    }

    /// `width` and `height` are the tab's; `scale` is the screen's.
    pub fn resize(&self, width: u32, height: u32, scale: f64, zoom: f64) {
        let view = View::new(width, height, scale, zoom);
        {
            let mut data = lock(&self.state().data);
            if data.view == view {
                return;
            }
            data.view = view;
        }
        self.state().apply_view();
    }

    /// Stops or restarts the page's frames.
    pub fn set_visible(&self, visible: bool) {
        if lock(&self.state().data).visible == visible {
            return;
        }
        if visible {
            lock(&self.state().data).visible = true;
            self.state().start_frames();
        } else {
            self.state().hide();
            self.notify("Page.stopScreencast", json!({}));
        }
    }

    /// What `script` evaluates to; a throw is an error. Promises are not waited
    /// for.
    pub fn evaluate(&self, script: &str) -> Answer<Value> {
        let params = json!({
            "expression": script,
            "returnByValue": true,
            "awaitPromise": false,
        });
        self.ask(true, "Runtime.evaluate", params, |result| {
            let mut result = result?;
            if let Some(details) = result.get("exceptionDetails") {
                let message = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("the script threw");
                bail!("{message}");
            }
            Ok(result
                .pointer_mut("/result/value")
                .map(Value::take)
                .unwrap_or_default())
        })
    }

    /// A PNG of the page, in the screen's pixels; of the whole page, one for
    /// each of the page's own.
    pub fn screenshot(&self, area: Area) -> Answer<Vec<u8>> {
        let (sender, receiver) = oneshot::channel();
        let state = self.state().clone();
        lock(&state.data).capturing += 1;
        let finish = {
            let state = state.clone();
            move |result: Result<Vec<u8>>| {
                {
                    let mut data = lock(&state.data);
                    data.capturing = data.capturing.saturating_sub(1);
                }
                sender.send(result).ok();
            }
        };
        match area {
            Area::Visible => capture(&state, json!({"format": "png"}), finish),
            Area::Rectangle { width, height, .. } if !(width > 0. && height > 0.) => {
                finish(Err(anyhow!("there is nothing in an empty rectangle")));
            }
            area => {
                let page = state.clone();
                let factor = lock(&state.data).view.factor();
                state.connection.send(
                    Some(&state.session),
                    "Page.getLayoutMetrics",
                    json!({}),
                    Box::new(move |metrics| {
                        let metrics = match metrics {
                            Ok(metrics) => metrics,
                            Err(error) => return finish(Err(error)),
                        };
                        let after = page.clone();
                        capture(&page, clip(area, &metrics, factor), move |picture| {
                            if matches!(area, Area::WholePage { .. }) {
                                // Drawing past the viewport leaves the page
                                // without its scroll bars.
                                after.lay_out_again();
                            }
                            finish(picture);
                        });
                    }),
                );
            }
        }
        receiver
    }

    /// The cookies sent to `url`, or with none every cookie of the profile.
    pub fn cookies(&self, url: Option<&str>) -> Answer<Vec<Cookie>> {
        let (session, method, params) = match url {
            Some(url) => (true, "Network.getCookies", json!({"urls": [url]})),
            None => (false, "Storage.getCookies", json!({})),
        };
        self.ask(session, method, params, |result| {
            let result = result?;
            let cookies = result["cookies"].as_array().context("no list of cookies")?;
            Ok(cookies.iter().map(cookie_from).collect())
        })
    }

    /// Answers how many of them the browser took.
    pub fn set_cookies(&self, cookies: Vec<Cookie>) -> Answer<usize> {
        let (sender, receiver) = oneshot::channel();
        let state = self.state();
        let commands = cookies
            .iter()
            .map(|cookie| {
                (
                    Some(state.session.clone()),
                    "Network.setCookie",
                    cookie_parameters(cookie),
                )
            })
            .collect();
        let connection = state.connection.clone();
        send_all(&state.connection, commands, move |answers| {
            let taken = answers
                .iter()
                .filter(|answer| matches!(answer, Ok(answer) if answer["success"] != false))
                .count();
            let result = if taken == 0 && connection.is_closed() {
                Err(anyhow!("the browser is no longer running"))
            } else {
                Ok(taken)
            };
            sender.send(result).ok();
        });
        receiver
    }

    pub fn delete_cookie(&self, cookie: &Cookie) -> Answer<()> {
        let params = json!({
            "name": cookie.name,
            "domain": cookie.domain,
            "path": cookie.path,
        });
        self.ask(true, "Network.deleteCookies", params, |result| {
            result.map(|_| ())
        })
    }

    /// Clears the profile's cookies, cache, history and everything any site has
    /// stored in it.
    pub fn clear_data(&self) -> Answer<()> {
        let (sender, receiver) = oneshot::channel();
        let browser = self.handle.browser.clone();
        let thread = std::thread::Builder::new()
            .name("headless-browser-clear".into())
            .spawn(move || {
                sender.send(browser.clear_data()).ok();
            });
        if let Err(error) = thread {
            log::error!("headless browser: couldn't start a thread: {error}");
        }
        receiver
    }

    /// The back and forward buttons move through the history, which a browser
    /// with no window does not do itself.
    pub fn mouse(&self, input: MouseInput) {
        if matches!(input.button, MouseButton::Back | MouseButton::Forward) {
            if input.kind == MouseKind::Down {
                self.go(if input.button == MouseButton::Back {
                    -1
                } else {
                    1
                });
            }
            return;
        }
        let factor = {
            let mut data = lock(&self.state().data);
            if input.kind == MouseKind::Down {
                data.pressed();
                data.saved_since_press = 0;
                data.clipboard_key = None;
            }
            data.input_factor()
        };
        self.state().input(
            "Input.dispatchMouseEvent",
            input::mouse_event(&input, factor),
        );
    }

    pub fn wheel(&self, input: WheelInput) {
        let factor = lock(&self.state().data).input_factor();
        self.state().input(
            "Input.dispatchMouseEvent",
            input::wheel_event(&input, factor),
        );
    }

    pub fn key(&self, input: KeyInput) {
        if input.down {
            let mut data = lock(&self.state().data);
            data.pressed();
            if input.key == "Enter" && !input.repeat {
                data.saved_since_press = 0;
            }
            data.clipboard_key =
                is_clipboard_key(&input).then(|| (input.key.clone(), Instant::now()));
        }
        self.state()
            .input("Input.dispatchKeyEvent", input::key_event(&input));
    }

    /// Types `text` where the caret is, as a paste or an input method does.
    pub fn insert_text(&self, text: &str) {
        lock(&self.state().data).clipboard_key = None;
        self.state()
            .input("Input.insertText", json!({"text": text}));
    }

    /// The key that asked for what is called right after it, if one did.
    fn asking_key(&self) -> Option<String> {
        lock(&self.state().data)
            .clipboard_key
            .take()
            .filter(|(_, at)| at.elapsed() < ASKS_RIGHT_AWAY)
            .map(|(key, _)| key)
    }

    /// Pastes `text` where the focus is, whichever frame that is in: the page's
    /// `paste` listeners there are told of it, and it is typed unless one of
    /// them prevents that. What is typed after this arrives after it. Right
    /// after the key that asks for it, nothing is pasted if the page took that
    /// key for itself. After a [`Page::copy`] not yet answered, what that takes
    /// is pasted instead.
    pub fn paste(&self, text: &str) {
        let key = self.asking_key();
        self.state().paste(text.to_string(), key);
    }

    /// What is selected where the focus is, to put on the clipboard, and for a
    /// cut takes it away where it can be edited. The page's `copy` or `cut`
    /// listeners are told first and may answer for it. `None` when there is
    /// nothing to take, as in a password field. The keys themselves copy and cut
    /// nothing, so call this for them, right after the key: a key the page took
    /// for itself gives `None`. An error says that nothing was taken, and why.
    pub fn copy(&self, cut: bool) -> Answer<Option<String>> {
        let key = self.asking_key();
        self.state().copy(cut, key)
    }

    /// Shows the word an input method is still composing at the caret; an empty
    /// one takes it away. [`Page::insert_text`] replaces it.
    pub fn compose(&self, text: &str) {
        lock(&self.state().data).clipboard_key = None;
        // The caret goes after it, counted as the DOM counts.
        let end = text.encode_utf16().count();
        self.state().input(
            "Input.imeSetComposition",
            json!({"text": text, "selectionStart": end, "selectionEnd": end}),
        );
    }

    pub fn print_to_pdf(&self) -> Answer<Vec<u8>> {
        self.ask(
            true,
            "Page.printToPDF",
            json!({"printBackground": true}),
            picture,
        )
    }

    pub fn answer_dialog(&self, accept: bool, text: Option<&str>) {
        let mut params = json!({"accept": accept});
        if let (Some(text), Some(params)) = (text, params.as_object_mut()) {
            params.insert("promptText".into(), json!(text));
        }
        self.notify("Page.handleJavaScriptDialog", params);
    }

    /// No files leaves the field as it was, and so does a field of a document
    /// the page no longer shows.
    pub fn choose_files(&self, chooser: FileChooser, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        {
            let data = lock(&self.state().data);
            if data.document != chooser.document
                || data.frame_documents.get(&chooser.frame) != chooser.frame_document.as_ref()
            {
                return;
            }
        }
        let files: Vec<String> = files
            .iter()
            .map(|file| file.to_string_lossy().into_owned())
            .collect();
        self.state().connection.notify(
            Some(&chooser.session),
            "DOM.setFileInputFiles",
            json!({"files": files, "backendNodeId": chooser.node}),
        );
    }

    /// The option picked in the menu of [`crate::PageSignal::SelectOpened`];
    /// `None` when the menu was dismissed.
    pub fn choose_option(&self, index: Option<usize>) {
        let Some(context) = lock(&self.state().data).select_context.take() else {
            return;
        };
        let index = index.map_or_else(|| "null".to_string(), |index| index.to_string());
        self.notify(
            "Runtime.evaluate",
            json!({"expression": format!("zodeChooseOption({index})"), "contextId": context}),
        );
    }

    pub fn close(&self) {
        self.handle.browser.close_page(self.state());
    }
}

fn capture(
    state: &Arc<PageState>,
    params: Value,
    finish: impl FnOnce(Result<Vec<u8>>) + Send + 'static,
) {
    state.connection.send(
        Some(&state.session),
        "Page.captureScreenshot",
        params,
        Box::new(move |result| finish(picture(result))),
    );
}

/// Whether the key, held with what it is, cuts, copies or pastes.
fn is_clipboard_key(input: &KeyInput) -> bool {
    let modifiers = input.modifiers;
    (modifiers.control || modifiers.meta || modifiers.shift)
        && ["c", "x", "v", "insert", "delete"]
            .iter()
            .any(|key| input.key.eq_ignore_ascii_case(key))
}

/// The capture of an area, which the protocol measures from the top of the
/// document and a caller from the top of the viewport. `factor` is how many
/// device pixels the page's pixel takes each way.
fn clip(area: Area, metrics: &Value, factor: f64) -> Value {
    let viewport = &metrics["cssVisualViewport"];
    let number = |value: &Value| value.as_f64().unwrap_or_default();
    let (x, y, width, height, beyond) = match area {
        Area::Rectangle {
            x,
            y,
            width,
            height,
        } => (
            x + number(&viewport["pageX"]),
            y + number(&viewport["pageY"]),
            width,
            height,
            false,
        ),
        Area::WholePage { max_height } => (
            0.,
            0.,
            number(&metrics["cssContentSize"]["width"]).min(16384.),
            number(&metrics["cssContentSize"]["height"]).min(f64::from(max_height)),
            true,
        ),
        Area::Visible => return json!({"format": "png"}),
    };
    // Whoever cuts up a whole page's picture takes its height for the page's.
    let density = if matches!(area, Area::WholePage { .. }) {
        1.
    } else {
        factor
    };
    let pixels = width * height * density * density;
    let scale = (PICTURE_PIXELS / pixels).sqrt().min(1.) * density / factor;
    json!({
        "format": "png",
        "captureBeyondViewport": beyond,
        "clip": {"x": x, "y": y, "width": width, "height": height, "scale": scale},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(area: Area, width: f64, height: f64, factor: f64) -> f64 {
        let metrics = json!({
            "cssContentSize": {"width": width, "height": height},
            "cssVisualViewport": {"pageX": 0, "pageY": 0},
        });
        clip(area, &metrics, factor)["clip"]["scale"]
            .as_f64()
            .expect("a scale")
    }

    const WHOLE: Area = Area::WholePage { max_height: 20_000 };

    #[test]
    fn a_whole_page_is_one_picture_pixel_for_each_of_its_own() {
        for factor in [1., 2., 1.4] {
            let pixels = scale(WHOLE, 700., 9000., factor) * factor;
            assert!((pixels - 1.).abs() < 1e-9, "{factor}: {pixels}");
        }
    }

    #[test]
    fn a_whole_page_too_large_is_taken_smaller() {
        // 10 000 by 10 000 is 100 million pixels, and 64 million are kept.
        for factor in [1., 2., 1.4] {
            let pixels = scale(WHOLE, 10_000., 10_000., factor) * factor;
            assert!((pixels - 0.8).abs() < 1e-9, "{factor}: {pixels}");
        }
    }

    #[test]
    fn a_rectangle_is_taken_as_the_screen_draws_it() {
        let area = Area::Rectangle {
            x: 0.,
            y: 0.,
            width: 700.,
            height: 900.,
        };
        assert_eq!(scale(area, 700., 9000., 2.), 1.);
    }
}
