//! Claude's plan quota, read the way Claude Code reads it.
//!
//! `GET https://api.anthropic.com/api/oauth/usage`, authorised with the OAuth
//! access token Claude Code already holds. **This is not a documented public
//! API** — the path and the `anthropic-beta` header are what the CLI itself uses,
//! and the response already carries codenamed fields for things that are not
//! public. Everything here therefore degrades to "nothing to show" rather than
//! surfacing an error: a status bar is not the place to report that an
//! undocumented endpoint moved.
//!
//! The token is read fresh for each fetch and never stored, never logged, and
//! never written anywhere. The buffers this module reads it into, and the
//! copies it makes, are wiped when the fetch lets go of them; what the OS, the
//! JSON parser and the HTTP stack copy along the way is beyond its reach.
//!
//! For a project on a remote host the token is the one Claude Code holds on
//! that host, read through the project's [`CommandHost`]: the agents there
//! spend that account, so this machine's would be the wrong one to show.

use i18n::mark;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request};
use serde::Deserialize;
use util::command::{CommandHost, Stdio};
use zeroize::Zeroizing;

use crate::usage_http::{NoReply, capped_body};
use crate::usage_parts::machine_variable;
use crate::{
    Failure, FailureKind, Reading, UsageWindow, claude_credits,
    claude_holds::{self, ClaudeHolds},
    claude_plan, claude_reply,
    claude_reset_read::AskGrants,
    claude_version::ClaudeVersion,
    usage_keychain::KeychainPrompts,
};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub(crate) const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Client-side statuses that mean "later", not "no": a request timeout and an
/// early-data rejection. They are asked about again as a server error is.
const LATER_STATUSES: [u16; 2] = [408, 425];

/// The environment variables that mean "I am not talking to my subscription".
///
/// Any of these set redirects the CLI at a different endpoint or a different
/// credential, so whatever the subscription's quota says has nothing to do with
/// what the user is spending. Showing it anyway would be showing a number about
/// the wrong account.
pub const RUNTIME_OVERRIDES: [&str; 3] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
];

/// Prints Claude Code's credential file on a remote host, where there is no
/// keychain and the file is the only copy.
///
/// Constant, with nothing spliced in: the config directory reaches it as a
/// variable. A wrapper that runs no login shell (`wsl.exe --exec`) does not
/// load the user's `CLAUDE_CONFIG_DIR`, so the value the project's environment
/// was loaded with is passed along explicitly.
const HOST_CREDENTIALS_SCRIPT: &str = "file=\"${CLAUDE_CONFIG_DIR:-$HOME/.claude}/.credentials.json\"; \
     [ -r \"$file\" ] || exit 3; exec cat -- \"$file\"";

/// The script's answer for "there is no credential file", told apart from a
/// host that could not run it at all.
const NO_CREDENTIALS_FILE_EXIT: i32 = 3;

/// More than any credential file holds. Reading stops here rather than
/// buffering whatever a host sends back.
const MAX_USAGE_BYTES: usize = 1024 * 1024;
const MAX_CREDENTIALS_BYTES: usize = 64 * 1024;

/// Room for the one byte past the limit that tells a file too large from one
/// that fits, plus the 32 bytes `read_to_end` reserves whenever the buffer is
/// full. Without them a file at the limit grows the buffer, and the
/// allocation it leaves holds the file unwiped.
const CREDENTIAL_BUFFER_CAPACITY: usize = MAX_CREDENTIALS_BYTES + 1 + 32;

/// How long a remote host gets to print its credential file. Covers starting
/// a stopped WSL distro, which takes seconds.
const HOST_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a whole read gets: the credentials, then the request. The store
/// asks again only once a read has ended, so one that never ends stops every
/// read after it.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the keychain's prompt is waited for: short of [`READ_TIMEOUT`], so
/// that the file can still serve the read.
const KEYCHAIN_TIMEOUT: Duration = READ_TIMEOUT.saturating_sub(Duration::from_secs(5));

// `security` exits with the low byte of the `OSStatus` it failed with, so these
// are the codes of Apple's `SecBase.h` modulo 256.
/// `errSecItemNotFound`, -25300.
const ITEM_NOT_FOUND: i32 = 44;
/// `errSecInteractionNotAllowed`, -25308: locked, or no prompt may be shown.
const NO_PROMPT_ALLOWED: i32 = 36;
/// `errSecAuthFailed`, -25293.
const AUTHORIZATION_FAILED: i32 = 51;
/// `userCanceledErr`, -128.
const CANCELLED_BY_THE_PERSON: i32 = 128;

/// Why there is nothing to show, when there is nothing to show.
///
/// Carried rather than collapsed to `None` so the indicator's tooltip can say
/// which of these it is. "No quota shown" has several quite different causes and
/// only one of them is worth acting on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// An `ANTHROPIC_*` override is in force.
    RuntimeOverride,
    /// Claude Code has never signed in on the machine that was asked.
    NoCredentials,
    /// The remote host a project lives on could not be asked: it is not
    /// connected, or the command reaching it failed.
    HostUnavailable,
    /// The remote host printed something that is not a credential file:
    /// output from the user's shell startup files, or more than one could
    /// hold. Not proof of being signed out, so it is not said as such.
    CredentialsUnreadable,
    /// The time ran out while this machine's sign-in was still awaited: on
    /// macOS, a keychain prompt nobody answered.
    CredentialsUnanswered,
    /// Signed in, but on a plan with no quota windows to report.
    UnsupportedPlan,
    /// The request, the parse or a local read failed in a way that may pass.
    /// Never carries a token.
    Request(Failure),
    /// The endpoint refused for tempo rather than for cause.
    ///
    /// Separate from [`Self::Request`] because it means something different to
    /// the person reading the tooltip: nothing is misconfigured and nothing is
    /// broken, the account is simply being asked too often — most likely by this
    /// editor and the Claude Code CLI at once, since they share one undocumented
    /// endpoint and one token.
    ///
    /// Carries how long the server asked for, when it said, so the next read
    /// can wait that long instead of guessing.
    RateLimited { retry_after: Option<Duration> },
    /// The endpoint refused the token (401 or 403). Asking again with the same token
    /// gets the same answer, so it names which token, as a fingerprint, for the
    /// next read to tell whether Claude Code has signed in again since.
    Unauthorized(TokenFingerprint),
    /// Refused, and Claude Code cannot renew this sign-in by itself: only
    /// signing in again will do.
    SignInEnded(TokenFingerprint),
    /// The sign-in lacks the scope the usage endpoint asks for.
    MissingScope,
}

fn request_failed(kind: FailureKind, message: &'static str) -> Unavailable {
    Unavailable::Request(Failure::new(kind, message))
}

/// Which token an answer was about, without the token.
///
/// A keyed hash, held in memory and compared, never shown or saved: [`Debug`] prints nothing
/// of it. Enough to tell "the token that was refused" from "a new one".
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TokenFingerprint {
    digest: u64,
    /// The refusal said the token is revoked, which no renewal repairs.
    revoked: bool,
}

impl TokenFingerprint {
    /// Whether both are of one token, whatever was said of it.
    pub(crate) fn same_token(self, other: Self) -> bool {
        self.digest == other.digest
    }

    pub(crate) fn of(token: &str) -> Self {
        use std::hash::{BuildHasher as _, RandomState};
        // One key for the run, so that a fingerprint names a token only here.
        static KEY: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
        Self {
            digest: KEY.hash_one(token),
            revoked: false,
        }
    }
}

impl std::fmt::Debug for TokenFingerprint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TokenFingerprint(..)")
    }
}

/// The parts of Claude Code's credential file this needs.
///
/// Deliberately not `Debug`: a derived `Debug` on a struct holding an access
/// token is one `{:?}` away from putting it in a log.
#[derive(Deserialize)]
struct Credentials {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<OauthCredentials>,
}

#[derive(Deserialize)]
struct OauthCredentials {
    /// Wrapped as it is parsed, so a file that fails to parse further on
    /// still wipes the token it got through.
    #[serde(rename = "accessToken")]
    access_token: Option<Zeroizing<String>>,
    /// Never sent anywhere: only whether there is one is read.
    #[serde(rename = "refreshToken", default)]
    refresh_token: Option<Zeroizing<String>>,
    /// Milliseconds since the epoch. Read loosely, so that a shape this build
    /// does not know costs the expiry and not the sign-in.
    #[serde(rename = "refreshTokenExpiresAt", default)]
    refresh_token_expires_at: Option<serde_json::Value>,
    #[serde(rename = "subscriptionType", default)]
    subscription_type: Option<String>,
    #[serde(rename = "rateLimitTier", default)]
    rate_limit_tier: Option<String>,
}

/// Whether any override is in force, given a way to read the environment.
///
/// Takes a lookup rather than reading `std::env` so this is testable without
/// mutating the process — a test that sets a real environment variable changes it
/// for every other test in the binary.
pub fn runtime_override_present(var: impl Fn(&str) -> Option<String>) -> bool {
    RUNTIME_OVERRIDES.iter().any(|key| {
        var(key)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    })
}

/// Whether this plan reports quota windows at all.
///
/// Free and unauthenticated plans have none, and asking for them yields an empty
/// list that would render as an icon with nothing beside it.
fn plan_is_supported(oauth: &OauthCredentials) -> bool {
    let subscription = oauth
        .subscription_type
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !subscription.is_empty() && subscription != "free" && subscription != "none" {
        return true;
    }

    let tier = oauth
        .rate_limit_tier
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    ["claude", "max", "pro", "team", "enterprise"]
        .iter()
        .any(|known| tier.contains(known))
}

