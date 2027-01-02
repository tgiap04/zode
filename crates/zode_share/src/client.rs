//! The calls to the share service. Nothing sent from here holds the link key,
//! the password or `K_pw`, and no error message holds a response body.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::AsyncReadExt as _;
use http_client::{AsyncBody, HttpClient, Request};
use i18n::{mark, tr_message};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};
use zode_account::PlanLimit;

use crate::audience::{NewAudience, if_readable};
use crate::crypto::PasswordMeta;
use crate::{
    Audience, AudienceChange, SealedShare, ShareError, ShareLink, ShareSummary, Team, clean_name,
    link,
};

/// What is uploaded beside the blob.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Meta<'a> {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<&'a PasswordMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audience: Option<&'a NewAudience>,
}

#[derive(Deserialize)]
struct CreatedResponse {
    id: String,
    url: String,
}

/// Uploads a sealed share in one request and returns its link.
///
/// A link the server made but whose address cannot be used is deleted here:
/// its key is about to be lost, and it would stay live with nobody able to
/// open it. [`ShareError::MayExist`] says that could not be ruled out.
pub async fn create(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    web_url: &str,
    share: SealedShare,
) -> Result<ShareLink, ShareError> {
    let meta = serde_json::to_vec(&Meta {
        kind: share.kind.as_str(),
        name: share.name.as_deref(),
        expires_in_days: share.expires_in_days,
        password: share.sealed.password.as_ref(),
        audience: share.audience.as_ref(),
    })
    .map_err(|_| unbuildable())?;
    let boundary = boundary().ok_or_else(unbuildable)?;
    let body = multipart(&boundary, &meta, &share.sealed.blob);

    let request = authorized(api_url, access_token, "shares", "POST")
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(AsyncBody::from(body))
        .map_err(|_| unbuildable())?;
    let (status, body) =
        send(http_client, request, "upload")
            .await
            .map_err(|failure| match failure {
                NoAnswer::NeverSent(error) => error,
                NoAnswer::Lost(error) => may_exist(error),
            })?;
    if !(200..300).contains(&status) {
        log::warn!("share upload: HTTP {status}");
    }

    // A 404 here is the whole route missing, not one link.
    if status == 404 {
        return Err(ShareError::Unavailable);
    }
    // The service can fail after it has stored the upload, and so can anything
    // in front of it. Every refusal below 500 comes before that.
    if status >= 500 {
        return Err(ShareError::MayExist(tr_message!(
            "the server answered {status}",
            status
        )));
    }
    // A server from before links could be restricted refuses the whole upload,
    // and never makes one that is open to anyone instead.
    if status == 400
        && share.audience.is_some()
        && error_slug(&body).as_deref() == Some("invalid_meta")
    {
        return Err(ShareError::Rejected(
            mark("it did not accept who may open the link").into(),
        ));
    }
    classify(status, &body, web_url)?;
    let created: CreatedResponse = serde_json::from_str(&body).map_err(|_| {
        log::warn!("share upload: HTTP {status} with an answer that could not be read");
        may_exist(unusable_answer())
    })?;
    match link::with_key(&created.url, web_url, &share.sealed.link_key) {
        Ok(url) => Ok(ShareLink {
            id: created.id,
            url,
        }),
        Err(refused) => {
            log::warn!("share upload: the address answered for the link cannot be used");
            match delete(http_client, api_url, access_token, &created.id).await {
                Ok(()) => Err(refused),
                Err(_) => {
                    // Only what has the shape of an id is written down.
                    let id = Some(created.id.as_str()).filter(|id| is_link_id(id));
                    log::warn!("share link {} is left live", id.unwrap_or("of unknown id"));
                    Err(may_exist(refused))
                }
            }
        }
    }
}

/// The same failure, for a request after which a link may be on the server.
fn may_exist(error: ShareError) -> ShareError {
    match error {
        ShareError::Unreachable(detail) | ShareError::Rejected(detail) => {
            ShareError::MayExist(detail)
        }
        other => other,
    }
}

/// The account's links.
pub async fn list(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<ShareSummary>, ShareError> {
    let request = authorized(api_url, access_token, "shares", "GET")
        .body(AsyncBody::default())
        .map_err(|_| unbuildable())?;
    let (status, body) = send(http_client, request, "listing").await?;
    if status == 404 {
        return Err(ShareError::Unavailable);
    }
    classify(status, &body, &zode_account::web_url())?;
    let mut links: Vec<ShareSummary> =
        serde_json::from_str(&body).map_err(|_| unusable_answer())?;
    // A server from before deleted links were erased still lists them.
    links.retain(|link| !link.revoked);
    Ok(links)
}

/// Gives a link another name, or none when nothing is left of `name`. Returns
/// the name it has now.
pub async fn rename(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    id: &str,
    name: &str,
) -> Result<Option<String>, ShareError> {
    #[derive(Serialize)]
    struct Rename<'a> {
        name: Option<&'a str>,
    }

    check_link_id(id)?;
    let name = clean_name(name);
    let body = serde_json::to_vec(&Rename {
        name: name.as_deref(),
    })
    .map_err(|_| unbuildable())?;
    let request = authorized(api_url, access_token, &format!("shares/{id}"), "PATCH")
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(body))
        .map_err(|_| unbuildable())?;
    let what = format!("rename of link {id}");
    let (status, body) = send(http_client, request, &what).await?;
    if !(200..300).contains(&status) {
        log::warn!("share {what}: HTTP {status}");
    }
    if status == 404 {
        return Err(missing_link_or_route(&body));
    }
    classify(status, &body, &zode_account::web_url())?;
    Ok(name)
}

