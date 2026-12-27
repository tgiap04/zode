//! The operating system's speech recognition, apart from the platform itself.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::{Either, select};
use gpui::{App, Task};

use crate::engine::{Access, Notice, Transcription, TranscriptionEvent};
use crate::text::Transcript;
use i18n::{t, tr};

/// How long the last words are waited for once the microphone is closed.
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
/// How many tasks in a row may end without a word before giving up.
const MAX_SILENT_RUNS: u32 = 6;

/// The speech recognition a system offers.
pub trait SystemSpeech {
    /// Whether `language` can be recognized without sound leaving the machine.
    /// `None` is the system's language.
    fn on_device(&self, language: Option<&str>) -> Result<bool, Notice>;

    fn request_access(&self, cx: &mut App) -> Task<Access>;

    fn recognizer(
        &self,
        language: Option<&str>,
        on_device: bool,
    ) -> Result<Rc<dyn Recognizer>, Notice>;
}

pub trait Recognizer {
    /// Starts one recognition task, which answers on `events`.
    fn begin(
        &self,
        events: mpsc::UnboundedSender<RecognitionEvent>,
    ) -> Result<Box<dyn RecognitionRun>, Notice>;
}

/// One recognition task. Dropping it cancels it.
pub trait RecognitionRun {
    fn append(&mut self, audio: &[f32], sample_rate: u32);
    /// No more sound follows.
    fn end(&mut self);
}

pub enum RecognitionEvent {
    Text {
        text: String,
        /// The speaker paused and this utterance will not change any more.
        utterance_ended: bool,
        /// The task's last result.
        is_final: bool,
    },
    Error {
        message: String,
        /// The task only gave up on hearing nothing.
        no_speech: bool,
    },
}

pub(crate) struct SystemTranscription {
    state: Rc<RefCell<State>>,
    _listen: Task<()>,
}

struct State {
    recognizer: Rc<dyn Recognizer>,
    run: Option<Box<dyn RecognitionRun>>,
    transcript: Transcript,
    events: mpsc::UnboundedSender<TranscriptionEvent>,
    finishing: Option<oneshot::Sender<Result<String, Notice>>>,
    silent_runs: u32,
}

impl SystemTranscription {
    pub fn start(
        recognizer: Rc<dyn Recognizer>,
        events: mpsc::UnboundedSender<TranscriptionEvent>,
        cx: &mut App,
    ) -> Result<Self, Notice> {
        let (sender, mut receiver) = mpsc::unbounded();
        let run = recognizer.begin(sender)?;
        let state = Rc::new(RefCell::new(State {
            recognizer,
            run: Some(run),
            transcript: Transcript::default(),
            events,
            finishing: None,
            silent_runs: 0,
        }));
        let listen = cx.spawn({
            let state = state.clone();
            async move |_| {
                while let Some(event) = receiver.next().await {
                    let next_run = state.borrow_mut().handle(event);
                    if let Some(next_run) = next_run {
                        receiver = next_run;
                    }
                }
            }
        });
        Ok(Self {
            state,
            _listen: listen,
        })
    }
}

impl State {
    /// Answers with where to listen next, when a new task was started.
    fn handle(
        &mut self,
        event: RecognitionEvent,
    ) -> Option<mpsc::UnboundedReceiver<RecognitionEvent>> {
        match event {
            RecognitionEvent::Text {
                text,
                utterance_ended,
                is_final,
            } => {
                if !text.trim().is_empty() {
                    self.silent_runs = 0;
                    let heard = self.transcript.hear(&text, utterance_ended || is_final);
                    self.tell(TranscriptionEvent::Heard(heard));
                }
                if !is_final {
                    return None;
                }
                if self.finishing.is_some() {
                    self.answer(Ok(self.transcript.full()));
                    return None;
                }
                // A task has a length limit of its own: listening goes on in
                // another.
                self.restart()
            }
            RecognitionEvent::Error { message, no_speech } => {
                let heard = self.transcript.full();
                if self.finishing.is_some() {
                    let outcome = if no_speech || !heard.is_empty() {
                        Ok(heard)
                    } else {
                        Err(failed(&message))
                    };
                    self.answer(outcome);
                    None
                } else if no_speech {
                    self.restart()
                } else {
                    self.run = None;
                    self.tell(TranscriptionEvent::Failed(failed(&message)));
                    None
                }
            }
        }
    }

    fn restart(&mut self) -> Option<mpsc::UnboundedReceiver<RecognitionEvent>> {
        self.run = None;
        self.transcript.settle();
        self.silent_runs += 1;
        if self.silent_runs > MAX_SILENT_RUNS {
            self.tell(TranscriptionEvent::Failed(Notice::new(t(
                "Speech recognition stopped hearing anything.",
            ))));
            return None;
        }
        let (sender, receiver) = mpsc::unbounded();
        match self.recognizer.begin(sender) {
            Ok(run) => {
                self.run = Some(run);
                Some(receiver)
            }
            Err(notice) => {
                self.tell(TranscriptionEvent::Failed(notice));
                None
            }
        }
    }

    fn tell(&self, event: TranscriptionEvent) {
        // The receiver is gone only when the session is over.
        if self.events.unbounded_send(event).is_err() {
            log::debug!("dictation ended before the recognizer did");
        }
    }

    fn answer(&mut self, outcome: Result<String, Notice>) {
        if let Some(finishing) = self.finishing.take()
            && finishing.send(outcome).is_err()
        {
            log::debug!("nothing is waiting for the last words any more");
        }
    }
}

fn failed(message: &str) -> Notice {
    Notice::new(tr!("Speech recognition failed: {message}", message))
}

impl Transcription for SystemTranscription {
    fn push(&mut self, audio: &[f32], sample_rate: u32) {
        if let Some(run) = &mut self.state.borrow_mut().run {
            run.append(audio, sample_rate);
        }
    }

    fn finish(self: Box<Self>, cx: &mut App) -> Task<Result<String, Notice>> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self.state.borrow_mut();
            match &mut state.run {
                Some(run) => {
                    run.end();
                    state.finishing = Some(sender);
                }
                None => return Task::ready(Ok(state.transcript.full())),
            }
        }
        let timer = cx.background_executor().timer(FINISH_TIMEOUT);
        cx.spawn(async move |_| {
            // Kept whole, since the task that takes in the results lives in it.
            let transcription = self;
            match select(receiver, timer).await {
                Either::Left((Ok(outcome), _)) => outcome,
                // No last result came: what was heard so far is what was said.
                Either::Left((Err(oneshot::Canceled), _)) | Either::Right(_) => {
                    Ok(transcription.state.borrow().transcript.full())
                }
            }
        })
    }
}
