//! Sign-ins against a made-up server and a credential store in memory.

use std::{
    collections::BTreeMap,
    io::{Read as _, Write as _},
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
};

use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Request, Response};
use parking_lot::Mutex as SyncMutex;

use super::*;

pub(crate) const ADDRESS: &str = "https://mcp.example.com/mcp";

#[derive(Default)]
pub(crate) struct FakeStore {
    pub(crate) items: SyncMutex<BTreeMap<String, Vec<u8>>>,
    pub(crate) refuses_writes: AtomicBool,
    /// How many more writes it takes before it refuses them, if it counts.
    pub(crate) writes_left: SyncMutex<Option<usize>>,
    /// Deletes of names holding this are refused.
    pub(crate) refuses_deletes_of: SyncMutex<Option<String>>,
}

/// The most that Windows Credential Manager takes in one item. The store in
/// memory refuses more on every system, so that no test passes on one only.
pub(crate) const LARGEST_ITEM: usize = 2560;

impl FakeStore {
    pub(crate) fn session(&self) -> Option<OAuthSession> {
        let items = self.items.lock();
        Some(serde_json::from_slice(items.values().next()?).unwrap())
    }

    pub(crate) fn refresh_token(&self) -> Option<String> {
        self.session()?.tokens.refresh_token
    }
}

impl CredentialsProvider for FakeStore {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let item = self.items.lock().get(url).cloned();
        Box::pin(async move { Ok(item.map(|secret| (USERNAME.to_string(), secret))) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            ensure!(!self.refuses_writes.load(Ordering::SeqCst), "refused");
            ensure!(password.len() <= LARGEST_ITEM, "too large for one item");
            if let Some(left) = self.writes_left.lock().as_mut() {
                ensure!(*left > 0, "refused");
                *left -= 1;
            }
            self.items.lock().insert(url.to_string(), password.to_vec());
            Ok(())
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            let is_refused = self
                .refuses_deletes_of
                .lock()
                .as_ref()
                .is_some_and(|held| url.contains(held.as_str()));
            ensure!(!is_refused, "refused");
            self.items.lock().remove(url);
            Ok(())
        })
    }
}

/// A sign-in server that takes each refresh token once, as many do.
pub(crate) struct FakeSignIn {
    generation: SyncMutex<usize>,
    pub(crate) token_requests: SyncMutex<Vec<String>>,
    pub(crate) token_status: SyncMutex<u16>,
    executor: BackgroundExecutor,
}

impl FakeSignIn {
    pub(crate) fn new(cx: &TestAppContext) -> Arc<Self> {
        Arc::new(Self {
            generation: SyncMutex::new(0),
            token_requests: SyncMutex::default(),
            token_status: SyncMutex::new(200),
            executor: cx.background_executor.clone(),
        })
    }

    pub(crate) fn access_token(&self) -> String {
        format!("access-secret-{}", self.generation.lock())
    }

    fn metadata() -> OAuthDiscovery {
        let url = |url: &str| Url::parse(url).unwrap();
        OAuthDiscovery {
            resource_metadata: oauth::ProtectedResourceMetadata {
                resource: url(ADDRESS),
                authorization_servers: vec![url("https://auth.example.com")],
                scopes_supported: None,
            },
            auth_server_metadata: oauth::AuthServerMetadata {
                issuer: url("https://auth.example.com"),
                authorization_endpoint: url("https://auth.example.com/authorize"),
                token_endpoint: url("https://auth.example.com/token"),
                registration_endpoint: Some(url("https://auth.example.com/register")),
                scopes_supported: None,
                code_challenge_methods_supported: Some(vec!["S256".into()]),
                client_id_metadata_document_supported: false,
            },
            scopes: vec!["read".into()],
        }
    }

