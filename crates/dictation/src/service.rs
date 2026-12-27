//! Transcription by an OpenAI-compatible service. The sound stays in memory
//! and is sent once, when listening ends.

use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use futures::{AsyncReadExt as _, FutureExt as _};
use gpui::{App, AppContext as _, BackgroundExecutor, Task};
use http_client::{AsyncBody, HttpClient, Method, RedirectPolicy, Request};
use i18n::{t, tr};
use issue_trackers::{Secret, origin_of, parse_address};
use url::Url;

use crate::engine::{Notice, Remedy, Transcription};

/// What speech recognition is trained on, and small enough that the longest
/// recording stays well under the size services accept.
const SENT_SAMPLE_RATE: u32 = 16_000;
/// A little over the time limit of a recording.
const MAX_SENT_SAMPLES: usize = SENT_SAMPLE_RATE as usize * 310;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const MAX_MESSAGE_CHARACTERS: usize = 200;
const BOUNDARY: &str = "zode-dictation-7d1f4b2a9c6e4f05";

/// Where the sound goes and what is asked of the service.
pub(crate) struct ServiceRequest {
    address: String,
    endpoint: Url,
    model: String,
    language: Option<String>,
    key: Option<Secret>,
}

impl ServiceRequest {
    pub fn new(
        address: &str,
        model: &str,
        language: Option<&str>,
        key: Option<Secret>,
    ) -> Result<Self, Notice> {
        let endpoint = Url::parse(&format!("{address}/audio/transcriptions"))
            .map_err(|_| not_set_up(t("The service address is not a web address.")))?;
        if model.is_empty() {
            return Err(not_set_up(t("Set the model of the transcription service.")));
        }
        if model.chars().any(char::is_control) {
            return Err(not_set_up(t("The model name holds a line break.")));
        }
        Ok(Self {
            address: address.to_string(),
            endpoint,
            model: model.to_string(),
            language: language.and_then(primary_language),
            key,
        })
    }

    /// `scheme://host[:port]`, to tell the user where the sound goes.
    pub fn origin(&self) -> String {
        origin_of(&self.address).unwrap_or_else(|| self.address.clone())
    }
}

/// The address the user set, checked: `https`, or `http` on this machine.
pub(crate) fn service_address(input: &str) -> Result<String, Notice> {
    parse_address(
        input,
        t("Dictation is not set up yet. Enter the address of your transcription service."),
    )
    .map_err(|error| not_set_up(error.to_string()))
}

/// Whether `address` is served by this machine, where no key may be needed.
pub(crate) fn is_local(address: &str) -> bool {
    // `parse_address` lets `http` through for this machine only, so what is
    // left to recognize is a local server behind `https`.
    Url::parse(address).is_ok_and(|url| {
        url.scheme() == "http"
            || matches!(
                url.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
            )
    })
}

fn not_set_up(message: impl Into<gpui::SharedString>) -> Notice {
    Notice::with(message, Remedy::DictationSettings)
}

/// `vi` from `vi-VN`, the form the service takes.
fn primary_language(language: &str) -> Option<String> {
    let primary = language.split(['-', '_', '.']).next()?.to_ascii_lowercase();
    ((2..=3).contains(&primary.len()) && primary.bytes().all(|byte| byte.is_ascii_lowercase()))
        .then_some(primary)
}

pub(crate) struct ServiceTranscription {
    request: ServiceRequest,
    http_client: Arc<dyn HttpClient>,
    samples: Downsampler,
}

impl ServiceTranscription {
    pub fn new(request: ServiceRequest, http_client: Arc<dyn HttpClient>) -> Self {
        Self {
            request,
            http_client,
            samples: Downsampler::default(),
        }
    }
}

impl Transcription for ServiceTranscription {
    fn push(&mut self, audio: &[f32], sample_rate: u32) {
        self.samples.push(audio, sample_rate);
    }

    fn finish(self: Box<Self>, cx: &mut App) -> Task<Result<String, Notice>> {
        let Self {
            request,
            http_client,
            samples,
        } = *self;
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            // Some services make words up from pure silence.
            if samples.output.iter().all(|sample| *sample == 0) {
                return Ok(String::new());
            }
            send(request, samples.output, http_client, executor).await
        })
    }
}

/// Averages the samples down to the rate that is sent.
#[derive(Default)]
struct Downsampler {
    output: Vec<i16>,
    phase: f64,
    sum: f64,
    count: u32,
}

