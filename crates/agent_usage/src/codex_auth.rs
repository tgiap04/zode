//! Codex's `auth.json`, on this machine or on a project's host: whether it is
//! there, and the token in it. The token is held in memory only and never
//! printed, saved or written back; `codex app-server` is what renews it.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::Engine as _;
use chrono::{DateTime, TimeZone as _, Utc};
use futures::{AsyncRead, AsyncReadExt as _};
use gpui::BackgroundExecutor;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    claude::TokenFingerprint,
    codex_host::{
        HOST_PRESENCE_SCRIPT, HOST_READ_SCRIPT, HostHome, NO_ENTRY_EXIT, NO_FILE_EXIT, NotRun,
    },
    codex_presence::Looks,
};

/// More than any sign-in file holds.
pub(crate) const MAX_AUTH_BYTES: u64 = 256 * 1024;

/// How long a look into a home on this machine may take, which one on a network
/// drive can stall.
pub(crate) const PRESENCE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a sign-in is kept.
#[derive(Clone)]
pub(crate) enum Source {
    /// A config home on this machine.
    Local(PathBuf),
    /// The home `codex` uses on a remote host.
    Host(HostHome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    Present,
    Absent,
    /// No file, with Codex set to keep the sign-in in the system's keyring,
    /// which is never opened here.
    InKeyring,
    Unreadable,
}

/// A ChatGPT sign-in. Its `Debug` says nothing of what it holds.
pub(crate) struct Tokens {
    pub(crate) access_token: Zeroizing<String>,
    pub(crate) account_id: Option<Zeroizing<String>>,
    /// The access token's own expiry, where it says one.
    pub(crate) expires_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Tokens(..)")
    }
}

impl Tokens {
    pub(crate) fn fingerprint(&self) -> TokenFingerprint {
        TokenFingerprint::of(&self.access_token)
    }
}

#[derive(Debug)]
pub(crate) enum Login {
    ChatGpt(Tokens),
    /// An API key, Bedrock or anything else with no plan usage to read.
    Other,
}

/// What is read of `auth.json`. Not `Debug`, as it holds the token. A key that
/// only has to be noticed is read as [`IgnoredAny`], which keeps no value.
#[derive(Deserialize)]
struct AuthFile {
    auth_mode: Option<Value>,
    personal_access_token: Option<IgnoredAny>,
    bedrock_api_key: Option<IgnoredAny>,
    bedrock_access_keys: Option<IgnoredAny>,
    #[serde(rename = "OPENAI_API_KEY")]
    api_key: Option<IgnoredAny>,
    tokens: Option<AuthTokens>,
}

#[derive(Deserialize)]
struct AuthTokens {
    access_token: Option<Zeroizing<String>>,
    account_id: Option<Zeroizing<String>>,
}

/// Codex's own rule for which kind of sign-in a file holds.
fn signs_in_with_chatgpt(file: &AuthFile) -> bool {
    match &file.auth_mode {
        Some(mode) => matches!(mode.as_str(), Some("chatgpt" | "chatgptAuthTokens")),
        None => {
            file.personal_access_token.is_none()
                && file.bedrock_api_key.is_none()
                && file.bedrock_access_keys.is_none()
                && file.api_key.is_none()
        }
    }
}

/// The `exp` of a JWT. The signature is not checked: the token only ever goes
/// back to the service that issued it.
fn expiry(token: &str) -> Option<DateTime<Utc>> {
    #[derive(Deserialize)]
    struct Claims {
        exp: Option<f64>,
    }
    let payload = token.split('.').nth(1)?;
    let payload = Zeroizing::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .ok()?,
    );
    let claims: Claims = serde_json::from_slice(&payload).ok()?;
    Utc.timestamp_opt(claims.exp? as i64, 0).single()
}

/// What the home's `config.toml` says of a sign-in with no file.
fn without_file(config: Option<&[u8]>) -> Presence {
    let in_keyring =
        config.map(|config| agent_toolkit::accounts::codex_keeps_sign_in_in_keyring(config));
    // One Codex cannot make sense of keeps no sign-in anywhere.
    if matches!(in_keyring, Some(Ok(true))) {
        Presence::InKeyring
    } else {
        Presence::Absent
    }
}

