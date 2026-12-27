//! macOS: Apple's Speech framework, and the permission for the microphone.
//!
//! Everything here reaches the system, so no test calls it. The one test below
//! only checks that the classes and methods used exist with these types.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use futures::channel::{mpsc, oneshot};
use gpui::{App, Task};
use i18n::{t, tr};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSBundle, NSError, NSString};

use crate::engine::{Access, Notice, Remedy};
use crate::system_speech::{RecognitionEvent, RecognitionRun, Recognizer, SystemSpeech};

#[link(name = "Speech", kind = "framework")]
unsafe extern "C" {}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

pub(crate) const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
const SPEECH_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

/// From `AVAuthorizationStatus` and `SFSpeechRecognizerAuthorizationStatus`.
const NOT_DETERMINED: isize = 0;
const MICROPHONE_AUTHORIZED: isize = 3;
const SPEECH_AUTHORIZED: isize = 3;

/// The codes speech recognition ends a task with when it heard nothing.
const NO_SPEECH_CODES: [isize; 2] = [203, 1110];

/// Asking for a permission without its usage text makes macOS kill the
/// process, which an app run outside its bundle may lack.
fn has_usage_text(key: &str) -> bool {
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str(key))
        .is_some()
}

/// A reply handler may come on any thread and, against the documentation,
/// more than once.
fn once<T: Send + 'static>() -> (Arc<Mutex<Option<oneshot::Sender<T>>>>, oneshot::Receiver<T>) {
    let (sender, receiver) = oneshot::channel();
    (Arc::new(Mutex::new(Some(sender))), receiver)
}

fn reply<T>(sender: &Mutex<Option<oneshot::Sender<T>>>, value: T) {
    let taken = sender.lock().ok().and_then(|mut slot| slot.take());
    if let Some(sender) = taken
        && sender.send(value).is_err()
    {
        log::debug!("nothing is waiting for the permission any more");
    }
}

pub(crate) fn request_microphone_access(cx: &mut App) -> Task<Access> {
    let denied = Access::Denied {
        settings: Some(MICROPHONE_SETTINGS),
    };
    // SAFETY: the class method takes a media type constant and returns an
    // `NSInteger`.
    let status: isize = unsafe {
        msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio]
    };
    match status {
        MICROPHONE_AUTHORIZED => Task::ready(Access::Granted),
        // Without the usage text the system decides for whatever started Zode.
        NOT_DETERMINED if !has_usage_text("NSMicrophoneUsageDescription") => {
            Task::ready(Access::Granted)
        }
        NOT_DETERMINED => {
            let (sender, receiver) = once::<bool>();
            let block = RcBlock::new(move |granted: Bool| reply(&sender, granted.as_bool()));
            // SAFETY: the block takes a `BOOL` and is copied by the callee.
            unsafe {
                let _: () = msg_send![
                    class!(AVCaptureDevice),
                    requestAccessForMediaType: AVMediaTypeAudio,
                    completionHandler: &*block
                ];
            }
            cx.spawn(async move |_| match receiver.await {
                Ok(true) => Access::Granted,
                Ok(false) | Err(oneshot::Canceled) => denied,
            })
        }
        _ => Task::ready(denied),
    }
}

/// An `SFSpeechRecognizer` for one language.
fn speech_recognizer(language: Option<&str>) -> Result<Retained<AnyObject>, Notice> {
    let unsupported = || {
        Notice::with(
            match language {
                Some(language) => tr!(
                    "macOS has no speech recognition for “{language}”.",
                    language
                ),
                None => t("macOS has no speech recognition for the system language.").to_string(),
            },
            Remedy::DictationSettings,
        )
    };
    // SAFETY: the designated initializers of `SFSpeechRecognizer`, each of
    // which returns nil for a language it cannot recognize.
    let recognizer: Option<Retained<AnyObject>> = unsafe {
        let allocated: Allocated<AnyObject> = msg_send![class!(SFSpeechRecognizer), alloc];
        match language {
            Some(language) => {
                let identifier = NSString::from_str(&language.replace('-', "_"));
                let locale: Retained<AnyObject> =
                    msg_send![class!(NSLocale), localeWithLocaleIdentifier: &*identifier];
                msg_send![allocated, initWithLocale: &*locale]
            }
            None => msg_send![allocated, init],
        }
    };
    recognizer.ok_or_else(unsupported)
}

pub(crate) struct AppleSpeech;

impl SystemSpeech for AppleSpeech {
    fn on_device(&self, language: Option<&str>) -> Result<bool, Notice> {
        let recognizer = speech_recognizer(language)?;
        // SAFETY: a `BOOL` property.
        let supported: Bool = unsafe { msg_send![&recognizer, supportsOnDeviceRecognition] };
        Ok(supported.as_bool())
    }

