use std::sync::Arc;

use futures::{AsyncReadExt as _, future::BoxFuture};
use http_client::{AsyncBody, HttpClient, RedirectPolicy, Request, StatusCode};
use i18n::{Message, mark, tr_message};

use crate::TranslateRequest;

/// A service that turns a [`TranslateRequest`] into translated text.
///
/// Providers are built per request with the key already read, so the trait
/// has no access to the keychain or settings and a test can supply its own.
pub trait TranslationProvider: Send + Sync {
    fn name(&self) -> &'static str;

    fn translate(
        &self,
        request: &TranslateRequest,
        http_client: Arc<dyn HttpClient>,
    ) -> BoxFuture<'static, Result<String, TranslateError>>;
}

/// Every message here is meant to be shown to the user as is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranslateError {
    EmptyText,
    TooLong {
        length: usize,
        limit: usize,
    },
    InvalidLanguage {
        code: String,
    },
    UnsupportedPair {
        provider: &'static str,
        from: String,
        to: String,
    },
    MissingKey {
        provider: &'static str,
    },
    InvalidKey {
        provider: &'static str,
        status: u16,
    },
    QuotaExceeded {
        provider: &'static str,
        status: u16,
    },
    FreeEndpointThrottled {
        status: u16,
    },
    InvalidConfiguration(Message),
    Forbidden {
        provider: &'static str,
        status: u16,
        message: Message,
    },
    Redirected {
        provider: &'static str,
        status: u16,
    },
    Timeout {
        provider: &'static str,
        seconds: u64,
    },
    Network {
        provider: &'static str,
        message: Message,
    },
    Service {
        provider: &'static str,
        status: u16,
        message: Message,
    },
    UnexpectedResponse {
        provider: &'static str,
        message: Message,
    },
    AnswerTooLarge {
        provider: &'static str,
        limit_mebibytes: u64,
    },
    KeyForOtherServer {
        provider: &'static str,
        saved_for: Message,
        configured: String,
    },
    Keychain {
        provider: &'static str,
        message: Message,
    },
}

impl TranslateError {
    pub fn message(&self) -> Message {
        match self {
            Self::EmptyText => Message::from(mark("Nothing is selected to translate.")),
            Self::TooLong { length, limit } => tr_message!(
                "The selection is {length} characters long and the limit is {limit}. Select less text or raise the limit in Settings → Translate.",
                length,
                limit
            ),
            Self::InvalidLanguage { code } => tr_message!(
                "\"{code}\" is not a language code. Use a code such as \"en\", \"vi\" or \"pt-BR\".",
                code
            ),
            Self::UnsupportedPair { provider, from, to } => tr_message!(
                "{provider} cannot translate from \"{from}\" to \"{to}\".",
                provider = Message::from(*provider),
                from,
                to
            ),
            Self::MissingKey { provider } => tr_message!(
                "No {provider} API key is set. Add one in Settings → Translate.",
                provider = Message::from(*provider)
            ),
            Self::InvalidKey { provider, status } => tr_message!(
                "{provider} rejected the API key (HTTP {status}). Check the key in Settings → Translate.",
                provider = Message::from(*provider),
                status
            ),
            Self::QuotaExceeded { provider, status } => tr_message!(
                "{provider} refused the request because a quota or rate limit was reached (HTTP {status}). Try again later or check your plan.",
                provider = Message::from(*provider),
                status
            ),
            Self::FreeEndpointThrottled { status } => tr_message!(
                "Google is limiting free requests right now (HTTP {status}); try again later or use a provider with a key in Settings → Translate.",
                status
            ),
            Self::InvalidConfiguration(message) => message.clone(),
            Self::Forbidden {
                provider,
                status,
                message,
            } => tr_message!(
                "{provider} refused the request (HTTP {status}): {message}",
                provider = Message::from(*provider),
                status,
                message
            ),
            Self::Redirected { provider, status } => tr_message!(
                "{provider} answered with a redirect (HTTP {status}). Zode does not follow it, so the text is not sent to another address. Check the URL in Settings → Translate.",
                provider = Message::from(*provider),
                status
            ),
            Self::Timeout { provider, seconds } => tr_message!(
                "{provider} did not answer within {seconds} seconds.",
                provider = Message::from(*provider),
                seconds
            ),
            Self::Network { provider, message } => tr_message!(
                "Could not reach {provider}: {message}",
                provider = Message::from(*provider),
                message
            ),
            Self::Service {
                provider,
                status,
                message,
            } => tr_message!(
                "{provider} answered with HTTP {status}: {message}",
                provider = Message::from(*provider),
                status,
                message
            ),
            Self::UnexpectedResponse { provider, message } => tr_message!(
                "{provider} sent an answer Zode could not read: {message}",
                provider = Message::from(*provider),
                message
            ),
            Self::AnswerTooLarge {
                provider,
                limit_mebibytes,
            } => tr_message!(
                "{provider} sent an answer larger than {limit_mebibytes} MiB, which is too large to be a translation. Zode did not use it.",
                provider = Message::from(*provider),
                limit_mebibytes
            ),
            Self::KeyForOtherServer {
                provider,
                saved_for,
                configured,
            } => tr_message!(
                "The {provider} API key was saved for {saved_for}, but the base URL now points to {configured}. Zode does not send a key to a different server: enter the key again in Settings → Translate.",
                provider = Message::from(*provider),
                saved_for,
                configured
            ),
            Self::Keychain { provider, message } => tr_message!(
                "Could not read the {provider} API key from the system keychain: {message}",
                provider = Message::from(*provider),
                message
            ),
        }
    }
}