/// Changes who may open a link. Returns who may now.
pub async fn change_audience(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    id: &str,
    change: &AudienceChange,
) -> Result<Audience, ShareError> {
    #[derive(Deserialize)]
    struct Changed {
        #[serde(deserialize_with = "if_readable")]
        audience: Option<Audience>,
    }

    check_link_id(id)?;
    let body = serde_json::to_vec(change).map_err(|_| unbuildable())?;
    let request = authorized(
        api_url,
        access_token,
        &format!("shares/{id}/audience"),
        "PATCH",
    )
    .header("Content-Type", "application/json")
    .body(AsyncBody::from(body))
    .map_err(|_| unbuildable())?;
    let what = format!("change of who may open link {id}");
    let (status, body) =
        send(http_client, request, &what)
            .await
            .map_err(|failure| match failure {
                NoAnswer::NeverSent(error) => error,
                NoAnswer::Lost(error) => may_have_changed(error),
            })?;
    if !(200..300).contains(&status) {
        log::warn!("share {what}: HTTP {status}");
    }
    if status == 404 {
        return Err(missing_link_or_route(&body));
    }
    if status == 400 && error_slug(&body).as_deref() != Some("team_not_found") {
        return Err(ShareError::Rejected(
            mark("it did not accept one of the addresses, and changed nothing").into(),
        ));
    }
    if status >= 500 {
        return Err(ShareError::MayHaveChanged(tr_message!(
            "the server answered {status}",
            status
        )));
    }
    classify(status, &body, &zode_account::web_url())?;
    serde_json::from_str::<Changed>(&body)
        .ok()
        .and_then(|changed| changed.audience)
        .ok_or_else(|| may_have_changed(unusable_answer()))
}

/// The same failure, for a request after which a change may have been made.
fn may_have_changed(error: ShareError) -> ShareError {
    match error {
        ShareError::Unreachable(detail) | ShareError::Rejected(detail) => {
            ShareError::MayHaveChanged(detail)
        }
        other => other,
    }
}

/// The live team with this username, or `None` when there is none.
pub async fn find_team(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    handle: &str,
) -> Result<Option<Team>, ShareError> {
    // It becomes a path segment.
    if !is_link_id(handle) {
        return Ok(None);
    }
    let request = authorized(
        api_url,
        access_token,
        &format!("shares/teams/{handle}"),
        "GET",
    )
    .body(AsyncBody::default())
    .map_err(|_| unbuildable())?;
    let (status, body) = send(http_client, request, "team lookup").await?;
    if status == 404 {
        return if error_slug(&body).as_deref() == Some("team_not_found") {
            Ok(None)
        } else {
            Err(ShareError::Unavailable)
        };
    }
    classify(status, &body, &zode_account::web_url())?;
    serde_json::from_str(&body)
        .map(Some)
        .map_err(|_| unusable_answer())
}

/// A 404 for one link, told from a server that has no such route.
fn missing_link_or_route(body: &str) -> ShareError {
    if error_slug(body).as_deref() == Some("not_found") {
        ShareError::Rejected(mark("that link no longer exists").into())
    } else {
        ShareError::Unavailable
    }
}

/// Deletes a link. One already gone counts as deleted, and only the service can
/// say that it is: with sharing switched off, every address is a 404.
pub async fn delete(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    id: &str,
) -> Result<(), ShareError> {
    check_link_id(id)?;
    let request = authorized(api_url, access_token, &format!("shares/{id}"), "DELETE")
        .body(AsyncBody::default())
        .map_err(|_| unbuildable())?;
    let what = format!("deletion of link {id}");
    let (status, body) = send(http_client, request, &what).await?;
    if status == 410 || (status == 404 && error_slug(&body).as_deref() == Some("not_found")) {
        return Ok(());
    }
    if !(200..300).contains(&status) {
        log::warn!("share {what}: HTTP {status}");
    }
    if status == 404 {
        return Err(ShareError::Unavailable);
    }
    classify(status, &body, &zode_account::web_url())
}

/// The id becomes a path segment, so only what an id is made of is let in.
fn check_link_id(id: &str) -> Result<(), ShareError> {
    if is_link_id(id) {
        Ok(())
    } else {
        Err(ShareError::Rejected(
            mark("that is not the id of a link").into(),
        ))
    }
}

fn is_link_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn authorized(
    api_url: &str,
    access_token: &str,
    path: &str,
    method: &str,
) -> http_client::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(format!("{api_url}/{path}"))
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {access_token}"))
}

/// `what` names the request in the log. The transport's own error text is left
/// out of it: it quotes the address.
async fn send(
    http_client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
    what: &str,
) -> Result<(u16, String), NoAnswer> {
    let mut response = http_client.send(request).await.map_err(|error| {
        let unreachable = ShareError::Unreachable(mark("the endpoint could not be reached").into());
        if never_connected(&error) {
            log::warn!("share {what}: no connection could be made");
            NoAnswer::NeverSent(unreachable)
        } else {
            log::warn!("share {what}: no response came back");
            NoAnswer::Lost(unreachable)
        }
    })?;
    let status = response.status().as_u16();
    let mut body = String::new();
    if response.body_mut().read_to_string(&mut body).await.is_err() {
        log::warn!("share {what}: HTTP {status}, and the answer could not be read");
        return Err(NoAnswer::Lost(ShareError::Unreachable(
            mark("the response could not be read").into(),
        )));
    }
    Ok((status, body))
}

