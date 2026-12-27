//! A fake microphone, recognizer, keychain and server: no test opens a device,
//! asks for a permission or reaches the network.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use anyhow::{Result, anyhow};
use editor::Editor;
use futures::AsyncReadExt as _;
use futures::channel::mpsc;
use gpui::{
    App, AppContext as _, Entity, Focusable as _, Global, KeyBinding, KeyUpEvent, Keystroke,
    Modifiers, ModifiersChangedEvent, Task, TestAppContext, UpdateGlobal as _, VisualContext as _,
    VisualTestContext,
};
use http_client::{AsyncBody, FakeHttpClient, HttpClient, RedirectPolicy, Response};
use issue_trackers::test_http::Keychain;
use project::Project;
use settings::{DictationEngineContent, SettingsStore};
use terminal::TerminalBuilder;
use terminal::terminal_settings::{AlternateScroll, CursorShape};
use terminal_view::TerminalView;
use util::paths::PathStyle;
use workspace::{AppState, MultiWorkspace, Workspace};
use zode_credentials_provider::ZodeCredentialsProvider;

use crate::engine::{Access, Notice, Remedy};
use crate::microphone::{Capture, Microphone};
use crate::session::TIME_LIMIT;
use crate::system_speech::{RecognitionEvent, RecognitionRun, Recognizer, SystemSpeech};
use crate::{
    ApiKeyModal, ConsentStore, Dictation, DictationEnvironment, DictationIndicator, KEY_URL,
    SetApiKey, Status, Toggle,
};

const SHORTCUT: &str = "ctrl-alt-shift-v";
const KEY: &str = "sk-test-0123456789";
const ADDRESS: &str = "https://speech.example.test/v1";
const ORIGIN: &str = "https://speech.example.test";
const SECRET_PHRASE: &str = "open sesame";

#[derive(Default)]
struct FakeMicrophone {
    denied: Cell<bool>,
    /// How long the system takes to say whether the microphone may be used.
    access_delay: Cell<Duration>,
    broken: Cell<bool>,
    open: Rc<Cell<usize>>,
    opened: Cell<usize>,
    sound: RefCell<Option<mpsc::UnboundedSender<Result<Vec<f32>, String>>>>,
}