/// Turns the response body into windows.
///
/// Every field is optional and a row missing its `percent` is skipped rather than
/// failing the whole parse: this endpoint is undocumented and already carries
/// fields for unreleased features, so one unfamiliar row must not cost the rows
/// beside it.
///
/// **`is_active` is deliberately not consulted.** It marks which window is
/// currently binding, not which to display — on a real account only the session
/// window is active while all three are shown. Filtering on it would render one
/// window where three belong, and a test written from the same misreading would
/// agree.
pub fn parse_windows(body: &str) -> Result<Vec<UsageWindow>, Unavailable> {
    parse_reading(body).map(|reading| reading.windows)
}

/// [`parse_windows`] with the money the reply states beside them.
pub(crate) fn parse_reading(body: &str) -> Result<Reading, Unavailable> {
    let unreadable = |_| {
        request_failed(
            FailureKind::Parse,
            mark("the usage response could not be read"),
        )
    };
    let reply: serde_json::Value = serde_json::from_str(body).map_err(unreadable)?;
    if !reply.is_object() {
        return Err(request_failed(
            FailureKind::Parse,
            mark("the usage response could not be read"),
        ));
    }

    let mut windows = claude_reply::limit_windows(&reply);
    claude_reply::add_windows(&reply, &mut windows);

    Ok(Reading {
        windows,
        plan: None,
        balance: claude_credits::balance(&reply),
        ..Reading::default()
    })
}

/// Said for a keychain that is locked where there is no file to read instead.
/// Short: it shares a panel row with the agent's name.
const KEYCHAIN_LOCKED: &str = mark("the keychain is locked");

/// What the keychain gave for Claude Code's item.
enum Keychain {
    Holds(Credentials),
    Empty,
    /// It could not show its prompt, so nobody has said no, and whether it
    /// has the item is not known either.
    Locked,
    /// It has the item, or cannot say, and did not give it: its prompt was
    /// refused or left unanswered.
    Refused,
}

/// Reads what `security` exited with and printed.
fn keychain_answer(code: Option<i32>, stdout: &[u8]) -> Keychain {
    match code {
        Some(0) => serde_json::from_slice(stdout).map_or(Keychain::Empty, Keychain::Holds),
        // There is no such item, or `security` did not run to an end.
        Some(ITEM_NOT_FOUND) | None => Keychain::Empty,
        Some(NO_PROMPT_ALLOWED) => Keychain::Locked,
        Some(AUTHORIZATION_FAILED | CANCELLED_BY_THE_PERSON) => Keychain::Refused,
        // A code nobody has named counts as a no, so that it cannot raise a
        // prompt at every read.
        Some(_) => Keychain::Refused,
    }
}

/// The credentials to use: the keychain's, else those of the file.
fn kept_credentials(
    keychain: Keychain,
    file: Option<Credentials>,
) -> Result<Credentials, Unavailable> {
    match keychain {
        Keychain::Holds(credentials) => Ok(credentials),
        Keychain::Empty => file.ok_or(Unavailable::NoCredentials),
        // A failure that passes, and not a sign-out: the numbers on screen stay
        // and the next read asks again.
        Keychain::Locked => {
            file.ok_or_else(|| request_failed(FailureKind::KeychainUnavailable, KEYCHAIN_LOCKED))
        }
        Keychain::Refused => file.ok_or(Unavailable::CredentialsUnanswered),
    }
}

/// Reads Claude Code's credentials, without holding on to them.
///
/// macOS keeps them in the keychain as a *generic* password, which the editor's
/// own `read_credentials` cannot reach — that reads internet passwords keyed by
/// server URL, a different keychain class. So this asks `security`, the same way
/// Claude Code's own tooling does. Every other platform, and macOS when the
/// keychain gives nothing, falls back to the file.
async fn read_credentials(
    executor: &BackgroundExecutor,
    home: Option<&Path>,
    own_home: &Path,
    prompts: &KeychainPrompts,
) -> Result<Credentials, Unavailable> {
    let ask = || async {
        let moved =
            machine_variable("CLAUDE_CONFIG_DIR").and_then(agent_toolkit::accounts::home_named);
        let service = agent_toolkit::accounts::claude_keychain_service(home.or(moved.as_deref()));
        let answer = async {
            let (code, stdout) = prompts.security(executor, service).await;
            keychain_answer(code, &stdout)
        };
        let unanswered = async {
            executor.timer(KEYCHAIN_TIMEOUT).await;
            Keychain::Refused
        };
        smol::future::or(answer, unanswered).await
    };
    // A no is remembered even where the file serves, and while it is the
    // keychain is not asked.
    let keychain = prompts
        .ask(home, own_home, executor, ask, |keychain| {
            matches!(keychain, Keychain::Refused)
        })
        .await
        .unwrap_or(Keychain::Refused);

    if matches!(keychain, Keychain::Holds(_)) {
        return kept_credentials(keychain, None);
    }

    let path = home.unwrap_or(own_home).join(".credentials.json");
    let file = executor
        .spawn(async move {
            let contents = Zeroizing::new(smol::fs::read(path).await.ok()?);
            serde_json::from_slice::<Credentials>(&contents).ok()
        })
        .await;
    kept_credentials(keychain, file)
}

/// The whole path: eligibility, credentials, request, parse.
///
/// `home` is the config home of an account kept by Zode, or `None` for the one
/// Claude Code uses by itself, which is at `own_home`. Overrides in this process's environment are
/// cleared for a session run under such an account, so they do not count.
///
/// Ordered so the cheapest disqualification runs first — an override means the
/// credentials are never read at all, which is the right outcome for a user who
/// has pointed their CLI somewhere else.
///
/// `holds` is what may stand in for the request, `None` for the app's own.
/// `resets` is given for the account in use, whose reset grants may be asked for
/// too.
pub(crate) async fn fetch(
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    home: Option<&Path>,
    own_home: &Path,
    holds: Option<&ClaudeHolds>,
    prompts: &KeychainPrompts,
    resets: Option<AskResets>,
) -> Result<Reading, Unavailable> {
    let variable = |key: &str| machine_variable(key).and_then(|value| value.into_string().ok());
    if home.is_none() && runtime_override_present(variable) {
        return Err(Unavailable::RuntimeOverride);
    }
    let holds = holds.cloned().unwrap_or_else(ClaudeHolds::of_the_app);
    // Before the sign-in is read, which may raise a prompt for nothing.
    if holds.is_switched_off() {
        return Err(claude_holds::switched_off());
    }
    let held_as = home.unwrap_or(own_home).to_string_lossy().into_owned();
    let grants = resets.map(|resets| AskGrants {
        explicit: resets.explicit,
        version: resets.version,
        executor: executor.clone(),
        until: executor.now() + READ_TIMEOUT,
    });

    read_then_ask(
        &executor,
        read_credentials(&executor, home, own_home, prompts),
        |credentials| ask_for(credentials, http_client, &holds, &held_as, grants),
    )
    .await
}

/// How the read of the account in use asks for its reset grants.
#[derive(Default)]
pub(crate) struct AskResets {
    /// Whatever is used, as a person asked.
    pub(crate) explicit: bool,
    pub(crate) version: ClaudeVersion,
}

/// Claude Code's token under `home`, with which a reset is used. As for
/// [`fetch`], there is none under an override.
pub(crate) async fn token_in(
    executor: &BackgroundExecutor,
    home: Option<&Path>,
    own_home: &Path,
    prompts: &KeychainPrompts,
) -> Result<Zeroizing<String>, Unavailable> {
    let variable = |key: &str| machine_variable(key).and_then(|value| value.into_string().ok());
    if home.is_none() && runtime_override_present(variable) {
        return Err(Unavailable::RuntimeOverride);
    }
    access_token(read_credentials(executor, home, own_home, prompts).await?)
}

/// [`ask_for`] without the reset grants, as of any account but the one in use.
async fn ask_with(
    credentials: Credentials,
    http_client: Arc<dyn HttpClient>,
    holds: &ClaudeHolds,
    held_as: &str,
) -> Result<Reading, Unavailable> {
    ask_for(credentials, http_client, holds, held_as, None).await
}

/// Asks for the quota with the sign-in in `credentials`, whose home the holds
/// know as `held_as`, and with `grants` for what the account holds of resets.
async fn ask_for(
    credentials: Credentials,
    http_client: Arc<dyn HttpClient>,
    holds: &ClaudeHolds,
    held_as: &str,
    grants: Option<AskGrants>,
) -> Result<Reading, Unavailable> {
    let renewable = can_be_renewed(&credentials, Utc::now());
    // Of the sign-in and not of the reply, so read before the token takes it.
    let plan = credentials.oauth.as_ref().and_then(|oauth| {
        claude_plan::plan(
            oauth.subscription_type.as_deref(),
            oauth.rate_limit_tier.as_deref(),
        )
    });
    let token = access_token(credentials)?;
    let request = async {
        let reading = fetch_with_token(http_client.clone(), &token).await?;
        Ok(match &grants {
            Some(grants) => {
                grants
                    .beside(reading, &http_client, &token, holds, held_as)
                    .await
            }
            None => reading,
        })
    };
    let answer = holds
        .admit_for(
            held_as,
            TokenFingerprint::of(&token),
            grants.is_some(),
            request,
        )
        .await;
    // Debug, not warn: the store warns once when the reads start failing, back
    // off or stop, rather than at every read for as long as they do.
    if let Err(reason) = &answer {
        log::debug!("claude usage: no read ({reason:?})");
    }
    match answer {
        Err(Unavailable::Unauthorized(token)) if !renewable || token.revoked => {
            Err(Unavailable::SignInEnded(token))
        }
        answer => answer.map(|reading| Reading { plan, ..reading }),
    }
}

