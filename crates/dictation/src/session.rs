//! One dictation at a time, from the shortcut to the text in the field.

use std::any::Any;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    AnyWindowHandle, App, AsyncWindowContext, Context, FocusHandle, Keystroke, Modifiers,
    PromptLevel, Subscription, Task, WeakEntity, Window,
};
use i18n::{t, tr};
use issue_trackers::{TrackerError, read_secret_at};
use settings::{DictationEngineContent, Settings as _};
use util::ResultExt as _;
use workspace::Workspace;

use crate::engine::{Access, Notice, Remedy, Transcription, TranscriptionEvent};
use crate::microphone::Capture;
use crate::notices::{self, show};
use crate::service::{ServiceRequest, ServiceTranscription, is_local, service_address};
use crate::system_speech::{Recognizer, SystemTranscription};
use crate::text::sanitize;
use crate::{DictationEnvironment, DictationSettings, KEY_URL};

pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(5 * 60);
/// A shortcut held at least this long stops listening when it is let go.
const HOLD_TO_TALK: Duration = Duration::from_millis(600);
/// The longest wait between two repeats of a held key.
const REPEAT_GAP: Duration = Duration::from_secs(2);
/// How long after a key press an action still counts as made by it.
const TRIGGER_WINDOW: Duration = Duration::from_millis(100);
/// How long a window may take to be the active one again after a question of
/// the system's.
const ACTIVATION_GRACE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Starting,
    Listening,
    Transcribing,
}

/// The field that had the focus when dictation started: the only place its
/// text may go.
#[derive(Clone)]
struct Target {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
}

struct Session {
    id: u64,
    target: Target,
    heard: String,
    phase: Phase,
    _subscriptions: Vec<Subscription>,
}

enum Phase {
    Preparing {
        _prepare: Task<()>,
    },
    Listening {
        /// `None` once the microphone is closed and the last of its sound is
        /// being taken in.
        microphone: Option<Box<dyn Any>>,
        stop: Option<oneshot::Sender<()>>,
        transcription: Option<Box<dyn Transcription>>,
        _audio: Task<()>,
        _events: Task<()>,
        _limit: Task<()>,
    },
    Transcribing {
        _finish: Task<()>,
    },
}

/// A shortcut that has been pressed and not yet let go.
struct Press {
    keystroke: Keystroke,
    since: Instant,
    seen: Instant,
    /// The dictation this press started.
    started: Option<u64>,
}

enum Plan {
    System(Rc<dyn Recognizer>),
    Service(ServiceRequest),
}

enum Stop {
    Quietly,
    Tell(Notice),
}

impl From<Notice> for Stop {
    fn from(notice: Notice) -> Self {
        Self::Tell(notice)
    }
}

/// Who turns the speech into text, as the user is asked to agree to it.
enum Destination {
    Device,
    Apple,
    Service(String),
}

impl Destination {
    fn key(&self) -> String {
        match self {
            Self::Device => "device".to_string(),
            Self::Apple => "apple".to_string(),
            Self::Service(origin) => format!("service:{origin}"),
        }
    }

    fn explanation(&self) -> String {
        let goes = match self {
            Self::Device => {
                t("Speech is turned into text on this Mac. No sound leaves it.").to_string()
            }
            Self::Apple => t(
                "macOS cannot recognize this language on this Mac, so the sound is sent to Apple.",
            )
            .to_string(),
            Self::Service(origin) => {
                tr!(
                    "When you stop, the sound is sent to {origin} with your API key.",
                    origin
                )
            }
        };
        tr!(
            "{goes} The microphone is open only while dictation listens, and the text is written where your cursor was.",
            goes
        )
    }
}

pub struct Dictation {
    session: Option<Session>,
    last_id: u64,
    press: Option<Press>,
    last_key: Option<(Keystroke, Instant)>,
    _keystrokes: Subscription,
}

