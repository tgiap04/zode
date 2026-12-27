//! One account's read: the same requests, holds and guard as the account in
//! use, each keyed by that account's own token. Claude's sign-in is never
//! renewed here, and Codex is asked over HTTP alone: its app-server could
//! rotate the token of an account nobody is using.

use i18n::mark;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
};

use agent_toolkit::accounts::Provider;
use futures::{FutureExt as _, future::BoxFuture};
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Request, Response, Url, http::HeaderValue};

use crate::{
    Failure, FailureKind, Outcome, Reading, account_switch, claude,
    claude_holds::ClaudeHolds,
    codex,
    codex_auth::{Login, Presence, Source},
    codex_backend::{self, Backend},
    codex_guard::CodexGuard,
    usage_keychain::KeychainPrompts,
};

/// What every account is read with.
pub(crate) struct Reader {
    pub(crate) http_client: Arc<dyn HttpClient>,
    pub(crate) executor: BackgroundExecutor,
    pub(crate) prompts: KeychainPrompts,
    pub(crate) holds: ClaudeHolds,
    pub(crate) guard: CodexGuard,
}

pub(crate) struct Answered {
    pub(crate) outcome: Outcome,
    /// A request went out, which the next one is spaced from.
    pub(crate) sent: bool,
    /// The provider refused: no further account is to be asked for now.
    pub(crate) stops: bool,
}

/// Reads the account whose sign-in is under `home`. `own` says that it is the
/// CLI's own, which is at `claude_home` for Claude.
pub(crate) async fn read(
    provider: Provider,
    home: &Path,
    own: bool,
    claude_home: &Path,
    reader: Reader,
) -> Answered {
    let status = Arc::new(AtomicU16::new(0));
    let http_client: Arc<dyn HttpClient> = Arc::new(Noting {
        inner: reader.http_client.clone(),
        status: status.clone(),
    });
    let (outcome, rate_limited) = match provider {
        Provider::Claude => {
            let answer = account_switch::ask_claude(
                http_client,
                reader.executor.clone(),
                (!own).then_some(home),
                claude_home,
                Some(&reader.holds),
                &reader.prompts,
            )
            .await;
            let limited = matches!(answer, Err(claude::Unavailable::RateLimited { .. }));
            (Outcome::from_claude(answer, None), limited)
        }
        Provider::Codex => (
            Outcome::from_codex(read_codex(home, http_client, &reader).await, None),
            false,
        ),
    };
    let status = status.load(Ordering::Relaxed);
    Answered {
        outcome,
        sent: status != 0,
        // A held refusal of one token says nothing of the next account; a held
        // rate limit and a fresh refusal do.
        stops: provider == Provider::Claude && (rate_limited || matches!(status, 401 | 403 | 429)),
    }
}

pub(crate) async fn read_codex(
    home: &Path,
    http_client: Arc<dyn HttpClient>,
    reader: &Reader,
) -> Result<Reading, codex::Unavailable> {
    let unreadable =
        || codex::Unavailable::Unreadable(mark("the sign-in could not be read").into());
    let source = Source::Local(home.to_path_buf());
    match source.presence(&reader.executor).await {
        Presence::Present => {}
        Presence::Absent => return Err(codex::Unavailable::NotSignedIn),
        Presence::InKeyring => {
            return Err(no_usage("Codex keeps this sign-in in the system keyring"));
        }
        Presence::Unreadable => return Err(unreadable()),
    }
    match source.login(&reader.executor).await {
        Some(Login::ChatGpt(tokens)) => {
            let backend = Backend {
                http_client,
                executor: reader.executor.clone(),
                guard: reader.guard.clone(),
            };
            backend
                .ask(&tokens)
                .await
                .map(|answer| answer.into_reading())
                .map_err(|failure| {
                    // Nothing is asked of the person: Codex renews the token of
                    // an account the next time it runs under it.
                    codex::Unavailable::Answered(match failure.kind {
                        FailureKind::StaleToken => codex_backend::waiting_for_codex(),
                        _ => failure,
                    })
                })
        }
        Some(Login::Other) => Err(no_usage("Codex usage is unavailable for this login")),
        None => Err(unreadable()),
    }
}

/// A sign-in that has no usage to be read with here.
fn no_usage(message: &'static str) -> codex::Unavailable {
    codex::Unavailable::Answered(Failure::new(FailureKind::UsageUnavailable, message).unavailable())
}

/// Passes requests on and keeps the status of the answer: what was really sent,
/// against what a hold answered in its place.
struct Noting {
    inner: Arc<dyn HttpClient>,
    /// Zero until a request has gone out.
    status: Arc<AtomicU16>,
}

impl HttpClient for Noting {
    fn user_agent(&self) -> Option<&HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&Url> {
        self.inner.proxy()
    }

    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        // Sent even where no answer comes back.
        self.status.store(u16::MAX, Ordering::Relaxed);
        let response = self.inner.send(request);
        let status = self.status.clone();
        async move {
            let response = response.await?;
            status.store(response.status().as_u16(), Ordering::Relaxed);
            Ok(response)
        }
        .boxed()
    }
}