fn look_at(home: &Path) -> Presence {
    let missing = |error: &std::io::Error| {
        matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
    };
    let looked = match std::fs::metadata(home.join("auth.json")) {
        Ok(_) => return Presence::Present,
        Err(error) if missing(&error) => std::fs::read(home.join("config.toml")),
        Err(error) => Err(error),
    };
    match looked {
        Ok(config) => without_file(Some(&config)),
        Err(error) if missing(&error) => without_file(None),
        Err(error) => {
            log::warn!(
                "codex usage: the sign-in could not be looked at ({:?})",
                error.kind()
            );
            Presence::Unreadable
        }
    }
}

/// `None` when `contents` is not a sign-in file that can be read.
pub(crate) fn parse_login(contents: &[u8]) -> Option<Login> {
    let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
    // The parser's error is dropped unread: it quotes the value it choked on,
    // which can be the token.
    let file: AuthFile = serde_json::from_slice(contents).ok()?;
    if !signs_in_with_chatgpt(&file) {
        return Some(Login::Other);
    }
    let Some(tokens) = file.tokens else {
        return Some(Login::Other);
    };
    Some(match tokens.access_token {
        Some(access_token) if !access_token.trim().is_empty() => Login::ChatGpt(Tokens {
            expires_at: expiry(&access_token),
            access_token,
            account_id: tokens.account_id.filter(|id| !id.is_empty()),
        }),
        _ => Login::Other,
    })
}

/// Reads at most one byte more than a sign-in file may be, into a buffer that
/// never has to grow and leave an unwiped copy behind.
pub(crate) async fn read_bounded(reader: impl AsyncRead + Unpin) -> Option<Zeroizing<Vec<u8>>> {
    let mut contents = Zeroizing::new(Vec::with_capacity(MAX_AUTH_BYTES as usize + 33));
    reader
        .take(MAX_AUTH_BYTES + 1)
        .read_to_end(&mut contents)
        .await
        .ok()?;
    (contents.len() as u64 <= MAX_AUTH_BYTES).then_some(contents)
}

impl Source {
    /// Which home this is, for what is noted of the app-server in it.
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Local(home) => home.to_string_lossy().into_owned(),
            Self::Host(home) => home.key(),
        }
    }

    /// Whether there is a sign-in file. A host that cannot be asked counts as
    /// having one, so that the app-server says what is wrong with it; one that
    /// did not answer in time says nothing either way.
    pub(crate) async fn presence(&self, executor: &BackgroundExecutor) -> Presence {
        self.presence_through(&Looks::of_the_app(), executor).await
    }

    pub(crate) async fn presence_through(
        &self,
        looks: &Looks,
        executor: &BackgroundExecutor,
    ) -> Presence {
        match self {
            Self::Local(home) => {
                let look = looks.join(home, executor, {
                    let home = home.clone();
                    move || async move { look_at(&home) }
                });
                let deadline = async {
                    executor.timer(PRESENCE_TIMEOUT).await;
                    Presence::Unreadable
                };
                smol::future::or(look, deadline).await
            }
            Self::Host(home) => match home.run(HOST_PRESENCE_SCRIPT, executor).await {
                Ok((Some(NO_FILE_EXIT), config)) => {
                    without_file(config.as_deref().map(Vec::as_slice))
                }
                Ok((Some(NO_ENTRY_EXIT), _)) | Err(NotRun::TimedOut) => Presence::Unreadable,
                Ok(_) | Err(NotRun::Failed) => Presence::Present,
            },
        }
    }

    /// `None` when the file cannot be read or made sense of.
    pub(crate) async fn login(&self, executor: &BackgroundExecutor) -> Option<Login> {
        let contents = match self {
            Self::Local(home) => {
                let file = home.join("auth.json");
                let read = executor.spawn(async move {
                    let file = std::fs::File::open(file).ok()?;
                    read_bounded(futures::io::AllowStdIo::new(file)).await
                });
                let deadline = async {
                    executor.timer(PRESENCE_TIMEOUT).await;
                    None
                };
                smol::future::or(read, deadline).await?
            }
            Self::Host(host) => match host.run(HOST_READ_SCRIPT, executor).await.ok()? {
                (Some(0), contents) => contents?,
                _ => return None,
            },
        };
        parse_login(&contents)
    }
}

#[cfg(test)]
#[path = "codex_auth_tests.rs"]
pub(crate) mod tests;