impl Downsampler {
    fn push(&mut self, audio: &[f32], sample_rate: u32) {
        if sample_rate == 0 {
            return;
        }
        let step = f64::from(SENT_SAMPLE_RATE) / f64::from(sample_rate);
        for sample in audio {
            self.sum += f64::from(sample.clamp(-1.0, 1.0));
            self.count += 1;
            self.phase += step;
            if self.phase < 1.0 {
                continue;
            }
            let average = (self.sum / f64::from(self.count) * f64::from(i16::MAX)) as i16;
            while self.phase >= 1.0 && self.output.len() < MAX_SENT_SAMPLES {
                self.output.push(average);
                self.phase -= 1.0;
            }
            self.phase = self.phase.fract();
            self.sum = 0.0;
            self.count = 0;
        }
    }
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data_length = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&data_length.saturating_add(36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    // Uncompressed, one channel.
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&SENT_SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SENT_SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_length.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn multipart(request: &ServiceRequest, sound: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(sound.len() + 1024);
    let language = request.language.as_deref();
    let fields = [
        ("model", Some(request.model.as_str())),
        ("language", language),
        ("response_format", Some("json")),
    ];
    for (name, value) in fields {
        let Some(value) = value else { continue };
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(sound);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn send(
    request: ServiceRequest,
    samples: Vec<i16>,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Result<String, Notice> {
    let origin = request.origin();
    let body = multipart(&request, &wav(&samples));
    drop(samples);
    let scrub = |text: &str| {
        let text = match &request.key {
            Some(key) => text.replace(key.expose(), "…"),
            None => text.to_string(),
        };
        let text = crate::text::sanitize(&text);
        match text.char_indices().nth(MAX_MESSAGE_CHARACTERS) {
            Some((cut, _)) => format!("{}…", &text[..cut]),
            None => text,
        }
    };
    let unreachable = |cause: String| {
        Notice::new(tr!(
            "Could not reach {origin}: {cause}",
            origin,
            cause = scrub(&cause)
        ))
    };

    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(request.endpoint.as_str())
        .header("Accept", "application/json")
        .header("User-Agent", "Zode")
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        );
    if let Some(key) = &request.key {
        builder = builder.header("Authorization", format!("Bearer {}", key.expose()));
    }
    let mut http_request = builder
        .body(AsyncBody::from(body))
        .map_err(|error| unreachable(error.to_string()))?;
    // A redirect would carry the key and the sound to an address the user
    // never gave.
    http_request
        .extensions_mut()
        .insert(RedirectPolicy::NoFollow);

    let exchange = async {
        let mut response = http_client
            .send(http_request)
            .await
            .map_err(|error| unreachable(format!("{error:#}")))?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        response
            .body_mut()
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| unreachable(error.to_string()))?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(Notice::new(tr!(
                "{origin} sent an answer larger than Zode reads.",
                origin
            )));
        }
        Ok((status, bytes))
    };
    let (status, bytes) = match select(exchange.boxed(), executor.timer(REQUEST_TIMEOUT)).await {
        Either::Left((answer, _)) => answer?,
        Either::Right(_) => {
            return Err(Notice::new(tr!("{origin} did not answer in time.", origin)));
        }
    };

    let answer = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
    match status {
        200..=299 => answer
            .as_ref()
            .and_then(|answer| answer.get("text")?.as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                Notice::new(tr!("{origin} sent an answer Zode could not read.", origin))
            }),
        300..=399 => Err(Notice::with(
            tr!(
                "{origin} answered with a redirect, which Zode does not follow.",
                origin
            ),
            Remedy::DictationSettings,
        )),
        401 | 403 => Err(Notice::with(
            tr!("{origin} refused the API key.", origin),
            Remedy::ApiKey,
        )),
        _ => {
            let message = answer
                .as_ref()
                .and_then(|answer| answer.get("error")?.get("message")?.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            Err(Notice::new(tr!(
                "{origin} answered {status}: {message}",
                origin,
                status,
                message = scrub(&message)
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_is_brought_down_to_one_small_rate() {
        for rate in [8_000, 16_000, 44_100, 48_000] {
            let mut downsampler = Downsampler::default();
            downsampler.push(&vec![0.5; rate as usize], rate);
            let length = downsampler.output.len();
            assert!(
                (15_999..=16_001).contains(&length),
                "one second at {rate} Hz gives {length} samples"
            );
        }
        let mut downsampler = Downsampler::default();
        downsampler.push(&[0.5; 100], 0);
        assert!(downsampler.output.is_empty());
    }

    #[test]
    fn a_recording_has_an_upper_size() {
        let mut downsampler = Downsampler::default();
        let minute = vec![0.1; SENT_SAMPLE_RATE as usize * 60];
        for _ in 0..7 {
            downsampler.push(&minute, SENT_SAMPLE_RATE);
        }
        assert_eq!(downsampler.output.len(), MAX_SENT_SAMPLES);
    }

    #[test]
    fn only_the_primary_language_is_sent() {
        assert_eq!(primary_language("vi-VN").as_deref(), Some("vi"));
        assert_eq!(primary_language("zh_Hans_CN").as_deref(), Some("zh"));
        assert_eq!(primary_language("C.UTF-8"), None);
        assert_eq!(primary_language(""), None);
    }

    #[test]
    fn only_this_machine_may_go_without_a_key() {
        assert!(is_local("http://localhost:8080/v1"));
        assert!(is_local("http://127.0.0.1:8080/v1"));
        assert!(is_local("https://localhost/v1"));
        assert!(!is_local("https://api.openai.com/v1"));
        assert!(!is_local("https://localhost.example.com/v1"));
        assert!(service_address("http://example.com/v1").is_err());
        assert!(service_address("").is_err());
    }
}
