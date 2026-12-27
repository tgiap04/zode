//! What the two ways of turning speech into text have in common.

use gpui::{App, SharedString, Task};

/// What a transcription says while it is listening.
pub enum TranscriptionEvent {
    /// Everything heard so far.
    Heard(String),
    /// It cannot go on. What was heard before still counts.
    Failed(Notice),
}

/// One stretch of speech being turned into text. Dropping it gives it up.
pub trait Transcription {
    /// Sound from the microphone, one channel.
    fn push(&mut self, audio: &[f32], sample_rate: u32);

    /// No more sound follows. Answers with all that was said.
    fn finish(self: Box<Self>, cx: &mut App) -> Task<Result<String, Notice>>;
}

/// Something to tell the user. It never carries a key or what was said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub message: SharedString,
    pub remedy: Option<Remedy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    /// The address of a page of the system's own settings.
    SystemSettings(&'static str),
    DictationSettings,
    ApiKey,
}

impl Notice {
    pub fn new(message: impl Into<SharedString>) -> Self {
        Self {
            message: message.into(),
            remedy: None,
        }
    }

    pub fn with(message: impl Into<SharedString>, remedy: Remedy) -> Self {
        Self {
            message: message.into(),
            remedy: Some(remedy),
        }
    }
}

/// Whether the system lets Zode use something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Granted,
    Denied { settings: Option<&'static str> },
}