    pub(crate) async fn answer(
        self: Arc<Self>,
        mut request: Request<AsyncBody>,
    ) -> Result<Response<AsyncBody>> {
        let mut body = String::new();
        futures::AsyncReadExt::read_to_string(request.body_mut(), &mut body).await?;
        if request.uri().path() == "/register" {
            return answer(201, r#"{"client_id":"zode-client"}"#);
        }
        assert_eq!(request.uri().path(), "/token");
        self.token_requests.lock().push(body.clone());
        self.executor.timer(Duration::from_millis(10)).await;
        let status = *self.token_status.lock();
        if status != 200 {
            return answer(status, r#"{"error":"invalid_grant"}"#);
        }
        let form: BTreeMap<_, _> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let mut generation = self.generation.lock();
        let is_good = match form["grant_type"].as_str() {
            "authorization_code" => form["code"] == "the-code",
            _ => form["refresh_token"] == format!("refresh-secret-{generation}"),
        };
        if !is_good {
            return answer(400, r#"{"error":"invalid_grant"}"#);
        }
        *generation += 1;
        answer(
            200,
            &format!(
                r#"{{"access_token":"access-secret-{generation}","refresh_token":"refresh-secret-{generation}","expires_in":3600}}"#
            ),
        )
    }
}

pub(crate) fn answer(status: u16, body: &str) -> Result<Response<AsyncBody>> {
    Ok(Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(body.to_string()))?)
}

pub(crate) struct Fixture {
    pub(crate) store: Arc<FakeStore>,
    pub(crate) server: Arc<FakeSignIn>,
    pub(crate) sign_ins: SharedSignIns,
    pub(crate) address: Url,
    _locks: tempfile::TempDir,
}

impl Fixture {
    pub(crate) fn new(cx: &TestAppContext) -> Self {
        let server = FakeSignIn::new(cx);
        let http_client = FakeHttpClient::create({
            let server = server.clone();
            move |request| server.clone().answer(request)
        });
        let store = Arc::new(FakeStore::default());
        let locks = tempfile::tempdir().unwrap();
        Self {
            sign_ins: SharedSignIns::new(store.clone(), http_client, locks.path().join("locks")),
            store,
            server,
            address: Url::parse(ADDRESS).unwrap(),
            _locks: locks,
        }
    }

    /// Puts a sign-in in the store whose access token has ended or not.
    pub(crate) async fn signed_in(&self, has_ended: bool, cx: &TestAppContext) {
        let expires_at = if has_ended {
            SystemTime::now() - Duration::from_secs(5)
        } else {
            SystemTime::now() + Duration::from_secs(3600)
        };
        let generation = *self.server.generation.lock();
        let session = OAuthSession {
            token_endpoint: Url::parse("https://auth.example.com/token").unwrap(),
            resource: self.address.clone(),
            client_registration: oauth::OAuthClientRegistration {
                client_id: "zode-client".into(),
                client_secret: None,
            },
            tokens: oauth::OAuthTokens {
                access_token: format!("access-secret-{generation}"),
                refresh_token: Some(format!("refresh-secret-{generation}")),
                expires_at: Some(expires_at),
            },
        };
        self.sign_ins
            .save(&self.address, &session, &cx.to_async())
            .await
            .unwrap();
    }

    /// What another process would have: the same store and nothing in memory.
    pub(crate) fn access(&self, cx: &TestAppContext) -> SharedAccess {
        self.sign_ins.access(&self.address, &cx.to_async())
    }

    fn refreshes(&self) -> usize {
        self.server.token_requests.lock().len()
    }
}

/// Goes where a browser would be sent back to, with `state` or the one asked
/// for.
fn come_back(authorization: &Url, state: Option<&str>) {
    let query: BTreeMap<_, _> = authorization.query_pairs().into_owned().collect();
    let back = Url::parse(&query["redirect_uri"]).unwrap();
    let state = state.unwrap_or(&query["state"]).to_string();
    std::thread::spawn(move || {
        let mut browser =
            std::net::TcpStream::connect(("127.0.0.1", back.port().unwrap())).unwrap();
        write!(
            browser,
            "GET /callback?code=the-code&state={state} HTTP/1.1\r\nHost: localhost\r\n\
             Connection: close\r\n\r\n"
        )
        .unwrap();
        browser.read_to_end(&mut Vec::new()).ok();
    });
}

#[gpui::test]
async fn a_sign_in_is_kept_in_the_credential_store(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let mut asked = None;
    fixture
        .sign_ins
        .sign_in(
            &fixture.address,
            &FakeSignIn::metadata(),
            |url| {
                asked = Some(url.clone());
                come_back(url, None)
            },
            &cx.to_async(),
        )
        .await
        .unwrap();

    let asked: BTreeMap<_, _> = asked.unwrap().query_pairs().into_owned().collect();
    assert_eq!(asked["resource"], ADDRESS);
    assert_eq!(asked["code_challenge_method"], "S256");
    let sent: BTreeMap<_, _> =
        url::form_urlencoded::parse(fixture.server.token_requests.lock()[0].as_bytes())
            .into_owned()
            .collect();
    assert_eq!(sent["resource"], ADDRESS);
    assert_eq!(sent["redirect_uri"], asked["redirect_uri"]);
    use base64::Engine as _;
    assert_eq!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(sent["code_verifier"].as_bytes())),
        asked["code_challenge"]
    );
    assert_eq!(
        fixture.access(cx).token(None).await,
        Ok(fixture.server.access_token())
    );
    assert_eq!(fixture.refreshes(), 1, "the exchange alone");
}