impl Dictation {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        let keystrokes = cx.intercept_keystrokes(move |event, window, cx| {
            let swallow = this
                .update(cx, |this, cx| this.keystroke(&event.keystroke, window, cx))
                .unwrap_or(false);
            if swallow {
                cx.stop_propagation();
            }
        });
        Self {
            session: None,
            last_id: 0,
            press: None,
            last_key: None,
            _keystrokes: keystrokes,
        }
    }

    pub fn status(&self) -> Status {
        match self.session.as_ref().map(|session| &session.phase) {
            None => Status::Idle,
            Some(Phase::Preparing { .. }) => Status::Starting,
            Some(Phase::Listening {
                microphone: Some(_),
                ..
            }) => Status::Listening,
            Some(Phase::Listening { .. } | Phase::Transcribing { .. }) => Status::Transcribing,
        }
    }

    /// Whether the dictation going on belongs to `window`.
    pub(crate) fn is_in(&self, window: &Window) -> bool {
        self.session.as_ref().is_some_and(|session| {
            session.target.window.window_id() == window.window_handle().window_id()
        })
    }

    pub(crate) fn heard(&self) -> &str {
        self.session
            .as_ref()
            .map_or("", |session| session.heard.as_str())
    }

    /// Starts dictating into what has the focus, or stops if it is going on.
    pub(crate) fn toggle(
        &mut self,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        let trigger = self
            .last_key
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < TRIGGER_WINDOW)
            .map(|(keystroke, _)| keystroke.clone());
        // A held shortcut repeats, and a repeat is not a second press.
        if let (Some(trigger), Some(press)) = (&trigger, &mut self.press)
            && press.keystroke == *trigger
            && now.saturating_duration_since(press.seen) < REPEAT_GAP
        {
            press.seen = now;
            return;
        }
        self.press = trigger.map(|keystroke| Press {
            keystroke,
            since: now,
            seen: now,
            started: None,
        });
        match self.status() {
            Status::Idle => {
                self.start(workspace, window, cx);
                let started = self.session.as_ref().map(|session| session.id);
                if let Some(press) = &mut self.press {
                    press.started = started;
                }
            }
            Status::Starting => self.cancel(cx),
            Status::Listening => self.finish(cx),
            Status::Transcribing => {}
        }
    }

    fn keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The text being written arrives as a keystroke with no key.
        if keystroke.key.is_empty() {
            return false;
        }
        self.last_key = Some((keystroke.clone(), cx.background_executor().now()));
        let drops =
            keystroke.key == "escape" && !keystroke.modifiers.modified() && self.is_in(window);
        if drops {
            self.cancel(cx);
        }
        drops
    }

    pub(crate) fn key_released(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        self.last_key = None;
        if self
            .press
            .as_ref()
            .is_some_and(|press| press.keystroke.key == keystroke.key)
        {
            self.released(cx);
        }
    }

    /// macOS reports no release of a key while Command is down, so letting go
    /// of a modifier counts too.
    pub(crate) fn modifiers_changed(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let let_go = self.press.as_ref().is_some_and(|press| {
            let held = press.keystroke.modifiers;
            (held.control && !modifiers.control)
                || (held.alt && !modifiers.alt)
                || (held.shift && !modifiers.shift)
                || (held.platform && !modifiers.platform)
        });
        if let_go {
            self.released(cx);
        }
    }

    fn released(&mut self, cx: &mut Context<Self>) {
        let Some(press) = self.press.take() else {
            return;
        };
        let held = cx
            .background_executor()
            .now()
            .saturating_duration_since(press.since);
        if held < HOLD_TO_TALK || press.started != self.session.as_ref().map(|session| session.id) {
            return;
        }
        match self.status() {
            // Or the microphone would open with nobody holding the key.
            Status::Starting => self.cancel(cx),
            Status::Listening => self.finish(cx),
            Status::Idle | Status::Transcribing => {}
        }
    }

    fn start(
        &mut self,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(focus) = window.focused(cx) else {
            show(
                &workspace,
                Notice::new(t("Click into a text field, then dictate.")),
                cx,
            );
            return;
        };
        self.last_id += 1;
        let id = self.last_id;
        let target = Target {
            window: window.window_handle(),
            workspace,
            focus,
        };
        let prepare = cx.spawn_in(window, {
            let target = target.clone();
            async move |this, cx| {
                let prepared = prepare(&target, cx).await;
                this.update_in(cx, |this, window, cx| match prepared {
                    Ok(plan) => this.listen(id, plan, window, cx),
                    Err(stop) => {
                        if this.take_session(id, cx).is_some()
                            && let Stop::Tell(notice) = stop
                        {
                            show(&target.workspace, notice, cx);
                        }
                    }
                })
                .log_err();
            }
        });
        self.session = Some(Session {
            id,
            target,
            heard: String::new(),
            phase: Phase::Preparing { _prepare: prepare },
            _subscriptions: Vec::new(),
        });
        cx.notify();
    }

    fn listen(&mut self, id: u64, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .session
            .as_ref()
            .filter(|session| session.id == id)
            .map(|session| session.target.clone())
        else {
            return;
        };
        let (events, mut heard) = mpsc::unbounded();
        let opened = open(plan, events, cx);
        let (transcription, capture) = match opened {
            Ok(opened) => opened,
            Err(notice) => {
                self.take_session(id, cx);
                show(&target.workspace, notice, cx);
                return;
            }
        };
        let Capture {
            sample_rate,
            mut audio,
            guard,
        } = capture;

        let (stop, stopped) = oneshot::channel();
        let audio_task = cx.spawn(async move |this, cx| {
            let mut stopped = stopped.fuse();
            loop {
                let chunk = futures::select_biased! {
                    _ = stopped => break,
                    chunk = audio.next() => chunk,
                };
                let failure = match chunk {
                    Some(Ok(samples)) => {
                        this.update(cx, |this, _| this.push(id, &samples, sample_rate))
                            .log_err();
                        continue;
                    }
                    Some(Err(error)) => error,
                    None => t("it went away").to_string(),
                };
                this.update(cx, |this, cx| this.microphone_failed(id, &failure, cx))
                    .log_err();
                break;
            }
            // What the microphone had already delivered when it was closed.
            while let Ok(Ok(samples)) = audio.try_recv() {
                this.update(cx, |this, _| this.push(id, &samples, sample_rate))
                    .log_err();
            }
            this.update(cx, |this, cx| this.transcribe(id, cx))
                .log_err();
        });
        let events_task = cx.spawn(async move |this, cx| {
            while let Some(event) = heard.next().await {
                let ended = this
                    .update(cx, |this, cx| this.heard_event(id, event, cx))
                    .log_err()
                    .flatten();
                if let Some((target, text, failure)) = ended {
                    cx.update(|cx| deliver(&target, &text, Some(failure), cx));
                    break;
                }
            }
        });
        let timer = cx.background_executor().timer(TIME_LIMIT);
        let limit_task = cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| this.finish(cx)).log_err();
        });

        let mut subscriptions = vec![cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.is_in(window) {
                this.finish(cx);
            }
        })];
        if let Some(workspace) = target.workspace.upgrade() {
            subscriptions.push(cx.observe_release(&workspace, |this, _, cx| this.cancel(cx)));
        }
        if let Some(session) = &mut self.session {
            session.phase = Phase::Listening {
                microphone: Some(guard),
                stop: Some(stop),
                transcription: Some(transcription),
                _audio: audio_task,
                _events: events_task,
                _limit: limit_task,
            };
            session._subscriptions = subscriptions;
        }
        notices::show_listening(&target.workspace, cx);
        cx.notify();
    }

    fn push(&mut self, id: u64, samples: &[f32], sample_rate: u32) {
        if let Some(session) = &mut self.session
            && session.id == id
            && let Phase::Listening {
                transcription: Some(transcription),
                ..
            } = &mut session.phase
        {
            transcription.push(samples, sample_rate);
        }
    }

    fn microphone_failed(&mut self, id: u64, error: &str, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().filter(|session| session.id == id) else {
            return;
        };
        let notice = Notice::new(tr!("The microphone stopped: {error}", error));
        show(&session.target.workspace, notice, cx);
        self.finish(cx);
    }

    /// Takes in what the transcription says. When it can not go on, answers
    /// with what is left to write.
    fn heard_event(
        &mut self,
        id: u64,
        event: TranscriptionEvent,
        cx: &mut Context<Self>,
    ) -> Option<(Target, String, Notice)> {
        let session = self.session.as_mut().filter(|session| session.id == id)?;
        match event {
            TranscriptionEvent::Heard(heard) => {
                session.heard = heard;
                cx.notify();
                None
            }
            TranscriptionEvent::Failed(notice) => {
                let session = self.take_session(id, cx)?;
                Some((session.target, session.heard, notice))
            }
        }
    }

    /// Closes the microphone and writes what was said.
    pub(crate) fn finish(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        if let Phase::Listening {
            microphone, stop, ..
        } = &mut session.phase
            && let Some(microphone) = microphone.take()
        {
            drop(microphone);
            if let Some(stop) = stop.take()
                && stop.send(()).is_err()
            {
                log::debug!("the sound had already ended");
            }
            notices::hide_listening(&session.target.workspace, cx);
            cx.notify();
        }
    }

    fn transcribe(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(transcription) = self
            .session
            .as_mut()
            .filter(|session| session.id == id)
            .and_then(|session| match &mut session.phase {
                Phase::Listening {
                    transcription,
                    microphone,
                    ..
                } => {
                    microphone.take();
                    transcription.take()
                }
                _ => None,
            })
        else {
            return;
        };
        let finishing = transcription.finish(cx);
        let finish = cx.spawn(async move |this, cx| {
            let result = finishing.await;
            let concluded = this
                .update(cx, |this, cx| this.conclude(id, result, cx))
                .log_err()
                .flatten();
            // Writing reaches back into this entity, through the keystroke it
            // makes, so it happens outside the update.
            if let Some((target, text, failure)) = concluded {
                cx.update(|cx| deliver(&target, &text, failure, cx));
            }
        });
        if let Some(session) = &mut self.session {
            session.phase = Phase::Transcribing { _finish: finish };
        }
        cx.notify();
    }

    fn conclude(
        &mut self,
        id: u64,
        result: Result<String, Notice>,
        cx: &mut Context<Self>,
    ) -> Option<(Target, String, Option<Notice>)> {
        let session = self.take_session(id, cx)?;
        Some(match result {
            Ok(text) => (session.target, text, None),
            Err(notice) => (session.target, session.heard, Some(notice)),
        })
    }

    fn take_session(&mut self, id: u64, cx: &mut Context<Self>) -> Option<Session> {
        let session = self.session.take_if(|session| session.id == id)?;
        notices::hide_listening(&session.target.workspace, cx);
        cx.notify();
        Some(session)
    }

    /// Drops the dictation and everything said in it.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        let id = self.session.as_ref().map(|session| session.id);
        if let Some(id) = id {
            self.take_session(id, cx);
        }
    }
}