struct OpenGuard(Rc<Cell<usize>>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl FakeMicrophone {
    fn hear(&self, chunk: Result<Vec<f32>, String>) {
        let sender = self.sound.borrow();
        let sender = sender.as_ref().expect("the microphone was opened");
        sender
            .unbounded_send(chunk)
            .expect("something is listening");
    }
}

impl Microphone for FakeMicrophone {
    fn request_access(&self, cx: &mut App) -> Task<Access> {
        let access = if self.denied.get() {
            Access::Denied {
                settings: Some("x-test:microphone"),
            }
        } else {
            Access::Granted
        };
        let delay = self.access_delay.get();
        if delay.is_zero() {
            return Task::ready(access);
        }
        let timer = cx.background_executor().timer(delay);
        cx.background_executor().spawn(async move {
            timer.await;
            access
        })
    }

    fn open(&self, _: Option<&str>, _: &mut App) -> Result<Capture> {
        if self.broken.get() {
            return Err(anyhow!("no device"));
        }
        let (sender, audio) = mpsc::unbounded();
        *self.sound.borrow_mut() = Some(sender);
        self.open.set(self.open.get() + 1);
        self.opened.set(self.opened.get() + 1);
        Ok(Capture {
            sample_rate: 16_000,
            audio,
            guard: Box::new(OpenGuard(self.open.clone())),
        })
    }
}

#[derive(Default)]
struct Run {
    events: Option<mpsc::UnboundedSender<RecognitionEvent>>,
    samples: usize,
    ended: bool,
    dropped: bool,
}

#[derive(Default)]
struct FakeSpeech {
    sends_sound_to_apple: Cell<bool>,
    denied: Cell<bool>,
    runs: Rc<RefCell<Vec<Run>>>,
}

struct FakeRecognizer(Rc<RefCell<Vec<Run>>>);

struct FakeRun {
    runs: Rc<RefCell<Vec<Run>>>,
    index: usize,
}

impl SystemSpeech for FakeSpeech {
    fn on_device(&self, _: Option<&str>) -> Result<bool, Notice> {
        Ok(!self.sends_sound_to_apple.get())
    }

    fn request_access(&self, _: &mut App) -> Task<Access> {
        Task::ready(if self.denied.get() {
            Access::Denied { settings: None }
        } else {
            Access::Granted
        })
    }

    fn recognizer(&self, _: Option<&str>, _: bool) -> Result<Rc<dyn Recognizer>, Notice> {
        Ok(Rc::new(FakeRecognizer(self.runs.clone())))
    }
}

impl Recognizer for FakeRecognizer {
    fn begin(
        &self,
        events: mpsc::UnboundedSender<RecognitionEvent>,
    ) -> Result<Box<dyn RecognitionRun>, Notice> {
        let mut runs = self.0.borrow_mut();
        runs.push(Run {
            events: Some(events),
            ..Run::default()
        });
        Ok(Box::new(FakeRun {
            runs: self.0.clone(),
            index: runs.len() - 1,
        }))
    }
}

impl RecognitionRun for FakeRun {
    fn append(&mut self, audio: &[f32], _: u32) {
        self.runs.borrow_mut()[self.index].samples += audio.len();
    }

    fn end(&mut self) {
        self.runs.borrow_mut()[self.index].ended = true;
    }
}

impl Drop for FakeRun {
    fn drop(&mut self) {
        self.runs.borrow_mut()[self.index].dropped = true;
    }
}

impl FakeSpeech {
    fn send(&self, event: RecognitionEvent) {
        let runs = self.runs.borrow();
        let events = runs.last().and_then(|run| run.events.as_ref());
        events
            .expect("a recognition task was started")
            .unbounded_send(event)
            .expect("the task is listened to");
    }

    fn says(&self, text: &str, is_final: bool) {
        self.send(RecognitionEvent::Text {
            text: text.to_string(),
            utterance_ended: false,
            is_final,
        });
    }
}

#[derive(Default)]
struct FakeConsent(RefCell<HashSet<String>>);

impl ConsentStore for FakeConsent {
    fn is_given(&self, destination: &str, _: &App) -> bool {
        self.0.borrow().contains(destination)
    }

    fn give(&self, destination: String, _: &mut App) -> Task<()> {
        self.0.borrow_mut().insert(destination);
        Task::ready(())
    }
}

struct Sent {
    url: String,
    authorization: String,
    follows_redirects: bool,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct Server {
    answers: Arc<Mutex<Vec<(u16, String)>>>,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Server {
    fn answer(&self, status: u16, body: &str) {
        self.answers
            .lock()
            .expect("not poisoned")
            .push((status, body.to_string()));
    }

    fn sent(&self) -> std::sync::MutexGuard<'_, Vec<Sent>> {
        self.sent.lock().expect("not poisoned")
    }

    fn client(&self) -> Arc<dyn HttpClient> {
        let server = self.clone();
        FakeHttpClient::create(move |request| {
            let server = server.clone();
            async move {
                let url = request.uri().to_string();
                let authorization = request
                    .headers()
                    .get("Authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let follows_redirects = !matches!(
                    request.extensions().get::<RedirectPolicy>(),
                    Some(RedirectPolicy::NoFollow)
                );
                let mut body = Vec::new();
                request.into_body().read_to_end(&mut body).await?;
                server.sent().push(Sent {
                    url,
                    authorization,
                    follows_redirects,
                    body,
                });
                let (status, body) = server
                    .answers
                    .lock()
                    .expect("not poisoned")
                    .pop()
                    .ok_or_else(|| anyhow!("no answer scripted"))?;
                Ok(Response::builder()
                    .status(status)
                    .body(AsyncBody::from(body))?)
            }
        })
    }
}

/// Every notice shown, for the tests to read.
#[derive(Default)]
pub(crate) struct Shown(Vec<Notice>);

impl Global for Shown {}

pub(crate) fn record(notice: &Notice, cx: &mut App) {
    cx.default_global::<Shown>().0.push(notice.clone());
}

/// Keeps every log line, to check that nothing said or secret reaches one.
struct Logged(Mutex<Vec<String>>);

static LOGGED: Logged = Logged(Mutex::new(Vec::new()));

impl log::Log for Logged {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if let Ok(mut lines) = self.0.lock() {
            lines.push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn capture_logs() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        if log::set_logger(&LOGGED).is_ok() {
            log::set_max_level(log::LevelFilter::Trace);
        }
    });
}

struct Harness {
    cx: VisualTestContext,
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    editor: Entity<Editor>,
    dictation: Entity<Dictation>,
    microphone: Rc<FakeMicrophone>,
    speech: Rc<FakeSpeech>,
    keychain: Arc<Keychain>,
    server: Server,
}

impl Harness {
    async fn new(cx: &mut TestAppContext) -> Self {
        capture_logs();
        let microphone = Rc::new(FakeMicrophone::default());
        let speech = Rc::new(FakeSpeech::default());
        let keychain = Arc::new(Keychain::default());
        let server = Server::default();
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            workspace::init(app_state.clone(), cx);
            crate::init(cx);
            cx.set_global(DictationEnvironment {
                microphone: microphone.clone(),
                speech: Some(speech.clone()),
                consent: Rc::new(FakeConsent::default()),
                system_language: Some("vi-VN".to_string()),
            });
            cx.set_global(ZodeCredentialsProvider(keychain.clone()));
            cx.set_http_client(server.client());
            cx.bind_keys([
                KeyBinding::new(SHORTCUT, Toggle, Some("Workspace")),
                KeyBinding::new("escape", editor::actions::Cancel, Some("Editor")),
            ]);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let editor = cx.new_window_entity(|window, cx| Editor::multi_line(window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        let dictation = cx.update(|_, cx| Dictation::try_global(cx).expect("initialized"));
        Self {
            cx: cx.clone(),
            workspace,
            project,
            editor,
            dictation,
            microphone,
            speech,
            keychain,
            server,
        }
    }

    fn use_service(&mut self, address: &str) {
        let address = address.to_string();
        self.cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let dictation = content.dictation.get_or_insert_default();
                    dictation.engine = Some(DictationEngineContent::Service);
                    dictation.service_address = Some(address);
                });
            });
        });
    }

    fn save_key(&mut self, origin: &str) {
        self.keychain.0.lock().insert(
            KEY_URL.to_string(),
            (origin.to_string(), KEY.as_bytes().to_vec()),
        );
    }

    fn press(&mut self) {
        self.cx.simulate_keystrokes(SHORTCUT);
        self.cx.run_until_parked();
    }

    fn release(&mut self) {
        self.cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(SHORTCUT).expect("a keystroke"),
        });
        self.cx.run_until_parked();
    }

    fn tap(&mut self) {
        self.press();
        self.release();
    }

    /// Taps the shortcut and agrees to what it asks the first time.
    fn start(&mut self) {
        self.tap();
        if self.cx.has_pending_prompt() {
            self.cx.simulate_prompt_answer("Continue");
            self.cx.run_until_parked();
        }
        assert_eq!(self.status(), Status::Listening, "{:?}", self.notices());
    }

    fn pass(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    fn status(&mut self) -> Status {
        self.dictation
            .read_with(&mut self.cx, |dictation, _| dictation.status())
    }

    fn text(&mut self) -> String {
        self.editor
            .read_with(&mut self.cx, |editor, cx| editor.text(cx))
    }

    fn notices(&mut self) -> Vec<String> {
        self.cx.update(|_, cx| {
            cx.try_global::<Shown>()
                .map(|shown| {
                    shown
                        .0
                        .iter()
                        .map(|notice| notice.message.to_string())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn remedies(&mut self) -> Vec<Option<Remedy>> {
        self.cx.update(|_, cx| {
            cx.try_global::<Shown>()
                .map(|shown| shown.0.iter().map(|notice| notice.remedy).collect())
                .unwrap_or_default()
        })
    }

    fn says(&mut self, text: &str, is_final: bool) {
        self.speech.says(text, is_final);
        self.cx.run_until_parked();
    }

    fn open_microphones(&self) -> usize {
        self.microphone.open.get()
    }
}

#[gpui::test]
async fn what_is_said_is_written_at_the_cursor_on_one_line(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    assert_eq!(harness.open_microphones(), 1);
    harness.microphone.hear(Ok(vec![0.5; 160]));
    harness.cx.run_until_parked();
    assert_eq!(harness.speech.runs.borrow()[0].samples, 160);
    harness.says("hello\nworld", false);
    assert_eq!(harness.text(), "", "nothing is written while listening");

    harness.tap();
    assert_eq!(harness.open_microphones(), 0, "closed as soon as asked");
    assert!(harness.speech.runs.borrow()[0].ended);
    assert_eq!(harness.status(), Status::Transcribing);

    harness.says("hello\nworld.\n", true);
    assert_eq!(harness.text(), "hello world.");
    assert_eq!(harness.status(), Status::Idle);
    assert!(harness.notices().is_empty(), "{:?}", harness.notices());
}

#[gpui::test]
async fn a_terminal_gets_no_enter_and_no_control_characters(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    let project = harness.project.downgrade();
    let terminal = harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let terminal = cx.new(|cx| {
                TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .expect("a display-only terminal needs no process")
                .subscribe(cx)
            });
            let view = cx.new(|cx| {
                TerminalView::new(
                    terminal.clone(),
                    workspace.weak_handle(),
                    None,
                    project,
                    window,
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            window.focus(&view.focus_handle(cx), cx);
            terminal
        });
    harness.cx.run_until_parked();
    harness.start();
    terminal.update(&mut harness.cx, |terminal, _| terminal.take_input_log());

    harness.says("rm -rf build\r\n\u{1b}[201~\u{3}yes\t\n", false);
    harness.tap();
    harness.says("rm -rf build\r\n\u{1b}[201~\u{3}yes\t\n", true);

    let input = terminal.update(&mut harness.cx, |terminal, _| terminal.take_input_log());
    assert_eq!(input, vec![b"rm -rf build [201~ yes".to_vec()]);

    // A program that asked for every key in the Kitty encoding is typed to
    // just the same.
    terminal.update_in(&mut harness.cx, |terminal, window, cx| {
        terminal.write_output(b"\x1b[>31u", cx);
        terminal.sync(window, cx);
        terminal.take_input_log();
    });
    harness.cx.run_until_parked();
    harness.start();
    terminal.update(&mut harness.cx, |terminal, _| terminal.take_input_log());
    harness.tap();
    terminal.update(&mut harness.cx, |terminal, _| terminal.take_input_log());
    harness.says("ls\n", true);
    let input = terminal.update(&mut harness.cx, |terminal, _| terminal.take_input_log());
    assert_eq!(input, vec![b"ls".to_vec()]);
}

#[gpui::test]
async fn clicking_the_status_item_stops_and_leaves_the_focus_in_the_field(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let indicator = cx.new(DictationIndicator::new);
            workspace.status_bar().update(cx, |status_bar, cx| {
                status_bar.add_left_item(indicator, window, cx);
            });
        });
    harness.cx.run_until_parked();
    assert!(harness.cx.debug_bounds("dictation-status").is_none());

    harness.start();
    harness.says("clicked", false);
    let item = harness
        .cx
        .debug_bounds("dictation-status")
        .expect("the status bar shows that dictation listens");
    harness.cx.simulate_click(item.center(), Modifiers::none());
    harness.cx.run_until_parked();
    assert_eq!(harness.open_microphones(), 0);
    harness.says("clicked", true);
    assert_eq!(harness.text(), "clicked");
    assert!(harness.cx.debug_bounds("dictation-status").is_none());
}

#[gpui::test]
async fn a_hidden_status_bar_is_made_up_for_by_a_notification(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.status_bar.get_or_insert_default().show = Some(false);
            });
        });
    });
    harness.start();
    let notifications = |harness: &mut Harness| {
        harness
            .workspace
            .read_with(&mut harness.cx, |workspace, _| {
                workspace.notification_ids().len()
            })
    };
    assert_eq!(notifications(&mut harness), 1);
    harness.cx.simulate_keystrokes("escape");
    harness.cx.run_until_parked();
    assert_eq!(notifications(&mut harness), 0);
}