#[gpui::test]
async fn an_answer_to_another_sign_in_is_not_taken(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let error = fixture
        .sign_ins
        .sign_in(
            &fixture.address,
            &FakeSignIn::metadata(),
            |url| come_back(url, Some("somebody-elses")),
            &cx.to_async(),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("was not this sign-in"),
        "{error}"
    );
    assert_eq!(fixture.refreshes(), 0, "the code was not used");
    assert!(fixture.store.items.lock().is_empty());
}

#[gpui::test]
async fn a_server_cannot_ask_for_the_sign_in_to_another(_cx: &mut TestAppContext) {
    let discovered = async |resource: &'static str, authorize: &'static str| {
        let http_client: Arc<dyn HttpClient> = FakeHttpClient::create(move |request| async move {
            if request.uri().path().contains("protected-resource") {
                return answer(
                    200,
                    &format!(
                        r#"{{"resource":"{resource}","authorization_servers":["https://auth.example.com"]}}"#
                    ),
                );
            }
            answer(
                200,
                &format!(
                    r#"{{"issuer":"https://auth.example.com","authorization_endpoint":"{authorize}",
                    "token_endpoint":"https://auth.example.com/token",
                    "registration_endpoint":"https://auth.example.com/register",
                    "code_challenge_methods_supported":["S256"]}}"#
                ),
            )
        });
        let challenge = oauth::parse_www_authenticate("Bearer").unwrap();
        discover(&http_client, &Url::parse(ADDRESS).unwrap(), &challenge).await
    };
    const AUTHORIZE: &str = "https://auth.example.com/authorize";
    for resource in [
        ADDRESS,
        "https://mcp.example.com/mcp/",
        "https://mcp.example.com",
    ] {
        assert!(discovered(resource, AUTHORIZE).await.is_ok(), "{resource}");
    }
    for resource in [
        "https://mcp.bank.example/mcp",
        "https://mcp.example.com/other",
        "https://mcp.example.com/mc",
        "http://mcp.example.com/mcp",
    ] {
        assert!(discovered(resource, AUTHORIZE).await.is_err(), "{resource}");
    }
    for authorize in ["file:///Applications/Calculator.app", "vnc://10.0.0.1/"] {
        assert!(discovered(ADDRESS, authorize).await.is_err(), "{authorize}");
    }
}

#[gpui::test]
async fn an_ended_token_is_renewed_once_for_every_process(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    let processes = [fixture.access(cx), fixture.access(cx), fixture.access(cx)];
    let tokens = futures::future::join_all(processes.iter().map(|access| access.token(None))).await;
    for token in tokens {
        assert_eq!(token, Ok("access-secret-1".to_string()));
    }
    assert_eq!(fixture.refreshes(), 1);
    assert_eq!(
        fixture.store.refresh_token().as_deref(),
        Some("refresh-secret-1"),
        "the server takes the first one no more"
    );
}

#[gpui::test]
async fn a_refused_token_is_renewed_unless_another_process_did(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    let (one, other) = (fixture.access(cx), fixture.access(cx));
    let first = one.token(None).await.unwrap();
    assert_eq!(other.token(None).await.as_ref(), Ok(&first));
    assert_eq!(fixture.refreshes(), 0);
    let second = one.token(Some(&first)).await.unwrap();
    assert_ne!(first, second);
    assert_eq!(other.token(Some(&first)).await, Ok(second));
    assert_eq!(fixture.refreshes(), 1);
}