fn open(
    plan: Plan,
    events: mpsc::UnboundedSender<TranscriptionEvent>,
    cx: &mut App,
) -> Result<(Box<dyn Transcription>, Capture), Notice> {
    let transcription: Box<dyn Transcription> = match plan {
        Plan::System(recognizer) => Box::new(SystemTranscription::start(recognizer, events, cx)?),
        Plan::Service(request) => Box::new(ServiceTranscription::new(request, cx.http_client())),
    };
    let microphone = DictationEnvironment::global(cx).microphone.clone();
    let name = DictationSettings::get_global(cx).microphone.clone();
    let capture = microphone
        .open(name.as_deref(), cx)
        .map_err(|error| Notice {
            message: tr!(
                "Could not open the microphone: {error}",
                error = format!("{:#}", error)
            )
            .into(),
            remedy: notices::MICROPHONE_REMEDY,
        })?;
    Ok((transcription, capture))
}

/// Everything that has to be settled before the microphone may open.
async fn prepare(target: &Target, cx: &mut AsyncWindowContext) -> Result<Plan, Stop> {
    let (settings, speech, system_language) = cx
        .update(|_, cx| {
            let environment = DictationEnvironment::global(cx);
            (
                DictationSettings::get_global(cx).clone(),
                environment.speech.clone(),
                environment.system_language.clone(),
            )
        })
        .map_err(|_| Stop::Quietly)?;
    let use_system = match settings.engine {
        DictationEngineContent::Automatic => speech.is_some(),
        DictationEngineContent::System => true,
        DictationEngineContent::Service => false,
    };
    let plan = if use_system {
        let speech = speech.ok_or_else(|| {
            Notice::with(
                t("This system has no built-in speech recognition. Choose the service engine."),
                Remedy::DictationSettings,
            )
        })?;
        let language = settings.language.as_deref();
        let on_device = speech.on_device(language)?;
        let destination = if on_device {
            Destination::Device
        } else {
            Destination::Apple
        };
        ask_consent(destination, cx).await?;
        ask_microphone(cx).await?;
        let access = cx
            .update(|_, cx| speech.request_access(cx))
            .map_err(|_| Stop::Quietly)?
            .await;
        if let Access::Denied { settings } = access {
            Err(Notice {
                message: t("Zode is not allowed to recognize speech. Allow it in System Settings, or use the service engine.").into(),
                remedy: settings.map(Remedy::SystemSettings),
            })?;
        }
        Plan::System(speech.recognizer(language, on_device)?)
    } else {
        let address = service_address(&settings.service_address)?;
        let credentials = cx
            .update(|_, cx| zode_credentials_provider::global(cx))
            .map_err(|_| Stop::Quietly)?;
        let key = match read_secret_at(&*credentials, KEY_URL, &address, cx).await {
            Ok(key) => Some(key),
            // A server on this machine may need no key, and is never given one
            // saved for another address.
            Err(TrackerError::NoSecret | TrackerError::OtherOrigin { .. })
                if is_local(&address) =>
            {
                None
            }
            Err(error) => Err(notices::key_problem(error))?,
        };
        let request = ServiceRequest::new(
            &address,
            &settings.service_model,
            settings.language.as_deref().or(system_language.as_deref()),
            key,
        )?;
        ask_consent(Destination::Service(request.origin()), cx).await?;
        ask_microphone(cx).await?;
        Plan::Service(request)
    };

    let is_active = |cx: &mut AsyncWindowContext| {
        cx.update(|window, _| window.is_window_active())
            .map_err(|_| Stop::Quietly)
    };
    if !is_active(cx)? {
        cx.background_executor().timer(ACTIVATION_GRACE).await;
        if !is_active(cx)? {
            Err(Notice::new(t(
                "Dictation did not start, because the window lost focus. Press the shortcut again.",
            )))?;
        }
    }
    let focused = cx
        .update(|window, cx| window.focused(cx))
        .map_err(|_| Stop::Quietly)?;
    if focused.as_ref() != Some(&target.focus) {
        Err(Notice::new(t(
            "Dictation did not start, because the focus moved.",
        )))?;
    }
    Ok(plan)
}

