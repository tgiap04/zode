//! One sign-in to a remote MCP server for every agent Zode starts.
//!
//! The tokens are in the system's credential store and nowhere else. Several
//! processes use them, Zode and a forwarder for each agent, and many servers
//! make a refresh token good for one use, so a renewal is made by one process
//! at a time and saved before the next may look.

use std::{
    fs::{File, TryLockError},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use credentials_provider::CredentialsProvider;
use futures::{channel::oneshot, lock::Mutex};
use gpui::{AppContext as _, AsyncApp, BackgroundExecutor};
use http_client::HttpClient;
use rand::Rng as _;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::{
    oauth::{self, OAuthDiscovery, OAuthSession, TokenRefused, WwwAuthenticate},
    sign_in_parts,
};

/// The one name items are kept under. Linux keeps an item for each address and
/// name together.
const USERNAME: &str = "agent-mcp";
/// How long a server may take over a request that carries a secret.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(20);
/// How long another process may take over a renewal: longer than one can last.
const LOCK_LIMIT: Duration = Duration::from_secs(30);
const LOCK_RETRY: Duration = Duration::from_millis(100);
/// A token this close to its end is renewed rather than sent.
const EXPIRES_SOON: Duration = Duration::from_secs(30);

/// Where the sign-ins are kept and how they are renewed.
#[derive(Clone)]
pub struct SharedSignIns {
    credentials: Arc<dyn CredentialsProvider>,
    http_client: Arc<dyn HttpClient>,
    /// Holds a file for each server that is locked while its tokens change, and
    /// one that is written anew when somebody signs in or out, for those that
    /// have a token in memory. No secret is in either.
    lock_directory: PathBuf,
}

/// Why there is no token to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    /// Nobody is signed in, or the server ended the sign-in.
    SignInNeeded,
    /// It may work the next time.
    Unavailable(&'static str),
}

/// Whether two addresses share a sign-in.
pub fn is_same_sign_in(one: &Url, other: &Url) -> bool {
    credentials_key(one) == credentials_key(other)
}

/// The query can hold a key and the name of an item can be read by anyone who
/// can list them, so it is in there only as a digest.
fn credentials_key(address: &Url) -> String {
    let server = oauth::canonical_server_uri(address);
    let is_plain =
        address.query().is_none() && address.username().is_empty() && address.password().is_none();
    if is_plain {
        format!("zode-agent-mcp:{server}")
    } else {
        format!("zode-agent-mcp:{server}#{}", digest(address.as_str()))
    }
}

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Finds out how to sign in to the server at `address`, which answered with
/// `challenge`.
pub async fn discover(
    http_client: &Arc<dyn HttpClient>,
    address: &Url,
    challenge: &WwwAuthenticate,
) -> Result<OAuthDiscovery> {
    oauth::require_https_or_loopback(address)?;
    // Where to ask does not depend on the parts that can hold a key, and what
    // is asked for is told in the log.
    let mut asked = address.clone();
    asked.set_query(None);
    asked.set_fragment(None);
    if asked.set_username("").is_err() || asked.set_password(None).is_err() {
        bail!("The server's address cannot be signed in to");
    }
    let discovery = oauth::discover(http_client, &asked, challenge).await?;
    // Otherwise a server could have the user sign in to another one and be
    // handed the token for that.
    ensure!(
        covers(&discovery.resource_metadata.resource, address),
        "The server asks for a sign-in to a different address"
    );
    // It is opened as a link, and a link can start other programs.
    oauth::validate_oauth_url(&discovery.auth_server_metadata.authorization_endpoint)?;
    Ok(discovery)
}

fn covers(resource: &Url, address: &Url) -> bool {
    let resource_path = resource.path().trim_end_matches('/');
    resource.origin() == address.origin()
        && address
            .path()
            .strip_prefix(resource_path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn usable(session: &OAuthSession, rejected: Option<&str>) -> Option<String> {
    let tokens = &session.tokens;
    let ends_soon = tokens
        .expires_at
        .is_some_and(|expires_at| expires_at <= SystemTime::now() + EXPIRES_SOON);
    (!ends_soon && rejected != Some(tokens.access_token.as_str()))
        .then(|| tokens.access_token.clone())
}

async fn within<T>(
    limit: Duration,
    executor: &BackgroundExecutor,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let timeout = async {
        executor.timer(limit).await;
        Err(anyhow!("no answer within {} seconds", limit.as_secs()))
    };
    futures::future::select(Box::pin(work), Box::pin(timeout))
        .await
        .factor_first()
        .0
}

fn try_lock(path: &Path) -> Result<Option<File>> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

impl SharedSignIns {
    pub fn new(
        credentials: Arc<dyn CredentialsProvider>,
        http_client: Arc<dyn HttpClient>,
        lock_directory: PathBuf,
    ) -> Self {
        Self {
            credentials,
            http_client,
            lock_directory,
        }
    }

    /// Has the user sign in, in the browser `open_browser` opens, and keeps the
    /// tokens. Dropping it before the browser has answered gives it up.
    pub async fn sign_in(
        &self,
        address: &Url,
        discovery: &OAuthDiscovery,
        open_browser: impl FnOnce(&Url),
        cx: &AsyncApp,
    ) -> Result<()> {
        let executor = cx.background_executor();
        let resource = oauth::canonical_server_uri(&discovery.resource_metadata.resource);
        let pkce = oauth::generate_pkce_challenge();
        let mut random = [0u8; 32];
        rand::rng().fill(&mut random);
        let state: String = random.iter().map(|byte| format!("{byte:02x}")).collect();

        let (redirect_uri, callback) = oauth::start_callback_server().await?;
        let client_registration = within(
            EXCHANGE_LIMIT,
            executor,
            oauth::resolve_client_registration(&self.http_client, discovery, &redirect_uri),
        )
        .await
        .context("The server would not take Zode as a client")?;
        open_browser(&oauth::build_authorization_url(
            &discovery.auth_server_metadata,
            &client_registration.client_id,
            &redirect_uri,
            &discovery.scopes,
            &resource,
            &pkce,
            &state,
        ));
        let callback = callback
            .await
            .map_err(|_| anyhow!("The browser did not come back with a sign-in in time"))??;
        ensure!(
            callback.state == state,
            "What the browser came back with was not this sign-in"
        );
        let tokens = within(
            EXCHANGE_LIMIT,
            executor,
            oauth::exchange_code(
                &self.http_client,
                &discovery.auth_server_metadata,
                &callback.code,
                &client_registration.client_id,
                &redirect_uri,
                &pkce.verifier,
                &resource,
            ),
        )
        .await
        .context("The server did not complete the sign-in")?;
        let session = OAuthSession {
            token_endpoint: discovery.auth_server_metadata.token_endpoint.clone(),
            resource: discovery.resource_metadata.resource.clone(),
            client_registration,
            tokens,
        };
        let _lock = self.lock(address, cx).await?;
        self.save(address, &session, cx).await?;
        self.tell_of_change(address, cx)
            .await
            .context("Agents that are running still use the sign-in from before")
    }

    /// Forgets the sign-in. That there was none is not an error.
    pub async fn sign_out(&self, address: &Url, cx: &AsyncApp) -> Result<()> {
        // A renewal under way would otherwise put it back.
        let _lock = self.lock(address, cx).await?;
        let told = self.tell_of_change(address, cx).await;
        sign_in_parts::delete(self.credentials.as_ref(), &credentials_key(address), cx)
            .await
            .context("The sign-in could not be deleted from the system's credential store")?;
        told.context("The sign-in is deleted, but agents that are running can still use it")
    }

    fn file_for(&self, address: &Url, extension: &str) -> PathBuf {
        self.lock_directory
            .join(digest(&credentials_key(address)))
            .with_extension(extension)
    }

    async fn tell_of_change(&self, address: &Url, cx: &AsyncApp) -> Result<()> {
        let file = self.file_for(address, "changed");
        let mark = format!("{:032x}", rand::rng().random::<u128>());
        cx.background_spawn(async move { std::fs::write(file, mark) })
            .await?;
        Ok(())
    }

    /// What tells the last change from the one before it. `None` when there was
    /// none.
    async fn last_change(&self, address: &Url, cx: &AsyncApp) -> Option<String> {
        let file = self.file_for(address, "changed");
        cx.background_spawn(async move { std::fs::read_to_string(file).ok() })
            .await
    }

    /// The tokens for the server at `address`, renewed as they are asked for.
    pub fn access(&self, address: &Url, cx: &AsyncApp) -> SharedAccess {
        SharedAccess(Rc::new(Access {
            sign_ins: self.clone(),
            address: address.clone(),
            held: Mutex::default(),
            cx: cx.clone(),
        }))
    }

    async fn save(&self, address: &Url, session: &OAuthSession, cx: &AsyncApp) -> Result<()> {
        let session = serde_json::to_vec(session)?;
        sign_in_parts::write(
            self.credentials.as_ref(),
            &credentials_key(address),
            USERNAME,
            &session,
            cx,
        )
        .await
        .context("The sign-in could not be saved to the system's credential store")
    }

    async fn load(&self, address: &Url, cx: &AsyncApp) -> Result<Option<OAuthSession>> {
        let Some(session) =
            sign_in_parts::read(self.credentials.as_ref(), &credentials_key(address), cx).await?
        else {
            return Ok(None);
        };
        // The parser's own words can quote what it was given.
        serde_json::from_slice(&session)
            .map(Some)
            .map_err(|_| anyhow!("the saved sign-in is not readable"))
    }

    async fn lock(&self, address: &Url, cx: &AsyncApp) -> Result<File> {
        let path = self.file_for(address, "lock");
        let mut waited = Duration::ZERO;
        loop {
            let path = path.clone();
            let attempt = cx.background_spawn(async move { try_lock(&path) }).await?;
            if let Some(lock) = attempt {
                return Ok(lock);
            }
            if waited >= LOCK_LIMIT {
                bail!("Another Zode process has been changing this sign-in for too long");
            }
            cx.background_executor().timer(LOCK_RETRY).await;
            waited += LOCK_RETRY;
        }
    }
}

/// The token of one server, for one process.
#[derive(Clone)]
pub struct SharedAccess(Rc<Access>);

struct Access {
    sign_ins: SharedSignIns,
    address: Url,
    /// Locked for as long as a renewal lasts, so that a process makes one.
    held: Mutex<Held>,
    cx: AsyncApp,
}

#[derive(Default)]
struct Held {
    /// The [last change](SharedSignIns::last_change) when it was read.
    change: Option<String>,
    session: Option<OAuthSession>,
    /// The access token still in the credential store, when the renewed one
    /// could not be saved there.
    unsaved_over: Option<String>,
}

impl SharedAccess {
    /// A token to send, but not `rejected`, which the server just refused.
    pub async fn token(&self, rejected: Option<&str>) -> Result<String, AccessError> {
        if let Some(token) = self.held(rejected).await {
            return Ok(token);
        }
        let (done, renewed) = oneshot::channel();
        let access = self.0.clone();
        let rejected = rejected.map(str::to_string);
        // Goes on when whoever asked is gone: the server may already have
        // replaced the refresh token.
        self.0
            .cx
            .spawn(async move |_| {
                // Fails when nobody waits for it any more.
                done.send(access.renew(rejected.as_deref()).await).ok();
            })
            .detach();
        renewed
            .await
            .unwrap_or(Err(AccessError::Unavailable("The renewal was interrupted")))
    }

    /// The token this process has, if it is still good.
    pub(crate) async fn held(&self, rejected: Option<&str>) -> Option<String> {
        let mut held = self.0.held.lock().await;
        self.0.notice_change(&mut held).await;
        usable(held.session.as_ref()?, rejected)
    }

    /// Waits for a renewal under way, which a process must not end in.
    pub async fn settle(&self) {
        drop(self.0.held.lock().await);
    }
}

impl Access {
    /// Forgets what is held if somebody has signed in or out since.
    async fn notice_change(&self, held: &mut Held) {
        let change = self.sign_ins.last_change(&self.address, &self.cx).await;
        if held.change != change {
            *held = Held {
                change,
                ..Held::default()
            };
        }
    }

    async fn renew(&self, rejected: Option<&str>) -> Result<String, AccessError> {
        let mut held = self.held.lock().await;
        self.notice_change(&mut held).await;
        if let Some(token) = held
            .session
            .as_ref()
            .and_then(|session| usable(session, rejected))
        {
            return Ok(token);
        }
        let _lock = self
            .sign_ins
            .lock(&self.address, &self.cx)
            .await
            .map_err(|error| {
                log::warn!("a sign-in to an MCP server could not be locked: {error:#}");
                AccessError::Unavailable("Zode could not get at the sign-in to this server")
            })?;
        // Whoever had the lock may have been signing out.
        self.notice_change(&mut held).await;
        let saved = self
            .sign_ins
            .load(&self.address, &self.cx)
            .await
            .map_err(|error| {
                log::warn!("a sign-in to an MCP server could not be read: {error:#}");
                AccessError::Unavailable(
                    "The system's credential store did not give the sign-in to this server",
                )
            })?;
        let Some(saved) = saved else {
            held.session = None;
            held.unsaved_over = None;
            return Err(AccessError::SignInNeeded);
        };
        if held.unsaved_over.as_ref() != Some(&saved.tokens.access_token) {
            held.session = Some(saved.clone());
            held.unsaved_over = None;
        }
        let mut session = held.session.clone().unwrap_or(saved);
        if let Some(token) = usable(&session, rejected) {
            return Ok(token);
        }
        let Some(refresh_token) = session.tokens.refresh_token.clone() else {
            return Err(AccessError::SignInNeeded);
        };
        let mut tokens = within(
            EXCHANGE_LIMIT,
            self.cx.background_executor(),
            oauth::refresh_tokens(
                &self.sign_ins.http_client,
                &session.token_endpoint,
                &refresh_token,
                &session.client_registration.client_id,
                &oauth::canonical_server_uri(&session.resource),
            ),
        )
        .await
        .map_err(|error| match error.downcast_ref::<TokenRefused>() {
            Some(refused) if matches!(refused.status, 400 | 401) => {
                log::warn!("an MCP server ended a sign-in: {refused}");
                AccessError::SignInNeeded
            }
            _ => AccessError::Unavailable("The sign-in to this server could not be renewed"),
        })?;
        tokens.refresh_token.get_or_insert(refresh_token);
        let token = tokens.access_token.clone();
        let replaced = std::mem::replace(&mut session.tokens, tokens);
        let saved = self.sign_ins.save(&self.address, &session, &self.cx).await;
        held.unsaved_over = match saved {
            Ok(()) => None,
            Err(error) => {
                log::error!("{error:#}");
                Some(held.unsaved_over.take().unwrap_or(replaced.access_token))
            }
        };
        held.session = Some(session);
        Ok(token)
    }
}

#[cfg(test)]
#[path = "shared_sign_in_tests.rs"]
pub(crate) mod tests;