#[gpui::test]
async fn a_renewal_outlives_whoever_asked_for_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    let access = fixture.access(cx);
    let asking = cx.spawn({
        let access = access.clone();
        async move |_| access.token(None).await
    });
    while fixture.refreshes() == 0 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(1));
    }
    assert_eq!(
        fixture.store.refresh_token().as_deref(),
        Some("refresh-secret-0"),
        "the server is still at it"
    );
    drop(asking);
    access.settle().await;
    assert_eq!(
        fixture.store.refresh_token().as_deref(),
        Some("refresh-secret-1")
    );
}

#[gpui::test]
async fn a_sign_in_too_long_for_one_item_is_kept_renewed_and_forgotten(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let long_session = |expires_at| OAuthSession {
        token_endpoint: Url::parse("https://auth.example.com/token").unwrap(),
        resource: fixture.address.clone(),
        client_registration: oauth::OAuthClientRegistration {
            client_id: "zode-client".into(),
            client_secret: None,
        },
        tokens: oauth::OAuthTokens {
            access_token: "a".repeat(LARGEST_ITEM),
            refresh_token: Some(format!(
                "refresh-secret-{}",
                fixture.server.generation.lock()
            )),
            expires_at: Some(expires_at),
        },
    };
    let cx_async = cx.to_async();

    let session = long_session(SystemTime::now() + Duration::from_secs(3600));
    fixture
        .sign_ins
        .save(&fixture.address, &session, &cx_async)
        .await
        .unwrap();
    assert!(fixture.store.items.lock().len() > 1);
    let read = fixture
        .sign_ins
        .load(&fixture.address, &cx_async)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.tokens.access_token, session.tokens.access_token);
    assert_eq!(read.tokens.refresh_token, session.tokens.refresh_token);
    assert_eq!(
        fixture.access(cx).token(None).await,
        Ok(session.tokens.access_token.clone())
    );

    // Renewed to tokens that fit one item, its parts are gone.
    let ended = long_session(SystemTime::now() - Duration::from_secs(5));
    fixture
        .sign_ins
        .save(&fixture.address, &ended, &cx_async)
        .await
        .unwrap();
    let renewed = fixture.access(cx).token(None).await.unwrap();
    assert_eq!(renewed, fixture.server.access_token());
    assert_eq!(fixture.store.items.lock().len(), 1);
    assert_eq!(
        fixture.store.session().unwrap().tokens.access_token,
        renewed
    );

    fixture
        .sign_ins
        .save(&fixture.address, &session, &cx_async)
        .await
        .unwrap();
    fixture
        .sign_ins
        .sign_out(&fixture.address, &cx_async)
        .await
        .unwrap();
    assert!(fixture.store.items.lock().is_empty());
}

#[gpui::test]
async fn a_sign_in_whose_old_parts_cannot_be_deleted_is_saved_and_told_of(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cx_async = cx.to_async();
    fixture.signed_in(false, cx).await;
    let mut long = fixture
        .sign_ins
        .load(&fixture.address, &cx_async)
        .await
        .unwrap()
        .unwrap();
    long.tokens.access_token = "a".repeat(LARGEST_ITEM);
    fixture
        .sign_ins
        .save(&fixture.address, &long, &cx_async)
        .await
        .unwrap();
    let running = fixture.access(cx);
    assert_eq!(running.token(None).await, Ok(long.tokens.access_token));
    let told_before = fixture
        .sign_ins
        .last_change(&fixture.address, &cx_async)
        .await;

    let parts_of_this_address = format!("{}/", credentials_key(&fixture.address));
    *fixture.store.refuses_deletes_of.lock() = Some(parts_of_this_address);
    fixture
        .sign_ins
        .sign_in(
            &fixture.address,
            &FakeSignIn::metadata(),
            |url| come_back(url, None),
            &cx_async,
        )
        .await
        .unwrap();

    let told = fixture
        .sign_ins
        .last_change(&fixture.address, &cx_async)
        .await;
    assert_ne!(told, told_before, "running agents are told");
    assert_eq!(running.token(None).await, Ok(fixture.server.access_token()));
}