#[gpui::test]
async fn nothing_happens_until_the_user_agrees_and_they_are_asked_once(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.tap();
    assert!(harness.cx.has_pending_prompt());
    assert_eq!(harness.microphone.opened.get(), 0);
    harness.cx.simulate_prompt_answer("Cancel");
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.microphone.opened.get(), 0);

    harness.start();
    harness.cx.simulate_keystrokes("escape");
    harness.cx.run_until_parked();
    harness.tap();
    assert!(!harness.cx.has_pending_prompt(), "asked only once");
    assert_eq!(harness.status(), Status::Listening);
    harness.cx.simulate_keystrokes("escape");

    // Sound that would now leave the machine is asked about again.
    harness.speech.sends_sound_to_apple.set(true);
    harness.tap();
    let (_, detail) = harness.cx.pending_prompt().expect("a question");
    assert!(detail.contains("sent to Apple"), "{detail}");
}

#[gpui::test]
async fn letting_go_before_listening_began_never_opens_the_microphone(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.cx.simulate_keystrokes("escape");
    harness.cx.run_until_parked();
    let opened = harness.microphone.opened.get();

    harness.microphone.access_delay.set(Duration::from_secs(3));
    harness.press();
    harness.pass(Duration::from_secs(1));
    assert_eq!(harness.status(), Status::Starting);
    harness.release();
    assert_eq!(harness.status(), Status::Idle);
    harness.pass(Duration::from_secs(10));
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.microphone.opened.get(), opened);

    // A tap is not a hold: it goes on listening however long that takes.
    harness.tap();
    harness.pass(Duration::from_secs(10));
    assert_eq!(harness.status(), Status::Listening);
}