/// Whether Claude Code can renew this sign-in by itself the next time it runs.
/// Its own test: there is a refresh token and it has not expired.
fn can_be_renewed(credentials: &Credentials, now: DateTime<Utc>) -> bool {
    credentials.oauth.as_ref().is_some_and(|oauth| {
        oauth
            .refresh_token
            .as_ref()
            .is_some_and(|token| !token.trim().is_empty())
            && oauth
                .refresh_token_expires_at
                .as_ref()
                .and_then(serde_json::Value::as_f64)
                .is_none_or(|expires_at| expires_at > now.timestamp_millis() as f64)
    })
}

/// Reads the credentials and then asks with them, within [`READ_TIMEOUT`].
async fn read_then_ask<Asked>(
    executor: &BackgroundExecutor,
    credentials: impl Future<Output = Result<Credentials, Unavailable>>,
    ask: impl FnOnce(Credentials) -> Asked,
) -> Result<Reading, Unavailable>
where
    Asked: Future<Output = Result<Reading, Unavailable>>,
{
    // Atomic because the read runs on the background executor.
    let signed_in = AtomicBool::new(false);
    let read = async {
        let credentials = credentials.await?;
        signed_in.store(true, Ordering::Relaxed);
        ask(credentials).await
    };
    within_deadline(executor, read, || {
        if signed_in.load(Ordering::Relaxed) {
            timed_out()
        } else {
            Unavailable::CredentialsUnanswered
        }
    })
    .await
}

fn timed_out() -> Unavailable {
    request_failed(FailureKind::Network, mark("the usage read timed out"))
}

/// [`fetch`] for the account Claude Code is signed into on `host`, reached
/// over `connection`: the holds go by that, since two hosts may share a name.
///
/// Never falls back to this machine's keychain or file: a remote host that
/// cannot be read shows nothing, because this machine's numbers would be
/// another account's.
pub(crate) async fn fetch_on_host(
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    host: Arc<dyn CommandHost>,
    connection: &str,
    holds: Option<&ClaudeHolds>,
) -> Result<Reading, Unavailable> {
    if runtime_override_present(|key| host.environment_variable(key)) {
        return Err(Unavailable::RuntimeOverride);
    }
    let holds = holds.cloned().unwrap_or_else(ClaudeHolds::of_the_app);
    if holds.is_switched_off() {
        return Err(claude_holds::switched_off());
    }
    // No path of this machine's can be mistaken for it.
    let held_as = format!(
        "host://{connection}/{}",
        host.environment_variable("CLAUDE_CONFIG_DIR")
            .unwrap_or_default()
    );

    let read = async {
        let deadline = async {
            executor.timer(HOST_READ_TIMEOUT).await;
            log::warn!("claude usage: the project's host did not print its credentials in time");
            Err(Unavailable::HostUnavailable)
        };
        let credentials =
            smol::future::or(read_credentials_on_host(host.as_ref()), deadline).await?;
        ask_with(credentials, http_client, &holds, &held_as).await
    };
    within_deadline(&executor, read, timed_out).await
}

/// Bounds `read` by [`READ_TIMEOUT`]. Giving up drops it, which also stops the
/// command it may be waiting on.
async fn within_deadline(
    executor: &BackgroundExecutor,
    read: impl std::future::Future<Output = Result<Reading, Unavailable>>,
    given_up: impl FnOnce() -> Unavailable,
) -> Result<Reading, Unavailable> {
    let timeout = async {
        executor.timer(READ_TIMEOUT).await;
        Err(given_up())
    };
    smol::future::or(read, timeout).await
}

/// The token in `credentials`, once the plan is known to have quota windows.
fn access_token(credentials: Credentials) -> Result<Zeroizing<String>, Unavailable> {
    let oauth = credentials.oauth.ok_or(Unavailable::NoCredentials)?;
    if !plan_is_supported(&oauth) {
        return Err(Unavailable::UnsupportedPlan);
    }
    oauth
        .access_token
        .filter(|token| !token.trim().is_empty())
        .ok_or(Unavailable::NoCredentials)
}

/// Claude Code's credential file on `host`, printed by
/// [`HOST_CREDENTIALS_SCRIPT`] and held in memory only.
async fn read_credentials_on_host(host: &dyn CommandHost) -> Result<Credentials, Unavailable> {
    let host_name = host
        .remote_name()
        .unwrap_or_else(|| "this machine".to_string());
    let config_dir = host
        .environment_variable("CLAUDE_CONFIG_DIR")
        .filter(|directory| !directory.trim().is_empty());
    let env: Vec<(&str, &str)> = config_dir
        .as_deref()
        .map(|directory| ("CLAUDE_CONFIG_DIR", directory))
        .into_iter()
        .collect();

    let unavailable = |what: &str, error: &dyn std::fmt::Display| {
        log::warn!("claude usage: {what} on {host_name}: {error:#}");
        Unavailable::HostUnavailable
    };
    let mut command = host
        .command("sh", &["-c", HOST_CREDENTIALS_SCRIPT], &env, None)
        .map_err(|error| unavailable("the credentials could not be read", &error))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| unavailable("the credential read would not start", &error))?;

    let mut contents = credential_buffer();
    let read = match child.stdout.take() {
        Some(stdout) => read_bounded(stdout, &mut contents).await,
        None => Ok(0),
    };
    let too_large = contents.len() > MAX_CREDENTIALS_BYTES;
    if read.is_err() || too_large {
        if let Err(error) = child.kill() {
            log::debug!("claude usage: could not stop the credential read on {host_name}: {error}");
        }
    }
    let status = child
        .status()
        .await
        .map_err(|error| unavailable("the credential read could not be awaited", &error))?;

    if let Err(error) = read {
        return Err(unavailable("the credentials could not be read", &error));
    }
    if too_large {
        log::warn!("claude usage: the credential file on {host_name} is too large to be one");
        return Err(Unavailable::CredentialsUnreadable);
    }
    match status.code() {
        Some(0) => {}
        Some(NO_CREDENTIALS_FILE_EXIT) => return Err(Unavailable::NoCredentials),
        _ => return Err(unavailable("the credential read failed", &status)),
    }
    // The parser's error is dropped unread: it quotes the value it choked on,
    // which can be the token.
    serde_json::from_slice::<Credentials>(&contents).map_err(|_| {
        log::warn!("claude usage: the credential file on {host_name} could not be parsed");
        Unavailable::CredentialsUnreadable
    })
}

/// What a remote host's credential file is read into.
fn credential_buffer() -> Zeroizing<Vec<u8>> {
    Zeroizing::new(Vec::with_capacity(CREDENTIAL_BUFFER_CAPACITY))
}

/// Reads at most one byte more than [`MAX_CREDENTIALS_BYTES`], so a caller can
/// tell a file that fits from one that does not.
async fn read_bounded(
    reader: impl futures::AsyncRead + Unpin,
    contents: &mut Vec<u8>,
) -> std::io::Result<usize> {
    futures::AsyncReadExt::take(reader, MAX_CREDENTIALS_BYTES as u64 + 1)
        .read_to_end(contents)
        .await
}

/// The request half of [`fetch`], with the credential already in hand.
///
/// One request, whatever comes back: what passes by itself is asked about
/// again by the store's retry timer, and the switch to another account, which
/// has no timer, tries once more itself. A 429 least of all is asked twice, since
/// this endpoint limits on *burst* rather than on volume -- ten requests back
/// to back are refused where the same ten spread out are not -- and
/// [`ClaudeHolds`] says when the next may be made.
///
/// Split out so a test can drive it: `fetch` reads the OS keychain and the
/// user's home directory, neither of which a test can stub.
pub(crate) async fn fetch_with_token(
    http_client: Arc<dyn HttpClient>,
    token: &str,
) -> Result<Reading, Unavailable> {
    let authorization = Zeroizing::new(format!("Bearer {token}"));
    let Ok(mut authorization) = http_client::http::HeaderValue::from_str(&authorization) else {
        return Err(request_failed(
            FailureKind::Unknown,
            mark("the access token is not a valid header"),
        ));
    };
    // Keeps the token out of any header dump the HTTP layer logs.
    authorization.set_sensitive(true);
    let request = Request::builder()
        .uri(USAGE_URL)
        .header("Accept", "application/json")
        .header("Authorization", authorization)
        .header("anthropic-beta", OAUTH_BETA)
        // A redirect would carry the token to wherever it points.
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::default())
        .map_err(|_| {
            request_failed(
                FailureKind::Unknown,
                mark("the usage request could not be built"),
            )
        })?;

    let mut response = http_client.send(request).await.map_err(|_| {
        request_failed(
            FailureKind::Network,
            mark("the usage endpoint could not be reached"),
        )
    })?;

    let status = response.status();
    if !status.is_success() {
        // The status, never the body's words: an error body from an
        // authenticated endpoint is exactly the sort of thing that echoes a
        // credential back.
        let answered = format!("the usage endpoint answered {}", status.as_u16());
        return Err(match status.as_u16() {
            429 => Unavailable::RateLimited {
                retry_after: retry_after(&response),
            },
            401 | 403 => refusal(&mut response, token).await,
            code if status.is_server_error() || LATER_STATUSES.contains(&code) => {
                Unavailable::Request(
                    Failure::new(FailureKind::Server, answered)
                        .retry_after(retry_after(&response), Utc::now()),
                )
            }
            _ => Unavailable::Request(Failure::new(FailureKind::UsageUnavailable, answered)),
        });
    }

    let body = capped_body(response.body_mut(), MAX_USAGE_BYTES)
        .await
        .map_err(|no_reply| {
            let kind = match no_reply {
                NoReply::TooLarge => FailureKind::Parse,
                NoReply::TimedOut | NoReply::Unreachable => FailureKind::Network,
            };
            request_failed(kind, mark("the usage response could not be read"))
        })?;
    parse_reading(&String::from_utf8_lossy(&body))
}