#[gpui::test]
async fn a_renewal_that_could_not_be_saved_is_still_used(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    let access = fixture.access(cx);
    fixture.store.refuses_writes.store(true, Ordering::SeqCst);
    let first = access.token(None).await.unwrap();
    let second = access.token(Some(&first)).await.unwrap();
    assert_eq!(second, "access-secret-2");
    fixture.store.refuses_writes.store(false, Ordering::SeqCst);
    assert_eq!(
        access.token(Some(&second)).await.as_deref(),
        Ok("access-secret-3")
    );
    assert_eq!(
        fixture.store.refresh_token().as_deref(),
        Some("refresh-secret-3")
    );

    // Signed out, what is only in memory goes as well.
    fixture.store.refuses_writes.store(true, Ordering::SeqCst);
    let fourth = access.token(Some("access-secret-3")).await.unwrap();
    fixture
        .sign_ins
        .sign_out(&fixture.address, &cx.to_async())
        .await
        .unwrap();
    assert_eq!(
        access.token(Some(&fourth)).await,
        Err(AccessError::SignInNeeded)
    );
}

#[gpui::test]
async fn a_sign_out_during_a_renewal_lasts(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    let access = fixture.access(cx);
    let asking = cx.spawn(async move |_| access.token(None).await);
    while fixture.refreshes() == 0 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(1));
    }
    fixture
        .sign_ins
        .sign_out(&fixture.address, &cx.to_async())
        .await
        .unwrap();
    asking.await.unwrap();
    assert!(fixture.store.items.lock().is_empty());
    assert_eq!(
        fixture.access(cx).token(None).await,
        Err(AccessError::SignInNeeded)
    );
}

#[gpui::test]
async fn a_token_in_memory_goes_with_the_sign_in(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    fixture.signed_in(false, cx).await;
    let (access, other) = (fixture.access(cx), fixture.access(cx));
    let first = access.token(None).await.unwrap();
    assert_eq!(other.token(None).await.as_ref(), Ok(&first));

    fixture
        .sign_ins
        .sign_out(&fixture.address, &cx.to_async())
        .await
        .unwrap();
    assert_eq!(access.held(None).await, None);
    assert_eq!(access.token(None).await, Err(AccessError::SignInNeeded));

    // Whoever is signed in next is who it is used as.
    fixture
        .sign_ins
        .sign_in(
            &fixture.address,
            &FakeSignIn::metadata(),
            |url| come_back(url, None),
            &cx.to_async(),
        )
        .await
        .unwrap();
    let second = fixture.server.access_token();
    assert_ne!(first, second);
    assert_eq!(access.token(None).await.as_ref(), Ok(&second));
    assert_eq!(other.token(None).await.as_ref(), Ok(&second));

    // Nothing secret is where only the credential store should have it.
    for entry in std::fs::read_dir(&fixture.sign_ins.lock_directory).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("secret"), "{text}");
    }
}

#[gpui::test]
async fn an_ended_sign_in_is_told_from_a_server_in_trouble(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.signed_in(true, cx).await;
    *fixture.server.token_status.lock() = 503;
    assert!(matches!(
        fixture.access(cx).token(None).await,
        Err(AccessError::Unavailable(_))
    ));
    assert_eq!(
        fixture.store.refresh_token().as_deref(),
        Some("refresh-secret-0"),
        "it may work the next time"
    );
    *fixture.server.token_status.lock() = 400;
    assert_eq!(
        fixture.access(cx).token(None).await,
        Err(AccessError::SignInNeeded)
    );
}

#[test]
fn the_name_an_item_is_kept_under_holds_no_key() {
    let url = |url: &str| Url::parse(url).unwrap();
    let plain = url(ADDRESS);
    let one = url("https://me:pw-secret@mcp.example.com/mcp?key=secret-1");
    let other = url("https://mcp.example.com/mcp?key=secret-2");
    assert!(!credentials_key(&one).contains("secret"));
    assert!(!is_same_sign_in(&one, &other));
    assert!(!is_same_sign_in(&plain, &other));
    assert!(is_same_sign_in(
        &plain,
        &url("https://MCP.example.com/mcp/")
    ));
}