#[gpui::test]
async fn letting_go_to_answer_the_question_keeps_the_answer_and_not_the_microphone(
    cx: &mut TestAppContext,
) {
    let mut harness = Harness::new(cx).await;
    harness.press();
    assert!(harness.cx.has_pending_prompt());
    harness.pass(Duration::from_secs(1));
    harness.release();
    harness.cx.simulate_prompt_answer("Continue");
    harness.pass(Duration::from_secs(1));
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.microphone.opened.get(), 0);

    harness.press();
    assert!(!harness.cx.has_pending_prompt(), "the answer was kept");
    assert_eq!(harness.status(), Status::Listening);
    harness.pass(Duration::from_secs(1));
    harness.release();
    assert_eq!(harness.open_microphones(), 0);
}

#[gpui::test]
async fn escape_drops_what_was_said(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says(SECRET_PHRASE, false);
    harness.cx.simulate_keystrokes("escape");
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.open_microphones(), 0);
    assert!(harness.speech.runs.borrow()[0].dropped);
    assert_eq!(harness.text(), "");

    // Also while the last words are still awaited.
    harness.start();
    harness.says(SECRET_PHRASE, false);
    harness.tap();
    harness.cx.simulate_keystrokes("escape");
    harness.pass(Duration::from_secs(30));
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.text(), "");
}