/// More than enough of a refusal to find the two words looked for in it.
const MAX_REFUSAL_BYTES: u64 = 4 * 1024;

/// What a 401 or 403 refused. The body is searched and dropped, never kept:
/// it can echo the credential.
async fn refusal(response: &mut http_client::Response<AsyncBody>, token: &str) -> Unavailable {
    let status = response.status().as_u16();
    let mut body = Zeroizing::new(Vec::new());
    let read = futures::AsyncReadExt::take(response.body_mut(), MAX_REFUSAL_BYTES)
        .read_to_end(&mut body)
        .await;
    if let Err(error) = read {
        log::debug!("claude usage: the body of a {status} could not be read: {error}");
    }
    let body = Zeroizing::new(String::from_utf8_lossy(&body).to_lowercase());
    if status == 403 && body.contains("user:profile") {
        return Unavailable::MissingScope;
    }
    Unavailable::Unauthorized(TokenFingerprint {
        revoked: body.contains("revoked"),
        ..TokenFingerprint::of(token)
    })
}

/// The wait `response`'s `Retry-After` names, counted from now.
pub(crate) fn retry_after<T>(response: &http_client::Response<T>) -> Option<Duration> {
    let value = response.headers().get("retry-after")?.to_str().ok()?;
    crate::retry_after::parse(value, Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Outcome;
    use crate::WindowKind;

    #[test]
    fn an_account_of_its_own_has_a_keychain_item_of_its_own() {
        assert_eq!(
            agent_toolkit::accounts::claude_keychain_service(None),
            "Claude Code-credentials"
        );
        // printf %s /tmp/claude-work | shasum -a 256
        assert_eq!(
            agent_toolkit::accounts::claude_keychain_service(Some(Path::new("/tmp/claude-work"))),
            "Claude Code-credentials-bfc1769a"
        );
    }

    #[gpui::test]
    async fn an_accounts_credentials_come_from_its_own_home(cx: &mut gpui::TestAppContext) {
        if cfg!(target_os = "macos") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        cx.executor().allow_parking();
        assert_eq!(
            read_credentials(
                &cx.executor(),
                Some(home.path()),
                home.path(),
                &KeychainPrompts::default()
            )
            .await
            .err(),
            Some(Unavailable::NoCredentials),
            "an account that is signed out never reads as another"
        );
        std::fs::write(
            home.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"of-the-account","subscriptionType":"max"}}"#,
        )
        .unwrap();
        let credentials = read_credentials(
            &cx.executor(),
            Some(home.path()),
            home.path(),
            &KeychainPrompts::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            credentials.oauth.unwrap().access_token.unwrap().as_str(),
            "of-the-account"
        );
    }

    use futures::{FutureExt as _, StreamExt as _};
    use http_client::{FakeHttpClient, Response};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A client that answers a scripted list of statuses in order, then repeats
    /// the last one, and counts how many times it was asked.
    fn scripted(
        statuses: Vec<u16>,
        retry_after: Option<&'static str>,
    ) -> (Arc<dyn HttpClient>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let client = FakeHttpClient::create(move |_| {
            let index = seen.fetch_add(1, Ordering::SeqCst);
            let status = *statuses.get(index).unwrap_or(statuses.last().unwrap());
            async move {
                let mut builder = Response::builder().status(status);
                if let Some(value) = retry_after {
                    builder = builder.header("retry-after", value);
                }
                let body = if status == 200 {
                    // Well-formed and empty: zero windows is a valid answer, so
                    // this proves the success path without pinning the payload.
                    r#"{"limits": []}"#.to_string()
                } else {
                    String::new()
                };
                Ok(builder.body(body.into()).unwrap())
            }
        });
        (client as Arc<dyn HttpClient>, calls)
    }

    /// The bug this closes: one transient 429 used to leave the indicator blank
    /// until the next poll.
    #[gpui::test]
    async fn a_429_is_not_retried_even_when_the_next_ask_would_have_worked(
        _cx: &mut gpui::TestAppContext,
    ) {
        // Scripted to succeed on a second ask, to prove the second ask is not
        // made. This endpoint refuses bursts rather than volume -- ten requests
        // back to back are refused where the same ten spread out are not -- so a
        // retry a second later is the burst, and it kept the limit engaged
        // instead of riding it out.
        let (client, calls) = scripted(vec![429, 200], None);
        assert_eq!(
            fetch_with_token(client, "t").await,
            Err(Unavailable::RateLimited { retry_after: None }),
            "the first refusal is the answer"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one refusal must cost one request, not three"
        );
    }

    #[gpui::test]
    async fn a_429_that_never_clears_reports_rate_limiting_and_stops(
        _cx: &mut gpui::TestAppContext,
    ) {
        let (client, calls) = scripted(vec![429], None);
        assert_eq!(
            fetch_with_token(client, "t").await,
            Err(Unavailable::RateLimited { retry_after: None }),
            "the reason must say it is tempo, not a bare status code"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "asking again is what spends the limit it is waiting on"
        );
    }

    /// One read is one request: what passes by itself is the retry timer's to
    /// ask about again, and three attempts inside each of its reads would be
    /// three times the requests.
    #[gpui::test]
    async fn a_server_error_and_an_auth_error_cost_one_request_each(
        _cx: &mut gpui::TestAppContext,
    ) {
        let (client, calls) = scripted(vec![503, 200], None);
        let failed = fetch_with_token(client, "t").await;
        assert_eq!(Outcome::from(failed).kept(), Some(FailureKind::Server));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let (client, calls) = scripted(vec![401], None);
        assert_eq!(
            fetch_with_token(client, "t").await,
            Err(Unavailable::Unauthorized(TokenFingerprint::of("t")))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "401 must not be retried");
    }

    /// The wait the server asks for is carried out, so the next read can honour
    /// it rather than guess.
    #[gpui::test]
    async fn a_429_carries_the_wait_the_server_asked_for(_cx: &mut gpui::TestAppContext) {
        let (client, calls) = scripted(vec![429], Some("120"));
        assert_eq!(
            fetch_with_token(client, "t").await,
            Err(Unavailable::RateLimited {
                retry_after: Some(Duration::from_secs(120))
            })
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A token the endpoint already refused is not sent again, whoever asks; a
    /// new one is.
    #[gpui::test]
    async fn a_refused_token_is_not_sent_again(_cx: &mut gpui::TestAppContext) {
        let (client, calls) = scripted(vec![401, 200], None);
        let holds = ClaudeHolds::default();
        let refused = Err(Unavailable::Unauthorized(TokenFingerprint::of("old-token")));
        for (token, expected, sent) in [
            ("old-token", Some(&refused), 1),
            ("old-token", Some(&refused), 1),
            ("new-token", None, 2),
        ] {
            let request = fetch_with_token(client.clone(), token);
            let answer = holds
                .admit("home", TokenFingerprint::of(token), request)
                .await;
            match expected {
                Some(expected) => assert_eq!(&answer, expected, "{token}"),
                None => assert!(answer.is_ok(), "{answer:?}"),
            }
            assert_eq!(calls.load(Ordering::SeqCst), sent, "{token}");
        }
    }

    #[test]
    fn a_fingerprint_is_keyed_and_so_not_the_plain_hash_of_its_token() {
        use std::hash::Hasher as _;
        let mut plain = std::hash::DefaultHasher::new();
        plain.write(b"made-up-token");
        assert!(TokenFingerprint::of("made-up-token").digest != plain.finish());
        assert_eq!(
            TokenFingerprint::of("made-up-token"),
            TokenFingerprint::of("made-up-token"),
            "one key for the whole run"
        );
    }

    #[test]
    fn a_fingerprint_shows_nothing_of_its_token() {
        let fingerprint = TokenFingerprint::of(REMOTE_TOKEN_FOR_EVERY_PLATFORM);
        assert_eq!(format!("{fingerprint:?}"), "TokenFingerprint(..)");
        assert_ne!(fingerprint, TokenFingerprint::of("another-token"));
    }

    /// 408 and 425 read as client errors but mean "later", not "no", so they
    /// are failures the retry timer takes up, as a server error is.
    #[gpui::test]
    async fn a_timeout_or_early_data_rejection_is_one_request_and_passes_by_itself(
        _cx: &mut gpui::TestAppContext,
    ) {
        for status in [408, 425] {
            let (client, calls) = scripted(vec![status, 200], None);
            let failed = fetch_with_token(client, "t").await;
            assert_eq!(
                Outcome::from(failed).kept(),
                Some(FailureKind::Server),
                "{status}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{status}");
        }

        for status in [400u16, 401, 403, 404] {
            let (client, calls) = scripted(vec![status], None);
            assert!(fetch_with_token(client, "t").await.is_err());
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "{status} must be asked once"
            );
        }
    }

    #[gpui::test]
    async fn a_server_error_keeps_the_wait_it_names_capped_at_a_day(
        _cx: &mut gpui::TestAppContext,
    ) {
        for (value, seconds) in [("600", 600), ("999999999", 86_400)] {
            let (client, calls) = scripted(vec![503], Some(value));
            let before = Utc::now();
            let failed = fetch_with_token(client, "t").await;
            let Outcome::Keep(failure) = Outcome::from(failed) else {
                panic!("a server error keeps");
            };
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            let retry_at = failure.retry_at.expect("the server named a wait");
            let wait = chrono::TimeDelta::seconds(seconds);
            assert!(retry_at >= before + wait && retry_at <= Utc::now() + wait);
        }
    }

    /// A sign-in as Claude Code saves it, `extra` being its other fields.
    fn signed_in_with(extra: &str) -> Credentials {
        serde_json::from_str(&format!(
            r#"{{"claudeAiOauth":{{"accessToken":"t","subscriptionType":"max"{extra}}}}}"#
        ))
        .unwrap_or_else(|_| panic!("a credential file"))
    }

    const RENEWABLE: &str = r#","refreshToken":"r""#;

    /// The plan is the sign-in's and the money is the reply's, and both are
    /// still there when a young answer is given again.
    #[gpui::test]
    async fn a_reading_carries_the_sign_in_s_plan_and_the_reply_s_money(
        _cx: &mut gpui::TestAppContext,
    ) {
        let (client, calls) = answering(
            200,
            r#"{"limits": [], "spend": {"enabled": true,
                "balance": {"amount_minor": 420, "currency": "USD", "exponent": 2}}}"#,
        );
        let holds = ClaudeHolds::default();
        for _ in 0..2 {
            let credentials = signed_in_with(r#","rateLimitTier":"default_claude_max_5x""#);
            let reading = ask_with(credentials, client.clone(), &holds, "home")
                .await
                .expect("a reading");
            assert_eq!(reading.plan, Some("max_5x".into()));
            assert!(
                matches!(&reading.balance, Some(crate::Balance::Money(money)) if money.minor == 420),
                "{:?}",
                reading.balance
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A client that answers every request with `status` and `body`, and
    /// counts them.
    fn answering(status: u16, body: &'static str) -> (Arc<dyn HttpClient>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let client = FakeHttpClient::create(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(Response::builder()
                    .status(status)
                    .body(body.to_string().into())
                    .unwrap())
            }
        });
        (client as Arc<dyn HttpClient>, calls)
    }

    /// An answer with no windows for the sign-ins these tests make.
    fn no_windows_under_max() -> crate::Reading {
        crate::Reading {
            plan: Some("max".into()),
            ..Vec::new().into()
        }
    }

    async fn refusal_of(
        credentials: Credentials,
        status: u16,
        body: &'static str,
        _cx: &mut gpui::TestAppContext,
    ) -> Result<crate::Reading, Unavailable> {
        let (client, _) = answering(status, body);
        ask_with(credentials, client, &ClaudeHolds::default(), "home").await
    }

    #[gpui::test]
    async fn a_refused_token_waits_for_claude_code_while_the_sign_in_can_be_renewed(
        cx: &mut gpui::TestAppContext,
    ) {
        let later = (Utc::now() + chrono::Duration::days(1)).timestamp_millis();
        let unexpired = format!(r#"{RENEWABLE},"refreshTokenExpiresAt":{later}"#);
        for extra in [RENEWABLE, unexpired.as_str()] {
            for status in [401, 403] {
                assert_eq!(
                    refusal_of(signed_in_with(extra), status, "", cx).await,
                    Err(Unavailable::Unauthorized(TokenFingerprint::of("t"))),
                    "{status} with {extra}"
                );
            }
        }
    }

    #[gpui::test]
    async fn a_refused_token_nothing_can_renew_ends_the_sign_in(cx: &mut gpui::TestAppContext) {
        let earlier = (Utc::now() - chrono::Duration::days(1)).timestamp_millis();
        let expired = format!(r#"{RENEWABLE},"refreshTokenExpiresAt":{earlier}"#);
        for extra in ["", r#","refreshToken":"""#, expired.as_str()] {
            for status in [401, 403] {
                let refused = refusal_of(signed_in_with(extra), status, "", cx).await;
                let outcome = Outcome::from(refused);
                assert_eq!(
                    outcome.cleared(),
                    Some(FailureKind::MissingCredentials),
                    "{status} with {extra}"
                );
            }
        }
    }

    #[gpui::test]
    async fn a_revoked_token_ends_the_sign_in_and_stays_so_when_not_sent_again(
        _cx: &mut gpui::TestAppContext,
    ) {
        let (client, calls) = answering(403, r#"{"error":{"message":"OAuth token revoked."}}"#);
        let holds = ClaudeHolds::default();
        let first = ask_with(signed_in_with(RENEWABLE), client.clone(), &holds, "home").await;
        let Err(Unavailable::SignInEnded(token)) = first else {
            panic!("a revoked token cannot be renewed: {first:?}");
        };

        let again = ask_with(signed_in_with(RENEWABLE), client, &holds, "home").await;
        assert_eq!(again, Err(Unavailable::SignInEnded(token)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[gpui::test]
    async fn a_token_without_the_profile_scope_says_so(cx: &mut gpui::TestAppContext) {
        let body = r#"{"error":{"message":"missing scope user:profile"}}"#;
        assert_eq!(
            refusal_of(signed_in_with(RENEWABLE), 403, body, cx).await,
            Err(Unavailable::MissingScope)
        );
    }

    #[gpui::test]
    async fn each_failed_request_names_its_kind(cx: &mut gpui::TestAppContext) {
        for (status, body, kind) in [
            (500, "", FailureKind::Server),
            (404, "", FailureKind::UsageUnavailable),
            (200, "<html>", FailureKind::Parse),
        ] {
            let failed = refusal_of(signed_in_with(RENEWABLE), status, body, cx).await;
            assert_eq!(Outcome::from(failed).kept(), Some(kind), "{status}");
        }
        let unreachable = FakeHttpClient::create(|_| async { Err(anyhow::anyhow!("offline")) });
        let failed = ask_with(
            signed_in_with(RENEWABLE),
            unreachable,
            &ClaudeHolds::default(),
            "home",
        )
        .await;
        assert_eq!(Outcome::from(failed).kept(), Some(FailureKind::Network));
    }

    #[test]
    fn each_reason_there_is_no_reading_has_its_kind() {
        use FailureKind as Kind;
        let outcome = |unavailable| Outcome::from(Err::<Vec<UsageWindow>, _>(unavailable));
        for (unavailable, kind) in [
            (Unavailable::NoCredentials, Kind::MissingCredentials),
            (Unavailable::UnsupportedPlan, Kind::NoSubscription),
            (Unavailable::RuntimeOverride, Kind::UsageUnavailable),
            (
                Unavailable::SignInEnded(TokenFingerprint::of("t")),
                Kind::MissingCredentials,
            ),
        ] {
            assert_eq!(
                outcome(unavailable.clone()).cleared(),
                Some(kind),
                "{unavailable:?}"
            );
        }
        for (unavailable, kind) in [
            (
                Unavailable::Unauthorized(TokenFingerprint::of("t")),
                Kind::StaleToken,
            ),
            (Unavailable::MissingScope, Kind::MissingScope),
            (Unavailable::HostUnavailable, Kind::Network),
            (
                Unavailable::CredentialsUnanswered,
                Kind::KeychainUnavailable,
            ),
            (
                Unavailable::CredentialsUnreadable,
                Kind::KeychainUnavailable,
            ),
        ] {
            assert_eq!(
                outcome(unavailable.clone()).kept(),
                Some(kind),
                "{unavailable:?}"
            );
        }
    }

    #[test]
    fn an_api_key_and_a_named_wait_are_said_on_the_failure() {
        let Outcome::Clear(billed) =
            Outcome::from(Err::<Vec<UsageWindow>, _>(Unavailable::RuntimeOverride))
        else {
            panic!("an override clears");
        };
        assert!(billed.api_key_billing);

        let before = Utc::now();
        let Outcome::Keep(limited) =
            Outcome::from(Err::<Vec<UsageWindow>, _>(Unavailable::RateLimited {
                retry_after: Some(Duration::from_secs(120)),
            }))
        else {
            panic!("a rate limit keeps");
        };
        assert_eq!(limited.kind, FailureKind::RateLimited);
        let wait = limited.retry_at.expect("the server named a wait") - before;
        assert!(
            (120..=121).contains(&wait.num_seconds()),
            "{wait} is not the two minutes asked for"
        );
    }

    #[test]
    fn retry_after_reads_seconds_or_a_date() {
        let with = |value: &str| {
            let response = Response::builder()
                .status(429)
                .header("retry-after", value)
                .body(())
                .unwrap();
            retry_after(&response)
        };
        assert_eq!(with("2"), Some(Duration::from_secs(2)));
        assert_eq!(with("  3 "), Some(Duration::from_secs(3)));
        let soon = (Utc::now() + chrono::TimeDelta::seconds(120))
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        let wait = with(&soon).expect("a date is read").as_secs();
        assert!((118..=120).contains(&wait), "{wait}");
        for none in ["Wed, 21 Oct 2020 07:28:00 GMT", "-1", "soon"] {
            assert_eq!(with(none), None, "{none}");
        }
        assert_eq!(
            retry_after(&Response::builder().status(429).body(()).unwrap()),
            None
        );
    }

    /// The real response, recorded from a live call on 2026-08-21.
    ///
    /// Trimmed to what this module reads plus the things it must ignore: the older
    /// `five_hour`/`seven_day` pair, a codenamed field, and `spend`. Keeping those
    /// in the fixture is the point — a parser that trips over them fails here
    /// rather than in front of a user.
    const REAL_RESPONSE: &str = r#"{
      "five_hour": {"utilization": 53.0, "resets_at": "2026-08-21T12:29:59.983789+00:00"},
      "seven_day": {"utilization": 10.0, "resets_at": "2026-08-27T23:59:59.983816+00:00"},
      "seven_day_opus": null,
      "nimbus_quill": {"utilization": 0.0, "resets_at": null},
      "amber_ladder": null,
      "spend": {"percent": 4, "enabled": true},
      "limits": [
        {"kind": "session", "group": "session", "percent": 53, "severity": "normal",
         "resets_at": "2026-08-21T12:29:59.983789+00:00", "scope": null, "is_active": true},
        {"kind": "weekly_all", "group": "weekly", "percent": 10, "severity": "normal",
         "resets_at": "2026-08-27T23:59:59.983816+00:00", "scope": null, "is_active": false},
        {"kind": "weekly_scoped", "group": "weekly", "percent": 0, "severity": "normal",
         "resets_at": null,
         "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null},
         "is_active": false}
      ],
      "member_dashboard_available": true
    }"#;

    #[test]
    fn the_real_response_yields_all_three_windows() {
        let windows = parse_windows(REAL_RESPONSE).expect("the recorded response must parse");

        assert_eq!(
            windows.len(),
            3,
            "the reference display shows three windows; anything fewer means a row was dropped"
        );
        assert_eq!(windows[0].percent, 53);
        assert_eq!(windows[1].percent, 10);
        assert_eq!(windows[2].percent, 0);
    }

    /// Two of the three rows are `is_active: false`, and all three are displayed.
    ///
    /// This is the misreading the whole module is built to avoid: `is_active`
    /// marks the window that is currently binding, not the windows worth showing.
    #[test]
    fn inactive_windows_are_still_shown() {
        let windows = parse_windows(REAL_RESPONSE).unwrap();
        assert_eq!(
            windows.len(),
            3,
            "filtering on `is_active` would leave only the session window"
        );
    }

    /// The model-scoped row has no reset instant and carries a name instead —
    /// which is where the word "Fable" in the reference display comes from.
    #[test]
    fn a_model_scoped_window_carries_a_name_instead_of_a_countdown() {
        let windows = parse_windows(REAL_RESPONSE).unwrap();
        let scoped = &windows[2];

        assert_eq!(
            scoped.resets_at, None,
            "this row genuinely has no reset time"
        );
        assert_eq!(
            scoped.label,
            Some("Fable".into()),
            "the name stands in for the countdown"
        );
    }

    /// Each row carries the kind the endpoint named, not the kind its position
    /// implies.
    ///
    /// This is what the panel labels its rows from. Reading the kind off the index
    /// instead would pass here today and lie the first time the endpoint reorders
    /// `limits[]` — which it is free to do, being undocumented.
    #[test]
    fn every_row_carries_the_kind_the_endpoint_named() {
        let windows = parse_windows(REAL_RESPONSE).unwrap();

        assert_eq!(windows[0].kind, WindowKind::Session, "`kind: \"session\"`");
        assert_eq!(
            windows[1].kind,
            WindowKind::Weekly,
            "`kind: \"weekly_all\"`"
        );
        assert_eq!(
            windows[2].kind,
            WindowKind::Weekly,
            "`weekly_scoped` is still a weekly window; what it is scoped *to* is \
             said by the label, and saying it twice would give two sources for one \
             fact"
        );

        assert_eq!(windows[0].kind.short_tag(), "5h");
        assert_eq!(windows[1].kind.short_tag(), "wk");
    }

    /// A kind this build has never seen costs the label and never the row.
    ///
    /// The percentage is still true, so dropping the window would under-report the
    /// quota — and silently, which is the worst way to be wrong about a number.
    #[test]
    fn an_unrecognised_kind_costs_the_label_not_the_row() {
        let windows = parse_windows(
            r#"{"limits": [{"kind": "cinder_cove", "percent": 61, "resets_at": null}]}"#,
        )
        .expect("an unfamiliar kind is not a parse failure");

        assert_eq!(windows.len(), 1, "the row survives");
        assert_eq!(windows[0].percent, 61, "and its number is untouched");
        assert_eq!(windows[0].kind, WindowKind::Unknown);
        assert_eq!(
            windows[0].kind.short_tag(),
            "",
            "no tag rather than a guessed one"
        );
    }

    /// The two time-boxed rows keep their reset instants, parsed from RFC 3339
    /// with an offset.
    #[test]
    fn time_boxed_windows_keep_their_reset_instants() {
        let windows = parse_windows(REAL_RESPONSE).unwrap();

        let session = windows[0].resets_at.expect("the session window resets");
        assert_eq!(session.to_rfc3339(), "2026-08-21T12:29:59.983789+00:00");
        assert!(windows[0].label.is_none(), "a countdown needs no name");

        assert!(
            windows[1].resets_at.is_some(),
            "the weekly window resets too"
        );
    }

    /// An unfamiliar row must not cost the rows beside it.
    ///
    /// This endpoint is undocumented and already ships fields for unreleased
    /// features, so a row this build does not understand is expected traffic
    /// rather than an error.
    #[test]
    fn an_unreadable_row_is_skipped_not_fatal() {
        let windows = parse_windows(
            r#"{"limits": [
                {"kind": "session", "percent": 42, "resets_at": null},
                {"kind": "something_new", "resets_at": null},
                {"kind": "weekly_all", "percent": 7, "resets_at": null}
            ]}"#,
        )
        .expect("one strange row must not fail the parse");

        assert_eq!(
            windows.iter().map(|w| w.percent).collect::<Vec<_>>(),
            vec![42, 7],
            "the row with no percent is dropped; its neighbours survive"
        );
    }

    #[test]
    fn a_body_that_is_not_the_expected_shape_is_an_error_not_a_panic() {
        assert!(matches!(
            parse_windows("not json at all"),
            Err(Unavailable::Request(_))
        ));
        assert_eq!(
            parse_windows(r#"{"unrelated": true}"#).unwrap(),
            Vec::new(),
            "a well-formed body with no limits is zero windows, not an error"
        );
    }

    /// A percentage above 100 is clamped rather than trusted.
    #[test]
    fn a_percentage_is_clamped_to_a_hundred() {
        let windows =
            parse_windows(r#"{"limits": [{"percent": 250, "resets_at": null}]}"#).unwrap();
        assert_eq!(windows[0].percent, 100);
    }

    #[test]
    fn any_anthropic_override_disqualifies_the_display() {
        for key in RUNTIME_OVERRIDES {
            assert!(
                runtime_override_present(|asked| (asked == key).then(|| "set".to_string())),
                "{key} points the CLI elsewhere, so subscription quota says nothing"
            );
        }
        assert!(
            !runtime_override_present(|_| None),
            "with none of them set the display is eligible"
        );
        assert!(
            !runtime_override_present(|_| Some("   ".to_string())),
            "a blank value is not an override"
        );
    }

    #[test]
    fn a_plan_with_no_quota_is_recognised() {
        let plan = |subscription: &str, tier: &str| OauthCredentials {
            access_token: Some(Zeroizing::new("unused".to_string())),
            subscription_type: Some(subscription.into()),
            rate_limit_tier: Some(tier.into()),
            refresh_token: None,
            refresh_token_expires_at: None,
        };

        assert!(plan_is_supported(&plan("team", "default_claude_max_5x")));
        assert!(plan_is_supported(&plan("max", "")));
        assert!(
            plan_is_supported(&plan("", "default_claude_max_5x")),
            "the tier alone is enough when the subscription is blank"
        );
        assert!(!plan_is_supported(&plan("free", "")));
        assert!(!plan_is_supported(&plan("none", "")));
        assert!(!plan_is_supported(&plan("", "")));
    }

    #[cfg(unix)]
    const REMOTE_TOKEN: &str = "sk-ant-oat01-remote-account-secret";

    #[cfg(unix)]
    fn credential_file(token: &str) -> String {
        format!(
            r#"{{"claudeAiOauth":{{"accessToken":"{token}","subscriptionType":"max","rateLimitTier":"default_claude_max_5x"}}}}"#
        )
    }

    /// A host that prints `contents` the way the credential script would.
    #[cfg(unix)]
    fn host_printing(contents: &str) -> crate::test_support::RecordingHost {
        crate::test_support::RecordingHost::running(&format!("printf '%s' '{contents}'"))
    }

    /// A client that records the `Authorization` header of every request and
    /// answers each with `status`.
    fn recording_client(status: u16) -> (Arc<dyn HttpClient>, Arc<std::sync::Mutex<Vec<String>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        let client = FakeHttpClient::create(move |request| {
            let authorization = request
                .headers()
                .get("Authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            record.lock().unwrap().push(authorization);
            async move {
                let body = if status == 200 {
                    r#"{"limits": [{"kind": "session", "percent": 12, "resets_at": null}]}"#
                } else {
                    ""
                };
                Ok(Response::builder()
                    .status(status)
                    .body(body.to_string().into())
                    .unwrap())
            }
        });
        (client as Arc<dyn HttpClient>, seen)
    }

    #[gpui::test]
    async fn the_usage_request_follows_no_redirect(_cx: &mut gpui::TestAppContext) {
        let follows = Arc::new(std::sync::Mutex::new(None));
        let seen = follows.clone();
        let client = FakeHttpClient::create(move |request| {
            *seen.lock().unwrap() = Some(matches!(
                request.extensions().get::<http_client::RedirectPolicy>(),
                Some(http_client::RedirectPolicy::NoFollow)
            ));
            async move { Ok(Response::builder().status(500).body("".into()).unwrap()) }
        });

        fetch_with_token(client, "made-up-token").await.ok();

        assert_eq!(
            *follows.lock().unwrap(),
            Some(true),
            "NoFollow is asked for"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_project_s_credentials_are_read_through_its_host() {
        let host = host_printing(&credential_file(REMOTE_TOKEN));

        let credentials = smol::block_on(read_credentials_on_host(&host));
        let token = credentials.and_then(access_token);

        assert_eq!(
            token.as_ref().map(|token| token.as_str()),
            Ok(REMOTE_TOKEN),
            "the token is the one the host printed"
        );
        let asked = host.asked();
        assert_eq!(asked.len(), 1, "one command per read: {asked:?}");
        assert_eq!(asked[0].program, "sh");
        assert_eq!(asked[0].args, vec!["-c", HOST_CREDENTIALS_SCRIPT]);
        assert!(
            asked[0].env.is_empty(),
            "nothing to pass when the host's shell sets no config directory"
        );
    }

    /// The wrapper runs no login shell, so the directory the user set in their
    /// shell has to be handed to the script, or it reads the default one.
    #[cfg(unix)]
    #[test]
    fn the_host_s_claude_config_directory_reaches_the_script() {
        let host = crate::test_support::RecordingHost::running(
            "[ \"$CLAUDE_CONFIG_DIR\" = /home/me/.claude-work ] || exit 9; printf '{}'",
        )
        .with_environment("CLAUDE_CONFIG_DIR", "/home/me/.claude-work");

        let read = smol::block_on(read_credentials_on_host(&host));

        assert!(read.is_ok(), "the script saw the directory");
        assert_eq!(
            host.asked()[0].env,
            vec![(
                "CLAUDE_CONFIG_DIR".to_string(),
                "/home/me/.claude-work".to_string()
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_host_with_no_sign_in_is_not_signed_in() {
        for (script, what) in [
            (
                format!("exit {NO_CREDENTIALS_FILE_EXIT}"),
                "no credential file",
            ),
            ("printf '{}'".to_string(), "a file with no sign-in in it"),
        ] {
            let host = crate::test_support::RecordingHost::running(&script);
            let token = smol::block_on(read_credentials_on_host(&host)).and_then(access_token);
            assert_eq!(
                token.err(),
                Some(Unavailable::NoCredentials),
                "{what} means not signed in"
            );
        }
    }

    /// Prints the start of a credential file holding `token`, then pads it
    /// past what one can hold.
    #[cfg(unix)]
    fn oversized_credential_file_script(token: &str) -> String {
        format!(
            r#"printf '%s' '{{"claudeAiOauth":{{"accessToken":"{token}'; head -c {} /dev/zero | tr '\0' a; printf '"}}}}'"#,
            MAX_CREDENTIALS_BYTES + 16
        )
    }

    /// What `rc` files print, a file that half parses, or one far too large
    /// for a credential file: none of it says the user is signed out, and
    /// telling them so would send them to sign in again for nothing.
    #[cfg(unix)]
    #[test]
    fn a_credential_file_that_cannot_be_read_as_one_is_unreadable_not_signed_out() {
        for (script, what) in [
            (
                format!("printf '%s' '{{\"claudeAiOauth\":{{\"accessToken\":\"{REMOTE_TOKEN}\"'"),
                "a truncated file",
            ),
            ("printf 'not json'".to_string(), "a file that is not JSON"),
            (
                format!(
                    "printf 'Welcome to Ubuntu\\n%s' '{}'",
                    credential_file(REMOTE_TOKEN)
                ),
                "a greeting from the shell's startup files before the file",
            ),
            (
                format!("printf '%s' '{{\"claudeAiOauth\":\"{REMOTE_TOKEN}\"}}'"),
                "a sign-in of the wrong shape",
            ),
            (
                oversized_credential_file_script(REMOTE_TOKEN),
                "more than a credential file holds",
            ),
        ] {
            let host = crate::test_support::RecordingHost::running(&script);
            let token = smol::block_on(read_credentials_on_host(&host)).and_then(access_token);
            assert_eq!(
                token.err(),
                Some(Unavailable::CredentialsUnreadable),
                "{what} is unreadable, not signed out"
            );
        }
    }

    /// A file at the limit fills the buffer to its last byte, which is where
    /// `read_to_end` grows it, leaving the old allocation unwiped.
    #[test]
    fn reading_a_full_credential_file_never_moves_the_buffer() {
        let mut contents = credential_buffer();
        let capacity = contents.capacity();
        let oversized = vec![b'a'; MAX_CREDENTIALS_BYTES * 2];

        let read = smol::block_on(read_bounded(
            futures::io::Cursor::new(oversized),
            &mut contents,
        ));

        assert_eq!(read.ok(), Some(MAX_CREDENTIALS_BYTES + 1));
        assert_eq!(
            contents.capacity(),
            capacity,
            "the buffer was reallocated during the read"
        );
    }

    /// The `Authorization` header is marked sensitive, so no layer that dumps
    /// headers prints it.
    #[test]
    fn the_authorization_header_is_marked_sensitive() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        let client: Arc<dyn HttpClient> = FakeHttpClient::create(move |request| {
            record.lock().unwrap().push(
                request
                    .headers()
                    .get("Authorization")
                    .map(|value| value.is_sensitive()),
            );
            async move {
                Ok(Response::builder()
                    .status(401)
                    .body(String::new().into())
                    .unwrap())
            }
        });

        let refused = smol::block_on(fetch_with_token(client, REMOTE_TOKEN_FOR_EVERY_PLATFORM));
        assert!(refused.is_err());

        assert_eq!(*seen.lock().unwrap(), vec![Some(true)]);
    }

    const REMOTE_TOKEN_FOR_EVERY_PLATFORM: &str = "sk-ant-oat01-header-secret";

    #[cfg(unix)]
    #[test]
    fn a_host_that_cannot_run_the_read_is_unavailable_not_signed_out() {
        for host in [
            crate::test_support::RecordingHost::disconnected(),
            crate::test_support::RecordingHost::running("exit 255"),
        ] {
            assert_eq!(
                smol::block_on(read_credentials_on_host(&host)).err(),
                Some(Unavailable::HostUnavailable)
            );
        }
    }

    /// The bug this guards: a remote read that fails reaching for this
    /// machine's keychain, and showing this machine's account as the remote's.
    #[gpui::test]
    async fn a_remote_read_that_fails_never_falls_back_to_this_machine(
        cx: &mut gpui::TestAppContext,
    ) {
        let (client, seen) = recording_client(200);
        let host = Arc::new(crate::test_support::RecordingHost::disconnected());

        let result = fetch_on_host(client, cx.executor(), host.clone(), "box", None).await;

        assert_eq!(result, Err(Unavailable::HostUnavailable));
        assert!(
            seen.lock().unwrap().is_empty(),
            "no request may go out with any other account's token"
        );
        assert_eq!(host.asked().len(), 1, "the host was asked, once");
    }

    /// The override check reads the host's environment, where the CLI that
    /// spends the quota runs, and stops before any credential is read.
    #[gpui::test]
    async fn an_override_on_the_host_disqualifies_its_display(cx: &mut gpui::TestAppContext) {
        let (client, seen) = recording_client(200);
        let host = Arc::new(
            crate::test_support::RecordingHost::running("exit 0")
                .with_environment("ANTHROPIC_API_KEY", "set"),
        );

        let result = fetch_on_host(client, cx.executor(), host.clone(), "box", None).await;

        assert_eq!(result, Err(Unavailable::RuntimeOverride));
        assert!(host.asked().is_empty(), "the credentials were never read");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn the_remote_account_s_token_is_the_one_the_endpoint_sees(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (client, seen) = recording_client(200);
        let host = Arc::new(host_printing(&credential_file(REMOTE_TOKEN)));

        let windows = fetch_on_host(client, cx.executor(), host, "box", None).await;

        assert_eq!(windows.map(|reading| reading.windows.len()), Ok(1));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![format!("Bearer {REMOTE_TOKEN}")]
        );
    }

    /// A client whose requests are never answered, and a signal for each one
    /// sent.
    fn unanswering_client() -> (
        Arc<dyn HttpClient>,
        futures::channel::mpsc::UnboundedReceiver<()>,
    ) {
        let (sent, requests) = futures::channel::mpsc::unbounded();
        let client = FakeHttpClient::create(move |_| {
            sent.unbounded_send(()).unwrap();
            std::future::pending::<anyhow::Result<Response<AsyncBody>>>()
        });
        (client as Arc<dyn HttpClient>, requests)
    }

    /// Lets `read`, whose request is already out, run up to the limit and past it.
    fn assert_given_up_on(
        mut read: gpui::Task<Result<Reading, Unavailable>>,
        cx: &mut gpui::TestAppContext,
    ) {
        cx.run_until_parked();
        // Parking for real I/O moves the test clock too, so the margin is wider
        // than a slow machine takes to get the request out.
        let margin = Duration::from_secs(5);
        cx.executor().advance_clock(READ_TIMEOUT - margin);
        assert_eq!(
            (&mut read).now_or_never(),
            None,
            "given up on before the limit"
        );
        cx.executor().advance_clock(margin);
        assert_eq!(
            read.now_or_never(),
            Some(Err(Unavailable::Request(Failure::new(
                FailureKind::Network,
                "the usage read timed out"
            )))),
            "the read is still waiting past its limit"
        );
    }

    /// On macOS the time runs out on a keychain prompt nobody answers, which
    /// is not the same as an endpoint that does not answer.
    #[gpui::test]
    async fn time_that_runs_out_on_the_sign_in_is_told_apart(cx: &mut gpui::TestAppContext) {
        let executor = cx.executor();
        let unanswered = cx.executor().spawn({
            let executor = executor.clone();
            async move {
                read_then_ask(
                    &executor,
                    std::future::pending::<Result<Credentials, Unavailable>>(),
                    |_| std::future::pending(),
                )
                .await
            }
        });
        let silent = cx.executor().spawn(async move {
            let credentials =
                serde_json::from_str::<Credentials>("{}").map_err(|_| Unavailable::NoCredentials);
            read_then_ask(&executor, std::future::ready(credentials), |_| {
                std::future::pending()
            })
            .await
        });
        cx.run_until_parked();
        cx.executor().advance_clock(READ_TIMEOUT);

        assert_eq!(
            unanswered.await,
            Err(Unavailable::CredentialsUnanswered),
            "asking again would raise the prompt again"
        );
        assert_eq!(
            silent.await,
            Err(Unavailable::Request(Failure::new(
                FailureKind::Network,
                "the usage read timed out"
            )))
        );
    }

    #[test]
    fn a_refused_prompt_is_not_taken_for_being_signed_out() {
        // 128 is what `security` exits with when the person says no, 44 when
        // there is no such item.
        let given_up = |code| kept_credentials(keychain_answer(Some(code), b""), None).err();
        assert_eq!(given_up(128), Some(Unavailable::CredentialsUnanswered));
        assert_eq!(given_up(44), Some(Unavailable::NoCredentials));

        let file = serde_json::from_str::<Credentials>("{}").ok();
        let kept = kept_credentials(keychain_answer(Some(128), b""), file);
        assert!(kept.is_ok(), "a file still serves");
    }

    #[test]
    fn only_a_keychain_that_could_not_show_its_prompt_is_not_taken_for_a_no() {
        let without_a_file =
            |code| kept_credentials(keychain_answer(Some(code), b"{}"), None).err();
        assert_eq!(without_a_file(0), None);
        // Locked is neither signed out nor a no: the numbers stay, and the next
        // read asks again.
        assert_eq!(
            without_a_file(36),
            Some(Unavailable::Request(Failure::new(
                FailureKind::KeychainUnavailable,
                "the keychain is locked"
            )))
        );
        let file = serde_json::from_str::<Credentials>("{}").ok();
        assert!(kept_credentials(keychain_answer(Some(36), b""), file).is_ok());
        assert_eq!(without_a_file(44), Some(Unavailable::NoCredentials));
        for refused in [51, 128, 1] {
            assert_eq!(
                without_a_file(refused),
                Some(Unavailable::CredentialsUnanswered),
                "exit {refused}"
            );
        }
    }

    #[gpui::test]
    async fn a_prompt_nobody_answers_is_not_raised_again_while_the_file_serves(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let home = signed_in_home();
        let home = home.path().to_path_buf();
        let (prompts, asked) = KeychainPrompts::stand_in(None);
        let (client, requests) = scripted(vec![200], None);
        let read = |cx: &mut gpui::TestAppContext| {
            let (client, prompts, home) = (client.clone(), prompts.clone(), home.clone());
            let executor = cx.executor();
            cx.executor().spawn(async move {
                fetch(client, executor, Some(&home), &home, None, &prompts, None).await
            })
        };

        let first = read(cx);
        cx.run_until_parked();
        // Not as far as the whole read's limit: the file is read off the fake
        // clock, which would reach that limit first.
        cx.executor().advance_clock(KEYCHAIN_TIMEOUT);
        assert_eq!(first.await, Ok(no_windows_under_max()), "the file serves");

        assert_eq!(read(cx).await, Ok(no_windows_under_max()));
        assert_eq!(
            asked.lock().unwrap().len(),
            1,
            "the prompt was raised again"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    /// A signed-in account's home, holding a made-up token.
    fn signed_in_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"made-up","subscriptionType":"max"}}"#,
        )
        .unwrap();
        home
    }

    #[gpui::test]
    async fn a_read_the_endpoint_never_answers_ends_at_the_limit(cx: &mut gpui::TestAppContext) {
        if cfg!(target_os = "macos") {
            return;
        }
        cx.executor().allow_parking();
        let home = signed_in_home();
        let (client, mut requests) = unanswering_client();
        let executor = cx.executor();
        let read = cx.executor().spawn(async move {
            let prompts = KeychainPrompts::default();
            fetch(
                client,
                executor,
                Some(home.path()),
                home.path(),
                None,
                &prompts,
                None,
            )
            .await
        });
        requests.next().await;

        assert_given_up_on(read, cx);
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_host_read_the_endpoint_never_answers_ends_at_the_limit(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (client, mut requests) = unanswering_client();
        let host = Arc::new(host_printing(&credential_file(REMOTE_TOKEN)));
        let read = cx
            .executor()
            .spawn(fetch_on_host(client, cx.executor(), host, "box", None));
        requests.next().await;

        assert_given_up_on(read, cx);
    }

    #[gpui::test]
    async fn a_whole_read_is_one_request_however_it_fails(cx: &mut gpui::TestAppContext) {
        if cfg!(target_os = "macos") {
            return;
        }
        cx.executor().allow_parking();
        let home = signed_in_home();
        let (client, calls) = scripted(vec![408, 200], Some("600"));
        let prompts = KeychainPrompts::default();
        let failed = fetch(
            client,
            cx.executor(),
            Some(home.path()),
            home.path(),
            None,
            &prompts,
            None,
        )
        .await;
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A host that prints a credential file of this machine's, so that the
    /// remote read runs on every platform.
    struct NamedHost {
        credentials: std::path::PathBuf,
    }

    impl CommandHost for NamedHost {
        fn command(
            &self,
            _program: &str,
            _args: &[&str],
            _env: &[(&str, &str)],
            _cwd: Option<&Path>,
        ) -> anyhow::Result<util::command::Command> {
            let mut command = if cfg!(windows) {
                let mut command = util::command::Command::new("cmd");
                command.args(["/D", "/C", "type"]);
                command
            } else {
                util::command::Command::new("cat")
            };
            command.arg(&self.credentials);
            Ok(command)
        }

        fn path_style(&self) -> util::paths::PathStyle {
            util::paths::PathStyle::Posix
        }

        fn remote_name(&self) -> Option<String> {
            Some("devbox".to_string())
        }

        fn environment_variable(&self, _name: &str) -> Option<String> {
            None
        }
    }

    /// Two users, or two machines, may go by one nickname.
    #[gpui::test]
    async fn two_hosts_of_one_name_do_not_share_a_rate_limit(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let home = signed_in_home();
        let (client, calls) = scripted(vec![429, 200], None);
        let holds = ClaudeHolds::default();
        let read = |connection: &'static str| {
            let host = Arc::new(NamedHost {
                credentials: home.path().join(".credentials.json"),
            });
            let (client, executor, holds) = (client.clone(), cx.executor(), holds.clone());
            async move { fetch_on_host(client, executor, host, connection, Some(&holds)).await }
        };

        let limited = |answer| matches!(answer, Err(Unavailable::RateLimited { .. }));
        assert!(limited(read("ana@devbox").await));
        assert_eq!(read("robin@devbox").await, Ok(no_windows_under_max()));
        assert!(limited(read("ana@devbox").await), "the first is still held");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// The error paths a token is likeliest to leak on: the endpoint refusing
    /// it, a credential file that half parses or holds the token where an
    /// object belongs, one too large, and a read that exits with an error.
    #[cfg(unix)]
    #[gpui::test]
    async fn the_remote_token_never_reaches_a_log_or_an_error(cx: &mut gpui::TestAppContext) {
        crate::test_support::install_log_capture();
        cx.executor().allow_parking();
        let (client, _) = recording_client(401);
        let host = Arc::new(host_printing(&credential_file(REMOTE_TOKEN)));

        let refused = fetch_on_host(client, cx.executor(), host, "box", None).await;
        let mut errors = vec![format!("{:?}", refused)];
        for (script, expected) in [
            (
                format!("printf '%s' '{{\"claudeAiOauth\":{{\"accessToken\":\"{REMOTE_TOKEN}\"'"),
                Unavailable::CredentialsUnreadable,
            ),
            // serde_json quotes the value of the wrong type in its error.
            (
                format!("printf '%s' '{{\"claudeAiOauth\":\"{REMOTE_TOKEN}\"}}'"),
                Unavailable::CredentialsUnreadable,
            ),
            (
                oversized_credential_file_script(REMOTE_TOKEN),
                Unavailable::CredentialsUnreadable,
            ),
            (
                format!("printf '%s' '{}'; exit 7", credential_file(REMOTE_TOKEN)),
                Unavailable::HostUnavailable,
            ),
        ] {
            let host = crate::test_support::RecordingHost::running(&script);
            let read = smol::block_on(read_credentials_on_host(&host)).err();
            assert_eq!(read, Some(expected), "{script:?} took another path");
            errors.push(format!("{read:?}"));
        }
        let log = crate::test_support::captured_log();
        assert!(
            log.iter()
                .any(|line| line.contains("claude usage") && line.contains("Unauthorized")),
            "the refusal was logged, so the capture saw this run: {log:?}"
        );
        assert!(
            log.iter()
                .any(|line| line.contains("claude usage") && line.contains("exit status: 7")),
            "the failed read was logged: {log:?}"
        );
        for text in errors.iter().chain(log.iter()) {
            assert!(
                !text.contains(REMOTE_TOKEN) && !text.contains("remote-account-secret"),
                "the token leaked into {text:?}"
            );
        }
    }
}