/// Asks once per place the sound can go.
async fn ask_consent(destination: Destination, cx: &mut AsyncWindowContext) -> Result<(), Stop> {
    let key = destination.key();
    let consent = cx
        .update(|_, cx| DictationEnvironment::global(cx).consent.clone())
        .map_err(|_| Stop::Quietly)?;
    let given = cx
        .update(|_, cx| consent.is_given(&key, cx))
        .map_err(|_| Stop::Quietly)?;
    if given {
        return Ok(());
    }
    let explanation = destination.explanation();
    let answer = cx.prompt(
        PromptLevel::Info,
        t("Use dictation?"),
        Some(&explanation),
        &[
            gpui::PromptButton::new(t("Continue")),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
    );
    // On its own, since whoever holds the shortcut has to let go of it to
    // answer, which ends this dictation: the answer still counts for the next.
    let (agreed, has_agreed) = oneshot::channel();
    cx.spawn(async move |cx| {
        if answer.await == Ok(0)
            && let Ok(given) = cx.update(|_, cx| consent.give(key, cx))
        {
            given.await;
            // Nobody may be waiting any more.
            agreed.send(()).ok();
        }
    })
    .detach();
    has_agreed.await.map_err(|_| Stop::Quietly)
}

async fn ask_microphone(cx: &mut AsyncWindowContext) -> Result<(), Stop> {
    let access = cx
        .update(|_, cx| {
            let microphone = DictationEnvironment::global(cx).microphone.clone();
            microphone.request_access(cx)
        })
        .map_err(|_| Stop::Quietly)?
        .await;
    match access {
        Access::Granted => Ok(()),
        Access::Denied { settings } => Err(Stop::Tell(Notice {
            message: t("Zode is not allowed to use the microphone. Allow it in the system's privacy settings, then try again.").into(),
            remedy: settings.map(Remedy::SystemSettings),
        })),
    }
}

enum Written {
    Yes,
    Nothing,
    FocusMoved,
    NoField,
    WindowClosed,
}

/// Types `text` into the field that started the dictation, if it still has
/// the focus of its window.
fn write(target: &Target, text: &str, cx: &mut App) -> Written {
    let text = sanitize(text);
    if text.is_empty() {
        return Written::Nothing;
    }
    target
        .window
        .update(cx, |_, window, cx| {
            if window.focused(cx).as_ref() != Some(&target.focus) {
                return Written::FocusMoved;
            }
            // A keystroke with no key matches no binding, so nothing but the
            // focused input takes it, and it can not press Enter.
            let keystroke = Keystroke {
                key: String::new(),
                key_char: Some(text),
                modifiers: Modifiers::default(),
            };
            if window.dispatch_keystroke(keystroke, cx) {
                Written::Yes
            } else {
                Written::NoField
            }
        })
        .unwrap_or(Written::WindowClosed)
}

fn deliver(target: &Target, text: &str, failure: Option<Notice>, cx: &mut App) {
    let written = write(target, text, cx);
    let message = match (&written, failure) {
        (Written::WindowClosed, _) => return,
        (Written::Yes, Some(mut failure)) => {
            failure.message = tr!(
                "{message} What was heard before that has been written.",
                message = failure.message
            )
            .into();
            Some(failure)
        }
        (_, Some(failure)) => Some(failure),
        (Written::Yes, None) => None,
        (Written::Nothing, None) => Some(Notice::new(t("Nothing was heard."))),
        (Written::FocusMoved, None) => Some(Notice::new(t(
            "Nothing was written, because the focus moved to another field.",
        ))),
        (Written::NoField, None) => Some(Notice::new(t(
            "Nothing was written, because no text field takes input there.",
        ))),
    };
    if let Some(message) = message {
        show(&target.workspace, message, cx);
    }
}