#[gpui::test]
async fn listening_ends_after_five_minutes(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says("still here", false);
    harness.pass(TIME_LIMIT - Duration::from_secs(1));
    assert_eq!(harness.status(), Status::Listening);
    harness.pass(Duration::from_secs(1));
    assert_eq!(harness.open_microphones(), 0);
    // No last result comes: what was heard is written.
    harness.pass(Duration::from_secs(10));
    assert_eq!(harness.text(), "still here");
}

#[gpui::test]
async fn listening_ends_when_the_window_loses_focus(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.cx.update(|window, _| window.activate_window());
    harness.cx.run_until_parked();
    harness.start();
    harness.says("before leaving", false);
    harness.cx.deactivate_window();
    harness.cx.run_until_parked();
    assert_eq!(harness.open_microphones(), 0);
    harness.says("before leaving", true);
    assert_eq!(harness.text(), "before leaving");
}

#[gpui::test]
async fn text_never_goes_to_a_field_that_took_the_focus_later(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says(SECRET_PHRASE, false);
    let other = harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let other = cx.new(|cx| Editor::multi_line(window, cx));
            workspace.add_item_to_active_pane(Box::new(other.clone()), None, true, window, cx);
            window.focus(&other.focus_handle(cx), cx);
            other
        });
    harness.cx.run_until_parked();
    harness.tap();
    harness.says(SECRET_PHRASE, true);
    assert_eq!(harness.text(), "");
    assert_eq!(
        other.read_with(&mut harness.cx, |editor, cx| editor.text(cx)),
        ""
    );
    assert!(harness.notices()[0].contains("focus moved"));
}