/// A request that got no usable answer, and whether the server can have seen it.
enum NoAnswer {
    NeverSent(ShareError),
    Lost(ShareError),
}

impl From<NoAnswer> for ShareError {
    fn from(failure: NoAnswer) -> Self {
        match failure {
            NoAnswer::NeverSent(error) | NoAnswer::Lost(error) => error,
        }
    }
}

/// Only what is known not to have left counts; any other failure may have come
/// after the server had the request.
fn never_connected(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(reqwest::Error::is_connect)
}

/// What the server calls the error. Only this, never the whole body: an answer
/// can echo what was sent.
fn error_slug(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: String,
    }
    serde_json::from_str::<ErrorBody>(body)
        .map(|parsed| parsed.error)
        .ok()
}

fn classify(status: u16, body: &str, web_url: &str) -> Result<(), ShareError> {
    let slug = || error_slug(body);
    match status {
        200..300 => Ok(()),
        // A 403 is a refusal of this request, not of the session.
        401 => Err(ShareError::Unauthorized),
        402 => Err(ShareError::PlanLimit(PlanLimit::from_body(body, web_url))),
        409 if slug().as_deref() == Some("share_hard_limit") => Err(ShareError::ServiceLinkLimit),
        413 => Err(ShareError::ServiceSizeLimit),
        400 if slug().as_deref() == Some("team_not_found") => Err(ShareError::Rejected(
            mark("a team in the list is no longer active; remove it and try again").into(),
        )),
        409 if slug().as_deref() == Some("share_audience_full") => Err(ShareError::Rejected(
            mark("a link can be for 50 people and 10 teams at most").into(),
        )),
        409 if slug().as_deref() == Some("link_is_public") => Err(ShareError::Rejected(
            mark("the link was opened to anyone from somewhere else; refresh the list and choose again").into(),
        )),
        429 => Err(ShareError::Rejected(
            mark("too many requests; wait a moment and try again").into(),
        )),
        500.. => Err(ShareError::Unreachable(tr_message!(
            "the server answered {status}",
            status
        ))),
        _ => Err(ShareError::Rejected(
            slug().unwrap_or_else(|| format!("http_{status}")).into(),
        )),
    }
}

fn unbuildable() -> ShareError {
    ShareError::Failed(mark("the request could not be built").into())
}

fn unusable_answer() -> ShareError {
    ShareError::Rejected(mark("the share service answered with unusable JSON").into())
}

/// Random, so that no content can contain it.
fn boundary() -> Option<String> {
    let mut bytes = [0; 24];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(format!("zode-share-{}", URL_SAFE_NO_PAD.encode(bytes)))
}

