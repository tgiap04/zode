//! Speaking into whatever has the focus: an editor, an agent, a terminal or
//! any other text field. Enter is never pressed.
//!
//! Sound stays in memory and, like the text made of it, is never written to a
//! file or a log. The microphone is open only while dictation listens.

mod api_key_modal;
#[cfg(target_os = "macos")]
mod apple;
mod consent;
mod dictation_settings;
mod engine;
mod indicator;
mod microphone;
mod notices;
mod service;
mod session;
mod system_speech;
mod text;

#[cfg(test)]
mod dictation_tests;

use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, Global, InteractiveElement as _, actions};
use workspace::Workspace;

pub use api_key_modal::ApiKeyModal;
pub use consent::ConsentStore;
pub use dictation_settings::DictationSettings;
pub use engine::{Access, Notice, Remedy};
pub use indicator::DictationIndicator;
pub use microphone::{Capture, Chunk, Microphone};
pub use session::{Dictation, Status};
pub use system_speech::{RecognitionEvent, RecognitionRun, Recognizer, SystemSpeech};

actions!(
    dictation,
    [
        /// Starts or stops writing what you say into the focused field.
        Toggle,
        /// Saves the API key of the transcription service.
        SetApiKey,
    ]
);

/// The keychain entry of the transcription service's API key.
const KEY_URL: &str = "zode-dictation://service";

/// What dictation takes from the machine it runs on.
pub struct DictationEnvironment {
    pub microphone: Rc<dyn Microphone>,
    /// `None` where the system recognizes no speech.
    pub speech: Option<Rc<dyn SystemSpeech>>,
    pub consent: Rc<dyn ConsentStore>,
    pub system_language: Option<String>,
}

impl Global for DictationEnvironment {}

impl DictationEnvironment {
    pub(crate) fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// Nothing of the machine is touched until it is used.
    fn system() -> Self {
        Self {
            microphone: Rc::new(microphone::SystemMicrophone),
            #[cfg(target_os = "macos")]
            speech: Some(Rc::new(apple::AppleSpeech)),
            #[cfg(not(target_os = "macos"))]
            speech: None,
            consent: Rc::new(consent::StoredConsent),
            system_language: sys_locale::get_locale(),
        }
    }
}

struct GlobalDictation(Entity<Dictation>);

impl Global for GlobalDictation {}

impl Dictation {
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalDictation>()
            .map(|global| global.0.clone())
    }
}

/// Must run before the first workspace is made.
pub fn init(cx: &mut App) {
    cx.set_global(DictationEnvironment::system());
    let dictation = cx.new(Dictation::new);
    cx.set_global(GlobalDictation(dictation.clone()));
    cx.observe_new(move |workspace: &mut Workspace, _, _| {
        register(workspace, dictation.clone());
    })
    .detach();
}

fn register(workspace: &mut Workspace, dictation: Entity<Dictation>) {
    workspace.register_action({
        let dictation = dictation.clone();
        move |_, _: &Toggle, window, cx| {
            let dictation = dictation.clone();
            let workspace = cx.weak_entity();
            // Dictation shows toasts in the workspace, which is being updated.
            window.defer(cx, move |window, cx| {
                dictation.update(cx, |dictation, cx| dictation.toggle(workspace, window, cx));
            });
        }
    });
    workspace.register_action(|workspace, _: &SetApiKey, window, cx| {
        workspace.toggle_modal(window, cx, ApiKeyModal::new);
    });
    // Letting go of a held shortcut stops listening.
    workspace.register_action_renderer(move |div, _, _, _| {
        div.on_key_up({
            let dictation = dictation.clone();
            move |event, _, cx| {
                dictation.update(cx, |dictation, cx| {
                    dictation.key_released(&event.keystroke, cx)
                });
            }
        })
        .on_modifiers_changed({
            let dictation = dictation.clone();
            move |event, _, cx| {
                dictation.update(cx, |dictation, cx| {
                    dictation.modifiers_changed(event.modifiers, cx)
                });
            }
        })
    });
}