#[gpui::test]
async fn a_refused_microphone_is_told_with_the_way_to_the_settings(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.microphone.denied.set(true);
    harness.tap();
    harness.cx.simulate_prompt_answer("Continue");
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.microphone.opened.get(), 0);
    assert!(harness.notices()[0].contains("not allowed to use the microphone"));
    assert_eq!(
        harness.remedies(),
        vec![Some(Remedy::SystemSettings("x-test:microphone"))]
    );

    harness.microphone.denied.set(false);
    harness.speech.denied.set(true);
    harness.tap();
    assert_eq!(harness.microphone.opened.get(), 0);
    assert!(harness.notices()[1].contains("not allowed to recognize speech"));
}

#[gpui::test]
async fn a_microphone_that_does_not_open_is_told(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.microphone.broken.set(true);
    harness.tap();
    harness.cx.simulate_prompt_answer("Continue");
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Idle);
    assert!(harness.notices()[0].contains("no device"));
}

#[gpui::test]
async fn a_failing_engine_keeps_what_was_heard(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says("half a sentence", false);
    harness.speech.send(RecognitionEvent::Error {
        message: "the service went away".to_string(),
        no_speech: false,
    });
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.open_microphones(), 0);
    assert_eq!(harness.text(), "half a sentence");
    let notices = harness.notices();
    assert!(notices[0].contains("the service went away"), "{notices:?}");
    assert!(notices[0].contains("has been written"), "{notices:?}");
}

#[gpui::test]
async fn a_failing_microphone_keeps_what_was_heard(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says("unplugged", false);
    harness.microphone.hear(Err("device removed".to_string()));
    harness.cx.run_until_parked();
    assert_eq!(harness.open_microphones(), 0);
    harness.says("unplugged", true);
    assert_eq!(harness.text(), "unplugged");
    assert!(harness.notices()[0].contains("device removed"));
}

#[gpui::test]
async fn a_task_that_reaches_its_limit_goes_on_in_another(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.says("first part", true);
    assert_eq!(harness.speech.runs.borrow().len(), 2);
    harness.says("second part", false);
    harness.tap();
    harness.says("second part.", true);
    assert_eq!(harness.text(), "first part second part.");
}

#[gpui::test]
async fn silence_does_not_restart_the_recognizer_for_ever(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    for _ in 0..7 {
        harness.speech.send(RecognitionEvent::Error {
            message: "no speech".to_string(),
            no_speech: true,
        });
        harness.cx.run_until_parked();
    }
    assert_eq!(harness.status(), Status::Idle);
    assert_eq!(harness.speech.runs.borrow().len(), 7);
    assert_eq!(harness.open_microphones(), 0);
}

#[gpui::test]
async fn holding_the_shortcut_listens_only_while_it_is_down(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.cx.simulate_keystrokes("escape");
    harness.cx.run_until_parked();

    harness.press();
    // The key repeats while it is held.
    for _ in 0..3 {
        harness.pass(Duration::from_millis(300));
        harness.press();
        assert_eq!(harness.status(), Status::Listening);
    }
    harness.release();
    assert_eq!(harness.status(), Status::Transcribing);
    assert_eq!(harness.open_microphones(), 0);
}