/// The two parts the server reads: `meta` as JSON and `blob` as bytes.
fn multipart(boundary: &str, meta: &[u8], blob: &[u8]) -> Vec<u8> {
    let meta_headers = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"meta\"\r\n\
         Content-Type: application/json\r\n\r\n"
    );
    let blob_headers = format!(
        "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"blob\"; filename=\"blob\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    );
    let closing = format!("\r\n--{boundary}--\r\n");
    [
        meta_headers.as_bytes(),
        meta,
        blob_headers.as_bytes(),
        blob,
        closing.as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShareKind, ShareOptions, open, seal};
    use futures::executor::block_on;
    use http_client::{FakeHttpClient, Response};
    use std::sync::Mutex;
    use zode_account::PlanLimitReason;

    const API: &str = "http://test.invalid/api";
    const WEB: &str = "https://zodekit.com";
    const CREATED: &str = r#"{"id":"abc","url":"https://zodekit.com/share/query/abc"}"#;
    const PASSWORD: &str = "correct horse battery";

    struct Seen {
        method: String,
        uri: String,
        headers: String,
        content_type: String,
        body: Vec<u8>,
    }

    /// A server that records each request and always answers the same.
    fn server(status: u16, answer: &'static str) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<Seen>>>) {
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let recorded = seen.clone();
        let client = FakeHttpClient::create(move |mut request| {
            let recorded = recorded.clone();
            async move {
                let mut body = Vec::new();
                request.body_mut().read_to_end(&mut body).await?;
                let content_type = request
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                recorded.lock().expect("not poisoned").push(Seen {
                    method: request.method().to_string(),
                    uri: request.uri().to_string(),
                    headers: format!("{:?}", request.headers()),
                    content_type,
                    body,
                });
                Ok(Response::builder().status(status).body(answer.into())?)
            }
        });
        (client, seen)
    }

    fn sealed(password: Option<&str>) -> SealedShare {
        seal(
            ShareKind::Query,
            b"{\"secret\":\"rows\"}",
            ShareOptions {
                name: None,
                expires_in_days: Some(30),
                password,
                audience: &Audience::Anyone,
            },
        )
        .expect("seals")
    }

    /// A server that answers the upload one way and everything else another.
    fn answering(
        upload: (u16, &'static str),
        delete: u16,
    ) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<String>>>) {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = seen.clone();
        let client = FakeHttpClient::create(move |request| {
            let recorded = recorded.clone();
            async move {
                recorded.lock().expect("not poisoned").push(format!(
                    "{} {}",
                    request.method(),
                    request.uri().path()
                ));
                let (status, answer) = if request.method().as_str() == "POST" {
                    upload
                } else {
                    (delete, "{}")
                };
                Ok(Response::builder().status(status).body(answer.into())?)
            }
        });
        (client, seen)
    }

    thread_local! {
        static LOGGED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Keeps what each test's own thread logged.
    struct Capture;

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            LOGGED.with_borrow_mut(|lines| lines.push(record.args().to_string()));
        }

        fn flush(&self) {}
    }

    /// Everything logged while `call` ran.
    fn logged(call: impl FnOnce()) -> String {
        static CAPTURE: Capture = Capture;
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&CAPTURE).expect("no other logger in this binary");
            log::set_max_level(log::LevelFilter::Trace);
        });
        LOGGED.with_borrow_mut(Vec::clear);
        call();
        LOGGED.with_borrow(|lines| lines.join("\n"))
    }

    /// Whatever a log line holds, it must not be any of these.
    fn assert_holds_no_secret(lines: &str) {
        for secret in [
            "token-1",
            "test.invalid",
            "https://",
            "#",
            "eyJ-echoed",
            PASSWORD,
        ] {
            assert!(!lines.contains(secret), "{secret} is logged: {lines}");
        }
    }

    #[test]
    fn a_failed_upload_is_logged_with_its_status_and_nothing_else() {
        let (client, _) = server(500, r#"{"error":"eyJ-echoed"}"#);
        let lines = logged(|| {
            create_on(&client, sealed(Some(PASSWORD))).expect_err("down");
        });
        assert!(lines.contains("500"), "{lines}");
        assert_holds_no_secret(&lines);

        // What the transport says can name the address and more.
        let lost: Arc<dyn HttpClient> = FakeHttpClient::create(|_| async {
            Err(anyhow::anyhow!(
                "reset for https://test.invalid/api with token-1"
            ))
        });
        let lines = logged(|| {
            create_on(&lost, sealed(None)).expect_err("lost");
        });
        assert!(!lines.is_empty(), "a lost answer is logged");
        assert_holds_no_secret(&lines);
    }

    #[test]
    fn a_link_left_live_is_logged_with_its_id() {
        let (client, _) = answering((201, OFF_ORIGIN), 500);
        let lines = logged(|| {
            create_on(&client, sealed(None)).expect_err("refused");
        });
        assert!(
            lines.contains("abc") && lines.contains("left live"),
            "{lines}"
        );
        assert_holds_no_secret(&lines);
    }

    #[test]
    fn a_failed_deletion_is_logged_with_the_id_and_status() {
        let (client, _) = server(503, r#"{"error":"eyJ-echoed"}"#);
        let lines = logged(|| {
            block_on(delete(&client, API, "token-1", "abc")).expect_err("down");
        });
        assert!(lines.contains("abc") && lines.contains("503"), "{lines}");
        assert_holds_no_secret(&lines);
    }

    const OFF_ORIGIN: &str = r#"{"id":"abc","url":"https://evil.example/abc"}"#;

    #[test]
    fn a_link_that_cannot_be_used_is_deleted_at_once() {
        let (client, seen) = answering((201, OFF_ORIGIN), 200);
        let error = create_on(&client, sealed(None)).expect_err("refused");
        assert!(matches!(error, ShareError::Rejected(_)), "{error:?}");
        assert_eq!(
            *seen.lock().expect("not poisoned"),
            ["POST /api/shares", "DELETE /api/shares/abc"]
        );
    }

    #[test]
    fn a_link_that_cannot_be_used_or_deleted_is_said_to_exist() {
        let (client, _) = answering((201, OFF_ORIGIN), 500);
        let error = create_on(&client, sealed(None)).expect_err("refused");
        assert!(matches!(error, ShareError::MayExist(_)), "{error:?}");
    }

    #[test]
    fn an_upload_without_a_usable_answer_may_have_made_a_link() {
        let lost: Arc<dyn HttpClient> =
            FakeHttpClient::create(|_| async { Err(std::io::Error::other("reset").into()) });
        let error = create_on(&lost, sealed(None)).expect_err("lost");
        assert!(matches!(error, ShareError::MayExist(_)), "{error:?}");
        for (status, answer) in [(201, "<html>"), (502, ""), (504, "")] {
            let (client, _) = server(status, answer);
            let error = create_on(&client, sealed(None)).expect_err("unconfirmed");
            assert!(
                matches!(error, ShareError::MayExist(_)),
                "{status} {error:?}"
            );
        }
        // The service may fail after it has stored the upload, and so may
        // whatever stands in front of it.
        for status in [500, 502, 503, 504, 520, 522, 524] {
            let (client, _) = server(status, "{}");
            let error = create_on(&client, sealed(None)).expect_err("down");
            assert!(
                matches!(error, ShareError::MayExist(_)),
                "{status} {error:?}"
            );
        }
        // These are answered before anything is stored.
        for status in [400, 401, 402, 403, 404, 409, 413, 429] {
            let (client, _) = server(status, "{}");
            let error = create_on(&client, sealed(None)).expect_err("refused");
            assert!(
                !matches!(error, ShareError::MayExist(_)),
                "{status} {error:?}"
            );
        }
    }

    /// With the client the editor really uses, against a port nobody listens on.
    #[test]
    fn an_upload_that_never_connected_made_no_link() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
            listener.local_addr().expect("an address").port()
        };
        let client: Arc<dyn HttpClient> = Arc::new(reqwest_client::ReqwestClient::new());
        let error = block_on(create(
            &client,
            &format!("http://127.0.0.1:{port}/api"),
            "token-1",
            WEB,
            sealed(None),
        ))
        .expect_err("nobody is there");
        assert!(matches!(error, ShareError::Unreachable(_)), "{error:?}");
    }

    /// Taking the request and hanging up is another matter.
    #[test]
    fn an_upload_that_was_hung_up_on_may_have_made_a_link() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        let server = std::thread::spawn(move || {
            use std::io::Read as _;
            let (mut stream, _) = listener.accept().expect("a caller");
            stream.read(&mut [0; 1024]).expect("a request")
        });
        let client: Arc<dyn HttpClient> = Arc::new(reqwest_client::ReqwestClient::new());
        let error = block_on(create(
            &client,
            &format!("http://127.0.0.1:{port}/api"),
            "token-1",
            WEB,
            sealed(None),
        ))
        .expect_err("hung up");
        server.join().expect("served");
        assert!(matches!(error, ShareError::MayExist(_)), "{error:?}");
    }

    #[test]
    fn content_past_the_service_limit_is_refused_before_it_is_encrypted() {
        let most = crate::MAX_BLOB_BYTES - crate::BLOB_OVERHEAD;
        let sealing = |length: usize| {
            seal(
                ShareKind::Query,
                &vec![b'a'; length],
                ShareOptions {
                    name: None,
                    expires_in_days: None,
                    password: None,
                    audience: &Audience::Anyone,
                },
            )
        };
        assert_eq!(
            sealing(most).map(|share| share.sealed.blob.len()).ok(),
            Some(crate::MAX_BLOB_BYTES),
            "the exact maximum passes, as it does on the server"
        );
        assert_eq!(sealing(most + 1).err(), Some(ShareError::ServiceSizeLimit));
    }

    fn create_on(
        client: &Arc<dyn HttpClient>,
        share: SealedShare,
    ) -> Result<ShareLink, ShareError> {
        block_on(create(client, API, "token-1", WEB, share))
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// The parts of a multipart body as (headers, bytes).
    fn parts(content_type: &str, body: &[u8]) -> Vec<(String, Vec<u8>)> {
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("a multipart content type");
        let delimiter = format!("--{boundary}").into_bytes();
        let mut starts = Vec::new();
        for index in 0..body.len() {
            if body.get(index..index + delimiter.len()) == Some(delimiter.as_slice()) {
                starts.push(index);
            }
        }
        assert_eq!(
            body.get(starts.last().copied().unwrap_or_default() + delimiter.len()..),
            Some(b"--\r\n".as_slice()),
            "the body is closed"
        );
        starts
            .windows(2)
            .map(|pair| {
                let part = body
                    .get(pair[0] + delimiter.len() + 2..pair[1] - 2)
                    .expect("a part");
                let split = (0..part.len())
                    .find(|&index| part.get(index..index + 4) == Some(b"\r\n\r\n".as_slice()))
                    .expect("headers end");
                (
                    String::from_utf8(part.get(..split).unwrap_or_default().to_vec())
                        .expect("headers are text"),
                    part.get(split + 4..).unwrap_or_default().to_vec(),
                )
            })
            .collect()
    }

    #[test]
    fn a_created_link_is_the_servers_address_with_the_key_after_the_hash() {
        let (client, seen) = server(201, CREATED);
        let link = create_on(&client, sealed(None)).expect("created");
        assert_eq!(link.id, "abc");
        let (address, key) = link.url.split_once('#').expect("a key");
        assert_eq!(address, "https://zodekit.com/share/query/abc");
        assert_eq!(URL_SAFE_NO_PAD.decode(key).expect("base64url").len(), 32);

        let seen = seen.lock().expect("not poisoned");
        assert_eq!(seen.len(), 1, "one request");
        let request = &seen[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.uri, format!("{API}/shares"));
        assert!(request.headers.contains("Bearer token-1"));

        let parts = parts(&request.content_type, &request.body);
        assert_eq!(parts.len(), 2, "meta and blob");
        assert!(parts[0].0.contains("name=\"meta\""));
        let meta: serde_json::Value = serde_json::from_slice(&parts[0].1).expect("JSON");
        assert_eq!(
            meta,
            serde_json::json!({ "kind": "query", "expiresInDays": 30 })
        );
        assert!(parts[1].0.contains("name=\"blob\""));
        assert!(parts[1].0.contains("application/octet-stream"));
        assert_eq!(
            open("query", key, None, &parts[1].1).as_deref(),
            Some(b"{\"secret\":\"rows\"}".as_slice()),
            "what was uploaded opens with the key in the link"
        );
    }

    #[test]
    fn neither_the_key_nor_the_password_nor_its_key_leaves_in_the_request() {
        let (client, seen) = server(201, CREATED);
        let link = create_on(&client, sealed(Some(PASSWORD))).expect("created");
        let (_, key) = link.url.split_once('#').expect("a key");
        let key_bytes = URL_SAFE_NO_PAD.decode(key).expect("base64url");

        let seen = seen.lock().expect("not poisoned");
        let request = &seen[0];
        let parts = parts(&request.content_type, &request.body);
        let meta: serde_json::Value = serde_json::from_slice(&parts[0].1).expect("JSON");
        let password = meta["password"].as_object().expect("password meta");
        let mut fields: Vec<&str> = password.keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["iterations", "salt", "verifier"]);
        let salt = URL_SAFE_NO_PAD
            .decode(meta["password"]["salt"].as_str().expect("salt"))
            .expect("base64url");
        let mut derived = [0; 64];
        ring::pbkdf2::derive(
            ring::pbkdf2::PBKDF2_HMAC_SHA256,
            std::num::NonZeroU32::new(600_000).expect("not zero"),
            &salt,
            PASSWORD.as_bytes(),
            &mut derived,
        );
        let password_key = &derived[..32];
        for (name, secret) in [
            ("link key", key.as_bytes()),
            ("link key bytes", key_bytes.as_slice()),
            ("password", PASSWORD.as_bytes()),
            ("K_pw bytes", password_key),
            ("K_pw", URL_SAFE_NO_PAD.encode(password_key).as_bytes()),
        ] {
            assert!(!contains(&request.body, secret), "{name} is in the body");
            assert!(
                !contains(request.headers.as_bytes(), secret),
                "{name} is in a header"
            );
            assert!(
                !contains(request.uri.as_bytes(), secret),
                "{name} is in the address"
            );
        }
    }

    #[test]
    fn printing_a_link_does_not_print_its_key() {
        let (client, _) = server(201, CREATED);
        let link = create_on(&client, sealed(None)).expect("created");
        let (_, key) = link.url.split_once('#').expect("a key");
        assert!(!format!("{link:?}").contains(key));
    }

    #[test]
    fn an_address_off_the_web_origin_is_an_error_not_a_link() {
        let (client, _) = server(201, r#"{"id":"abc","url":"https://evil.example/abc"}"#);
        let error = create_on(&client, sealed(None)).expect_err("refused");
        assert!(matches!(error, ShareError::Rejected(_)), "{error:?}");
    }

    #[test]
    fn a_402_is_a_plan_refusal_with_its_own_reason() {
        for (answer, reason) in [
            (
                r#"{"error":"share_quota_exceeded","limit":5,"used":5}"#,
                PlanLimitReason::ShareQuotaExceeded,
            ),
            (
                r#"{"error":"share_too_large","limit":10,"used":20}"#,
                PlanLimitReason::ShareTooLarge,
            ),
            (
                r#"{"error":"share_expiry_not_in_plan","limit":30}"#,
                PlanLimitReason::ShareExpiryNotInPlan,
            ),
            (
                r#"{"error":"share_password_not_in_plan"}"#,
                PlanLimitReason::SharePasswordNotInPlan,
            ),
            (
                r#"{"error":"feature_not_in_plan"}"#,
                PlanLimitReason::FeatureNotInPlan,
            ),
        ] {
            let (client, _) = server(402, answer);
            match create_on(&client, sealed(None)) {
                Err(ShareError::PlanLimit(limit)) => assert_eq!(limit.reason, reason),
                other => panic!("{answer} gave {other:?}"),
            }
        }
    }

    #[test]
    fn each_refusal_that_is_not_the_plans_is_told_apart() {
        for (status, answer, expected) in [
            (401, "{}", ShareError::Unauthorized),
            (404, "{}", ShareError::Unavailable),
            (
                409,
                r#"{"error":"share_hard_limit"}"#,
                ShareError::ServiceLinkLimit,
            ),
            (
                413,
                r#"{"error":"share_too_large"}"#,
                ShareError::ServiceSizeLimit,
            ),
            (413, "<html>", ShareError::ServiceSizeLimit),
        ] {
            let (client, _) = server(status, answer);
            assert_eq!(
                create_on(&client, sealed(None)),
                Err(expected),
                "{status} {answer}"
            );
        }
        for (status, answer) in [
            (409, r#"{"error":"other"}"#),
            (400, r#"{"error":"Bad Request","message":"eyJ-echoed"}"#),
            (429, "{}"),
            (403, "{}"),
        ] {
            let (client, _) = server(status, answer);
            let error = create_on(&client, sealed(None)).expect_err("refused");
            assert!(matches!(error, ShareError::Rejected(_)), "{error:?}");
            assert!(!error.to_string().contains("eyJ-echoed"), "{error}");
        }
    }

    #[test]
    fn the_accounts_links_are_listed() {
        let (client, seen) = server(
            200,
            r#"[{"id":"abc","name":"Q4 orders","kind":"query",
                "createdAt":"2026-12-31T10:00:00.000Z","expiresAt":null,
                "size":120,"views":3,"planLapsed":true},
                {"id":"old","kind":"query","createdAt":"2026-12-30T10:00:00.000Z",
                "revoked":true}]"#,
        );
        let links = block_on(list(&client, API, "token-1")).expect("listed");
        assert_eq!(
            links,
            vec![ShareSummary {
                id: "abc".into(),
                name: Some("Q4 orders".into()),
                kind: "query".into(),
                created_at: "2026-12-31T10:00:00.000Z".into(),
                expires_at: None,
                size: 120,
                views: 3,
                revoked: false,
                plan_lapsed: true,
                audience: None,
            }]
        );
        let seen = seen.lock().expect("not poisoned");
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].uri, format!("{API}/shares"));
        assert!(seen[0].headers.contains("Bearer token-1"));
    }

    #[test]
    fn deleting_goes_by_id_and_a_link_already_gone_is_fine() {
        for (status, answer) in [(204, ""), (404, r#"{"error":"not_found"}"#), (410, "")] {
            let (client, seen) = server(status, answer);
            assert_eq!(
                block_on(delete(&client, API, "t", "a-_9")),
                Ok(()),
                "{status}"
            );
            let seen = seen.lock().expect("not poisoned");
            assert_eq!(seen[0].method, "DELETE");
            assert_eq!(seen[0].uri, format!("{API}/shares/a-_9"));
        }
        let (client, _) = server(401, "{}");
        assert_eq!(
            block_on(delete(&client, API, "t", "abc")),
            Err(ShareError::Unauthorized)
        );
    }

    /// Sharing switched off for a while keeps the links, and they open again
    /// with it.
    #[test]
    fn a_server_with_sharing_switched_off_has_deleted_nothing() {
        for answer in [r#"{"error":"Not Found","statusCode":404}"#, "{}", ""] {
            let (client, _) = server(404, answer);
            assert_eq!(
                block_on(delete(&client, API, "t", "abc")),
                Err(ShareError::Unavailable),
                "{answer}"
            );
        }
    }

    #[test]
    fn renaming_sends_the_name_as_the_service_takes_it() {
        for (typed, name, sent) in [
            (
                "  Q4\torders ",
                Some("Q4 orders"),
                r#"{"name":"Q4 orders"}"#,
            ),
            ("  ", None, r#"{"name":null}"#),
        ] {
            let (client, seen) = server(200, "{}");
            let lines = logged(|| {
                assert_eq!(
                    block_on(rename(&client, API, "token-1", "a-_9", typed)),
                    Ok(name.map(Into::into))
                );
            });
            assert!(!lines.contains("orders"), "{lines}");
            let seen = seen.lock().expect("not poisoned");
            assert_eq!(seen[0].method, "PATCH");
            assert_eq!(seen[0].uri, format!("{API}/shares/a-_9"));
            assert_eq!(seen[0].content_type, "application/json");
            assert_eq!(seen[0].body, sent.as_bytes());
        }
    }

    #[test]
    fn a_name_that_was_not_saved_is_an_error() {
        let renamed = |status, answer| {
            let (client, _) = server(status, answer);
            let mut outcome = Ok(None);
            let lines = logged(|| {
                outcome = block_on(rename(&client, API, "t", "abc", "Q4 orders"));
            });
            assert!(!lines.contains("orders"), "{lines}");
            outcome.expect_err("not saved")
        };
        assert!(matches!(
            renamed(404, r#"{"error":"not_found"}"#),
            ShareError::Rejected(_)
        ));
        // A server from before links could be renamed.
        assert_eq!(
            renamed(404, r#"{"error":"Not Found","statusCode":404}"#),
            ShareError::Unavailable
        );
        assert_eq!(renamed(401, "{}"), ShareError::Unauthorized);
        assert!(matches!(renamed(500, "{}"), ShareError::Unreachable(_)));
    }

    fn readers() -> Audience {
        Audience::Only(crate::Readers {
            emails: vec!["lan@x.vn".into()],
            teams: vec![core()],
        })
    }

    fn core() -> Team {
        Team {
            id: "t1".into(),
            handle: Some("core".into()),
            name: Some("Core".into()),
        }
    }

    fn sealed_for(audience: &Audience) -> SealedShare {
        let options = ShareOptions {
            name: None,
            expires_in_days: None,
            password: None,
            audience,
        };
        seal(ShareKind::Query, b"{}", options).expect("seals")
    }

    #[test]
    fn an_upload_says_who_it_is_for_only_when_it_is_not_for_anyone() {
        let sent = |audience: &Audience| {
            let (client, seen) = server(201, CREATED);
            create_on(&client, sealed_for(audience)).expect("created");
            let seen = seen.lock().expect("not poisoned");
            String::from_utf8_lossy(&seen[0].body).into_owned()
        };
        assert!(
            sent(&readers()).contains(r#""audience":{"emails":["lan@x.vn"],"teamIds":["t1"]}"#)
        );
        assert!(!sent(&Audience::Anyone).contains("audience"));
    }

    #[test]
    fn a_server_that_cannot_restrict_makes_no_link() {
        let (client, seen) = server(400, r#"{"error":"invalid_meta"}"#);
        let error = create_on(&client, sealed_for(&readers())).expect_err("refused");
        assert!(error.to_string().contains("who may open"), "{error}");
        assert_eq!(
            seen.lock().expect("not poisoned").len(),
            1,
            "not tried again"
        );
    }

    #[test]
    fn who_may_open_a_listed_link_is_read_or_left_unsaid() {
        for (field, expected) in [
            ("", None),
            (r#","audience":null"#, Some(Audience::Anyone)),
            (
                r#","audience":{"emails":[],"teams":[]}"#,
                Some(Audience::Only(crate::Readers::default())),
            ),
            (
                r#","audience":{"emails":["lan@x.vn"],"teams":[{"id":"t1","handle":"core","name":"Core"}]}"#,
                Some(readers()),
            ),
            (r#","audience":{"emails":["lan@x.vn"]}"#, None),
            (r#","audience":"anyone""#, None),
        ] {
            let link: ShareSummary = serde_json::from_str(&format!(
                r#"{{"id":"abc","kind":"query","createdAt":"x"{field}}}"#
            ))
            .expect("the rest of the link is not lost");
            assert_eq!(link.audience, expected, "{field}");
        }
    }

    #[test]
    fn a_change_of_who_may_open_a_link_answers_with_who_may_now() {
        let change = AudienceChange::between(&Audience::Anyone, &readers()).expect("differs");
        let (client, seen) = server(
            200,
            r#"{"audience":{"emails":["lan@x.vn"],"teams":[{"id":"t1","handle":"core","name":"Core"}]}}"#,
        );
        let lines = logged(|| {
            assert_eq!(
                block_on(change_audience(&client, API, "t", "a-_9", &change)),
                Ok(readers())
            );
        });
        assert!(!lines.contains("lan@"), "{lines}");
        let seen = seen.lock().expect("not poisoned");
        assert_eq!(seen[0].method, "PATCH");
        assert_eq!(seen[0].uri, format!("{API}/shares/a-_9/audience"));
        assert_eq!(
            String::from_utf8_lossy(&seen[0].body),
            r#"{"access":"restricted","addEmails":["lan@x.vn"],"addTeamIds":["t1"]}"#
        );
    }

    #[test]
    fn a_change_that_was_not_made_is_an_error_that_names_nobody() {
        let change = AudienceChange::between(&Audience::Anyone, &readers()).expect("differs");
        let refused = |status, answer| {
            let (client, _) = server(status, answer);
            let mut outcome = Ok(Audience::Anyone);
            let lines = logged(|| {
                outcome = block_on(change_audience(&client, API, "t", "abc", &change));
            });
            assert!(!lines.contains("lan@"), "{lines}");
            outcome.expect_err("not changed")
        };
        for (status, answer, words) in [
            (404, r#"{"error":"not_found"}"#, "no longer exists"),
            (400, r#"{"error":"team_not_found"}"#, "no longer active"),
            (
                400,
                r#"{"error":"Bad Request","message":["lan@x.vn"]}"#,
                "one of the addresses",
            ),
            (409, r#"{"error":"share_audience_full"}"#, "50"),
            (409, r#"{"error":"link_is_public"}"#, "anyone"),
            (200, r#"{}"#, "unusable"),
            (200, r#"{"audience":7}"#, "unusable"),
        ] {
            let error = refused(status, answer);
            assert!(error.to_string().contains(words), "{answer}: {error}");
        }
        assert_eq!(refused(404, "{}"), ShareError::Unavailable);
        for (answer, reason) in [
            (
                r#"{"error":"share_people_not_in_plan"}"#,
                PlanLimitReason::SharePeopleNotInPlan,
            ),
            (
                r#"{"error":"share_teams_not_in_plan"}"#,
                PlanLimitReason::ShareTeamsNotInPlan,
            ),
        ] {
            match refused(402, answer) {
                ShareError::PlanLimit(limit) => assert_eq!(limit.reason, reason),
                other => panic!("{answer} gave {other:?}"),
            }
        }
    }

    /// Said to be unchanged, a link just opened to anyone would pass for a
    /// restricted one.
    #[test]
    fn a_change_without_a_usable_answer_may_have_been_made() {
        let change = AudienceChange::between(&readers(), &Audience::Anyone).expect("differs");
        let lost: Arc<dyn HttpClient> =
            FakeHttpClient::create(|_| async { Err(std::io::Error::other("reset").into()) });
        let mut clients = vec![lost];
        for (status, answer) in [
            (500, "{}"),
            (502, ""),
            (504, ""),
            (200, "<html>"),
            (200, "{}"),
        ] {
            clients.push(server(status, answer).0);
        }
        for (index, client) in clients.iter().enumerate() {
            let error = block_on(change_audience(client, API, "t", "abc", &change))
                .expect_err("unconfirmed");
            assert!(
                matches!(error, ShareError::MayHaveChanged(_)),
                "{index} {error:?}"
            );
        }
    }

    #[test]
    fn a_team_is_found_by_its_username() {
        let (client, seen) = server(200, r#"{"id":"t1","handle":"core","name":"Core"}"#);
        assert_eq!(
            block_on(find_team(&client, API, "t", "core")),
            Ok(Some(core()))
        );
        assert_eq!(
            seen.lock().expect("not poisoned")[0].uri,
            format!("{API}/shares/teams/core")
        );
        let (client, _) = server(404, r#"{"error":"team_not_found"}"#);
        assert_eq!(block_on(find_team(&client, API, "t", "core")), Ok(None));
        // A server from before teams could be looked up.
        let (client, _) = server(404, "{}");
        assert_eq!(
            block_on(find_team(&client, API, "t", "core")),
            Err(ShareError::Unavailable)
        );
        let (client, seen) = server(200, "{}");
        assert_eq!(
            block_on(find_team(&client, API, "t", "../account")),
            Ok(None)
        );
        assert!(seen.lock().expect("not poisoned").is_empty());
    }

    #[test]
    fn an_id_that_would_reshape_the_address_is_never_sent() {
        let (client, seen) = server(204, "");
        for id in ["", "../account", "a/b", "a?b=1", "a#b", "a b"] {
            assert!(block_on(delete(&client, API, "t", id)).is_err(), "{id:?}");
            assert!(
                block_on(rename(&client, API, "t", id, "a")).is_err(),
                "{id:?}"
            );
        }
        assert!(seen.lock().expect("not poisoned").is_empty());
    }
}