    fn request_access(&self, cx: &mut App) -> Task<Access> {
        let denied = Access::Denied {
            settings: Some(SPEECH_SETTINGS),
        };
        // SAFETY: a class method returning an `NSInteger`.
        let status: isize = unsafe { msg_send![class!(SFSpeechRecognizer), authorizationStatus] };
        match status {
            SPEECH_AUTHORIZED => Task::ready(Access::Granted),
            NOT_DETERMINED if !has_usage_text("NSSpeechRecognitionUsageDescription") => {
                Task::ready(Access::Denied { settings: None })
            }
            NOT_DETERMINED => {
                let (sender, receiver) = once::<isize>();
                let block = RcBlock::new(move |status: isize| reply(&sender, status));
                // SAFETY: the block takes the status and is copied by the
                // callee.
                unsafe {
                    let _: () = msg_send![
                        class!(SFSpeechRecognizer),
                        requestAuthorization: &*block
                    ];
                }
                cx.spawn(async move |_| match receiver.await {
                    Ok(SPEECH_AUTHORIZED) => Access::Granted,
                    Ok(_) | Err(oneshot::Canceled) => denied,
                })
            }
            _ => Task::ready(denied),
        }
    }

    fn recognizer(
        &self,
        language: Option<&str>,
        on_device: bool,
    ) -> Result<Rc<dyn Recognizer>, Notice> {
        let recognizer = speech_recognizer(language)?;
        // SAFETY: a `BOOL` property.
        let available: Bool = unsafe { msg_send![&recognizer, isAvailable] };
        if !available.as_bool() {
            return Err(Notice::new(t(
                "Speech recognition is not available right now. Check that Dictation or Siri is on in System Settings.",
            )));
        }
        Ok(Rc::new(AppleRecognizer {
            recognizer,
            on_device,
        }))
    }
}

struct AppleRecognizer {
    recognizer: Retained<AnyObject>,
    on_device: bool,
}

impl Recognizer for AppleRecognizer {
    fn begin(
        &self,
        events: mpsc::UnboundedSender<RecognitionEvent>,
    ) -> Result<Box<dyn RecognitionRun>, Notice> {
        // SAFETY: `new` and two `BOOL` setters of the buffer request.
        let request: Retained<AnyObject> = unsafe {
            let request: Retained<AnyObject> =
                msg_send![class!(SFSpeechAudioBufferRecognitionRequest), new];
            let _: () = msg_send![&request, setShouldReportPartialResults: Bool::YES];
            let _: () = msg_send![
                &request,
                setRequiresOnDeviceRecognition: Bool::new(self.on_device)
            ];
            request
        };
        let handler = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            // SAFETY: the framework passes either a live object or nil.
            let (result, error) = unsafe { (result.as_ref(), error.as_ref()) };
            let event = match (result, error) {
                (Some(result), _) => recognized(result),
                (None, Some(error)) => RecognitionEvent::Error {
                    message: error.localizedDescription().to_string(),
                    no_speech: NO_SPEECH_CODES.contains(&error.code()),
                },
                (None, None) => return,
            };
            // Nothing listens once the run is replaced or the session is over.
            if events.unbounded_send(event).is_err() {
                log::debug!("a speech recognition result arrived too late");
            }
        });
        // SAFETY: the handler's arguments are the documented result and error,
        // and the recognizer copies the block.
        let task: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &self.recognizer,
                recognitionTaskWithRequest: &*request,
                resultHandler: &*handler
            ]
        };
        let task =
            task.ok_or_else(|| Notice::new(t("Speech recognition could not be started.")))?;
        Ok(Box::new(AppleRun {
            request,
            task,
            format: RefCell::new(None),
        }))
    }
}

fn recognized(result: &AnyObject) -> RecognitionEvent {
    // SAFETY: properties of `SFSpeechRecognitionResult` and its best
    // transcription. The metadata one is asked for only where it exists.
    unsafe {
        let best: Retained<AnyObject> = msg_send![result, bestTranscription];
        let text: Retained<NSString> = msg_send![&best, formattedString];
        let is_final: Bool = msg_send![result, isFinal];
        let has_metadata: Bool =
            msg_send![result, respondsToSelector: sel!(speechRecognitionMetadata)];
        let metadata: Option<Retained<AnyObject>> = if has_metadata.as_bool() {
            msg_send![result, speechRecognitionMetadata]
        } else {
            None
        };
        RecognitionEvent::Text {
            text: text.to_string(),
            utterance_ended: metadata.is_some(),
            is_final: is_final.as_bool(),
        }
    }
}