#[gpui::test]
async fn a_tap_listens_until_the_next_tap(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.pass(Duration::from_secs(20));
    assert_eq!(harness.status(), Status::Listening);
    harness.tap();
    assert_eq!(harness.status(), Status::Transcribing);
}

#[gpui::test]
async fn letting_go_of_a_modifier_ends_a_held_shortcut(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.start();
    harness.cx.simulate_keystrokes("escape");
    harness.press();
    harness.pass(Duration::from_secs(1));
    harness.cx.simulate_event(ModifiersChangedEvent {
        modifiers: Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        },
        capslock: Default::default(),
    });
    harness.cx.run_until_parked();
    assert_eq!(harness.status(), Status::Transcribing);
}

#[gpui::test]
async fn nothing_is_sent_before_the_service_is_set_up(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service("");
    harness.tap();
    assert!(harness.notices()[0].contains("not set up"));

    harness.use_service("http://speech.example.test/v1");
    harness.tap();
    assert!(harness.notices()[1].contains("https://"));

    harness.use_service(ADDRESS);
    harness.tap();
    assert!(harness.notices()[2].contains("API key"));
    assert_eq!(harness.remedies()[2], Some(Remedy::ApiKey));

    assert!(!harness.cx.has_pending_prompt());
    assert_eq!(harness.microphone.opened.get(), 0);
    assert!(harness.server.sent().is_empty());
}

#[gpui::test]
async fn the_service_gets_the_sound_once_and_its_words_are_written(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service(ADDRESS);
    harness.save_key(ORIGIN);
    harness.tap();
    let (_, detail) = harness.cx.pending_prompt().expect("a question");
    assert!(detail.contains(ORIGIN), "{detail}");
    harness.cx.simulate_prompt_answer("Continue");
    harness.cx.run_until_parked();
    harness.microphone.hear(Ok(vec![0.5; 1600]));
    harness.cx.run_until_parked();
    assert!(harness.server.sent().is_empty(), "sent when listening ends");

    harness.server.answer(200, r#"{"text":"ls -la\n"}"#);
    harness.tap();
    assert_eq!(harness.text(), "ls -la");
    assert_eq!(harness.status(), Status::Idle);

    let sent = harness.server.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, format!("{ADDRESS}/audio/transcriptions"));
    assert_eq!(sent[0].authorization, format!("Bearer {KEY}"));
    assert!(!sent[0].follows_redirects);
    let body = String::from_utf8_lossy(&sent[0].body);
    assert!(
        body.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"),
        "{body}"
    );
    assert!(body.contains("name=\"language\"\r\n\r\nvi\r\n"), "{body}");
    assert!(body.contains("RIFF"));
    // The header of the sound, and its 1600 samples of two bytes.
    assert!(sent[0].body.len() > 3200);
}

#[gpui::test]
async fn a_key_saved_for_another_address_is_not_sent(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service(ADDRESS);
    harness.save_key("https://elsewhere.example.test");
    harness.tap();
    let notices = harness.notices();
    assert!(notices[0].contains("elsewhere.example.test"), "{notices:?}");
    assert!(!notices[0].contains(KEY));
    assert!(harness.server.sent().is_empty());
    assert_eq!(harness.microphone.opened.get(), 0);
}