impl std::fmt::Display for TranslateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(formatter)
    }
}

impl std::error::Error for TranslateError {}

/// A translation is a few kilobytes at most; anything far bigger is not an
/// answer worth holding in memory.
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

/// Longest service message passed on to the user.
const MAX_MESSAGE_CHARACTERS: usize = 300;

/// Sends the request and reads the whole body. A redirect is refused rather
/// than followed: the client would re-send the selection to wherever the
/// server points, possibly over plain http, and keep headers such as
/// `X-Goog-Api-Key` on the way.
pub(crate) async fn send(
    provider: &'static str,
    http_client: Arc<dyn HttpClient>,
    mut request: Request<AsyncBody>,
) -> Result<(StatusCode, String), TranslateError> {
    request.extensions_mut().insert(RedirectPolicy::NoFollow);
    let network_error = |error: &dyn std::fmt::Display| TranslateError::Network {
        provider,
        message: error.to_string().into(),
    };
    let mut response = http_client
        .send(request)
        .await
        .map_err(|error| network_error(&error))?;
    if response.status().is_redirection() {
        return Err(TranslateError::Redirected {
            provider,
            status: response.status().as_u16(),
        });
    }
    let mut bytes = Vec::new();
    // One byte past the cap tells a body that is exactly the cap from a longer one.
    response
        .body_mut()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| network_error(&error))?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        // A cut translation would be shown and written over the user's text
        // as if whole. A cut error page is still good for its first lines.
        if response.status().is_success() {
            return Err(TranslateError::AnswerTooLarge {
                provider,
                limit_mebibytes: MAX_RESPONSE_BYTES / (1024 * 1024),
            });
        }
        bytes.truncate(MAX_RESPONSE_BYTES as usize);
    }
    Ok((
        response.status(),
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

/// The error for a failed status that no provider gives a special meaning.
pub(crate) fn error_for_status(
    provider: &'static str,
    status: StatusCode,
    body: &str,
) -> TranslateError {
    let status = status.as_u16();
    match status {
        401 | 403 => TranslateError::InvalidKey { provider, status },
        429 | 456 => TranslateError::QuotaExceeded { provider, status },
        _ => TranslateError::Service {
            provider,
            status,
            message: service_message(body),
        },
    }
}

/// The human part of an error body: DeepL puts it in `message`, Google and
/// OpenAI in `error.message`. Anything else is passed on trimmed and cut short.
pub(crate) fn service_message(body: &str) -> Message {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let message = parsed.as_ref().and_then(|value| {
        value
            .pointer("/error/message")
            .or_else(|| value.get("message"))
            .and_then(|message| message.as_str())
    });
    let message = message.unwrap_or(body).trim();
    if message.is_empty() {
        return mark("no details given").into();
    }
    match message.char_indices().nth(MAX_MESSAGE_CHARACTERS) {
        Some((cut, _)) => format!("{}…", &message[..cut]).into(),
        None => message.to_string().into(),
    }
}

pub(crate) fn json_body(
    provider: &'static str,
    body: &serde_json::Value,
) -> Result<AsyncBody, TranslateError> {
    serde_json::to_vec(body)
        .map(AsyncBody::from)
        .map_err(|error| TranslateError::UnexpectedResponse {
            provider,
            message: error.to_string().into(),
        })
}

pub(crate) fn unexpected_response(
    provider: &'static str,
    what: impl Into<Message>,
) -> TranslateError {
    TranslateError::UnexpectedResponse {
        provider,
        message: what.into(),
    }
}