struct AppleRun {
    request: Retained<AnyObject>,
    task: Retained<AnyObject>,
    format: RefCell<Option<(u32, Retained<AnyObject>)>>,
}

impl AppleRun {
    fn format(&self, sample_rate: u32) -> Option<Retained<AnyObject>> {
        let mut format = self.format.borrow_mut();
        if format.as_ref().is_none_or(|(rate, _)| *rate != sample_rate) {
            // SAFETY: the standard format of one channel at a sample rate, nil
            // for one the system cannot describe.
            let made: Option<Retained<AnyObject>> = unsafe {
                let allocated: Allocated<AnyObject> = msg_send![class!(AVAudioFormat), alloc];
                msg_send![
                    allocated,
                    initStandardFormatWithSampleRate: f64::from(sample_rate),
                    channels: 1u32
                ]
            };
            *format = made.map(|made| (sample_rate, made));
        }
        format.as_ref().map(|(_, format)| format.clone())
    }
}

impl RecognitionRun for AppleRun {
    fn append(&mut self, audio: &[f32], sample_rate: u32) {
        let Ok(frames) = u32::try_from(audio.len()) else {
            return;
        };
        if frames == 0 {
            return;
        }
        let Some(format) = self.format(sample_rate) else {
            return;
        };
        // SAFETY: the buffer is made for `frames` frames of one channel of
        // floats, so its first channel pointer holds exactly that many.
        unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class!(AVAudioPCMBuffer), alloc];
            let buffer: Option<Retained<AnyObject>> =
                msg_send![allocated, initWithPCMFormat: &*format, frameCapacity: frames];
            let Some(buffer) = buffer else {
                return;
            };
            let _: () = msg_send![&buffer, setFrameLength: frames];
            let channels: *const *mut f32 = msg_send![&buffer, floatChannelData];
            if channels.is_null() || (*channels).is_null() {
                return;
            }
            std::ptr::copy_nonoverlapping(audio.as_ptr(), *channels, audio.len());
            let _: () = msg_send![&self.request, appendAudioPCMBuffer: &*buffer];
        }
    }

    fn end(&mut self) {
        // SAFETY: no arguments.
        unsafe {
            let _: () = msg_send![&self.request, endAudio];
        }
    }
}

impl Drop for AppleRun {
    fn drop(&mut self) {
        // SAFETY: cancelling a finished task does nothing.
        unsafe {
            let _: () = msg_send![&self.task, cancel];
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2::runtime::{AnyClass, Sel};

    use super::*;

    fn class(name: &std::ffi::CStr) -> &'static AnyClass {
        AnyClass::get(name).unwrap_or_else(|| panic!("{name:?} is not linked"))
    }

    fn assert_instances_answer(class: &AnyClass, selectors: &[Sel]) {
        for selector in selectors {
            assert!(class.responds_to(*selector), "{class:?} {selector:?}");
        }
    }

    /// Looks the methods up without calling any, so nothing asks for a
    /// permission or opens a device.
    #[test]
    fn the_system_methods_used_exist() {
        assert_instances_answer(
            class(c"SFSpeechRecognizer"),
            &[
                sel!(init),
                sel!(initWithLocale:),
                sel!(supportsOnDeviceRecognition),
                sel!(isAvailable),
                sel!(recognitionTaskWithRequest:resultHandler:),
            ],
        );
        assert_instances_answer(
            class(c"SFSpeechAudioBufferRecognitionRequest"),
            &[
                sel!(setShouldReportPartialResults:),
                sel!(setRequiresOnDeviceRecognition:),
                sel!(appendAudioPCMBuffer:),
                sel!(endAudio),
            ],
        );
        assert_instances_answer(
            class(c"AVAudioPCMBuffer"),
            &[
                sel!(initWithPCMFormat:frameCapacity:),
                sel!(setFrameLength:),
                sel!(floatChannelData),
            ],
        );
        assert_instances_answer(
            class(c"AVAudioFormat"),
            &[sel!(initStandardFormatWithSampleRate:channels:)],
        );
        assert_instances_answer(
            class(c"SFSpeechRecognitionResult"),
            &[sel!(bestTranscription), sel!(isFinal)],
        );
        for (class, selectors) in [
            (
                class(c"SFSpeechRecognizer").metaclass(),
                [sel!(authorizationStatus), sel!(requestAuthorization:)],
            ),
            (
                class(c"AVCaptureDevice").metaclass(),
                [
                    sel!(authorizationStatusForMediaType:),
                    sel!(requestAccessForMediaType:completionHandler:),
                ],
            ),
        ] {
            assert_instances_answer(class, &selectors);
        }
    }
}