#[gpui::test]
async fn a_server_on_this_machine_needs_no_key_and_gets_no_other_ones(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service("http://localhost:8080/v1");
    harness.save_key(ORIGIN);
    harness.start();
    harness.microphone.hear(Ok(vec![0.5; 160]));
    harness.cx.run_until_parked();
    harness.server.answer(200, r#"{"text":"local"}"#);
    harness.tap();
    assert_eq!(harness.text(), "local");
    assert_eq!(harness.server.sent()[0].authorization, "");
}

#[gpui::test]
async fn silence_is_not_sent(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service(ADDRESS);
    harness.save_key(ORIGIN);
    harness.start();
    harness.microphone.hear(Ok(vec![0.0; 1600]));
    harness.cx.run_until_parked();
    harness.tap();
    assert!(harness.server.sent().is_empty());
    assert_eq!(harness.notices(), vec!["Nothing was heard.".to_string()]);
}

#[gpui::test]
async fn what_a_service_says_on_failure_never_shows_the_key(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service(ADDRESS);
    harness.save_key(ORIGIN);
    let failures = [
        (500, format!(r#"{{"error":{{"message":"bad key {KEY}"}}}}"#)),
        (401, format!("{KEY} is not valid")),
        (302, String::new()),
        (200, "not json".to_string()),
    ];
    for (status, body) in failures {
        harness.start();
        harness.microphone.hear(Ok(vec![0.5; 160]));
        harness.cx.run_until_parked();
        harness.server.answer(status, &body);
        harness.tap();
        assert_eq!(harness.status(), Status::Idle);
    }
    let notices = harness.notices();
    assert_eq!(notices.len(), 4, "{notices:?}");
    assert!(
        notices.iter().all(|notice| !notice.contains(KEY)),
        "{notices:?}"
    );
    assert!(
        notices[0].contains("answered 500: bad key …"),
        "{notices:?}"
    );
    assert!(notices[1].contains("refused the API key"), "{notices:?}");
    assert!(notices[2].contains("redirect"), "{notices:?}");
    assert_eq!(harness.text(), "");
}

#[gpui::test]
async fn neither_words_nor_key_reach_the_log(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    log::info!("logs are being kept");
    harness.start();
    harness.says(SECRET_PHRASE, false);
    harness.tap();
    harness.says(SECRET_PHRASE, true);
    assert_eq!(harness.text(), SECRET_PHRASE);

    harness.use_service(ADDRESS);
    harness.save_key(ORIGIN);
    harness.start();
    harness.microphone.hear(Ok(vec![0.5; 160]));
    harness.cx.run_until_parked();
    harness
        .server
        .answer(200, &format!(r#"{{"text":"{SECRET_PHRASE}"}}"#));
    harness.tap();

    let lines = LOGGED.0.lock().expect("not poisoned");
    assert!(lines.iter().any(|line| line == "logs are being kept"));
    let leaked = lines
        .iter()
        .filter(|line| line.contains(SECRET_PHRASE) || line.contains(KEY))
        .collect::<Vec<_>>();
    assert!(leaked.is_empty(), "{leaked:?}");
}

#[gpui::test]
async fn the_key_is_saved_for_the_address_in_the_settings(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    harness.use_service(ADDRESS);
    harness
        .cx
        .update(|window, cx| window.dispatch_action(Box::new(SetApiKey), cx));
    harness.cx.run_until_parked();
    let modal = harness
        .workspace
        .read_with(&mut harness.cx, |workspace, cx| {
            workspace
                .active_modal::<ApiKeyModal>(cx)
                .expect("the dialog opened")
        });
    modal.update_in(&mut harness.cx, |modal, window, cx| {
        modal.set_key(&format!(" {KEY}\n"), window, cx);
        modal.save(window, cx);
    });
    harness.cx.run_until_parked();
    assert_eq!(
        harness.keychain.0.lock().get(KEY_URL),
        Some(&(ORIGIN.to_string(), KEY.as_bytes().to_vec()))
    );
    modal.read_with(&mut harness.cx, |modal, cx| {
        assert_eq!(modal.key_text(cx), "");
        assert!(modal.status().contains("saved"), "{}", modal.status());
    });
    modal.update_in(&mut harness.cx, |modal, _, cx| modal.remove(cx));
    harness.cx.run_until_parked();
    assert!(harness.keychain.0.lock().is_empty());
}

/// The settings page opens the dialog by this name.
#[gpui::test]
fn the_key_dialog_is_an_action_by_name(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(cx.build_action("dictation::SetApiKey", None).is_ok());
    });
}
