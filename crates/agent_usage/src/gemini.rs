//! Gemini CLI's quota, from the Code Assist endpoint it reads its own from
//! (`cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`).
//!
//! Only a Google sign-in has one: Gemini CLI keeps it in
//! `~/.gemini/oauth_creds.json` (`$GEMINI_CLI_HOME` moves `~`). An API key or
//! Vertex sign-in leaves no such file, and gets no item. The file is read, never
//! written, and its token goes to Google alone.
//!
//! Unlike Orca's provider, which this follows (MIT), an expired token is not
//! refreshed: that needs Gemini CLI's own OAuth client, and writing the new
//! token back would be writing the CLI's credentials. Gemini CLI refreshes it
//! whenever it runs, so the numbers come back with the next session.

use i18n::{Message, mark, tr_message};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, UsageWindow, WindowKind, claude,
    usage_account_key::{account_by, subject_of},
    usage_http::{NoReply, capped_body},
    usage_reading::AccountKey,
    zcode_credentials::read_capped,
};

const LOAD_CODE_ASSIST_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const RETRIEVE_QUOTA_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota";
/// Larger than any real credentials file or reply; past this it is not one.
const MAX_FILE_BYTES: usize = 1_000_000;
const MAX_BODY_BYTES: usize = 1_000_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Gemini CLI's own sign-in, as much of it as a read needs.
pub struct GeminiCredentials {
    pub access_token: Zeroizing<String>,
    /// Milliseconds since the epoch, as Gemini CLI writes it.
    pub expires_at_ms: Option<i64>,
    /// Whose it is: Google's id for the account, and the token that is renewed
    /// least.
    pub(crate) account: AccountKey,
}

/// Where Gemini CLI keeps its Google sign-in.
pub fn credentials_path(home: &Path, var: impl Fn(&str) -> Option<String>) -> PathBuf {
    var("GEMINI_CLI_HOME")
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.to_path_buf())
        .join(".gemini")
        .join("oauth_creds.json")
}

pub fn parse_credentials(text: &str) -> Option<GeminiCredentials> {
    let value: Value = serde_json::from_str(text).ok()?;
    let access_token = value.get("access_token")?.as_str()?.trim();
    if access_token.is_empty() {
        return None;
    }
    let text = |name: &str| value.get(name).and_then(Value::as_str);
    let subject = text("id_token").and_then(subject_of);
    Some(GeminiCredentials {
        account: account_by(
            "gemini",
            [
                subject.as_deref(),
                text("refresh_token"),
                Some(access_token),
            ],
        ),
        access_token: Zeroizing::new(access_token.to_string()),
        expires_at_ms: value.get("expiry_date").and_then(Value::as_i64),
    })
}

/// `None` where nobody is signed in.
fn read_credentials(path: &Path) -> Result<Option<GeminiCredentials>, Failure> {
    let unread = |kind| {
        Failure::new(kind, mark("Gemini credentials file could not be read")).of_unread_sign_in()
    };
    let content = match read_capped(path, MAX_FILE_BYTES) {
        Ok(content) => content,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(_) => return Err(unread(FailureKind::Unknown)),
    };
    let text = std::str::from_utf8(&content).map_err(|_| unread(FailureKind::Parse))?;
    if !matches!(serde_json::from_str(text), Ok(Value::Object(_))) {
        return Err(unread(FailureKind::Parse));
    }
    Ok(parse_credentials(text))
}

/// The Google Cloud project a `loadCodeAssist` reply names.
pub fn project_from_reply(body: &str) -> Option<String> {
    let reply: Value = serde_json::from_str(body).ok()?;
    let project = reply.get("cloudaicompanionProject")?;
    // Older replies name the project as a string, newer ones as `{ id }`.
    let project = project
        .as_str()
        .or_else(|| project.get("id").and_then(Value::as_str))?
        .trim();
    (!project.is_empty()).then(|| project.to_string())
}

/// The most used of the reply's per-model buckets, as one window labelled
/// with its model. Several buckets per model family arrive, all on daily
/// resets; showing each would bury the one that runs out first.
pub fn parse_quota(body: &str) -> Option<Vec<UsageWindow>> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let reply: Value = serde_json::from_str(body).ok()?;
    let buckets = reply
        .get("buckets")
        .or(Some(&reply))
        .and_then(Value::as_array)?;
    let most_used = buckets
        .iter()
        .filter_map(|bucket| {
            let remaining = bucket
                .get("remainingFraction")?
                .as_f64()
                .filter(|remaining| remaining.is_finite())?;
            let model = bucket.get("modelId")?.as_str()?.trim();
            let resets_at = bucket
                .get("resetTime")
                .and_then(Value::as_str)
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc));
            let used = ((1.0 - remaining) * 100.0).round().clamp(0.0, 100.0) as u8;
            Some((used, model, resets_at))
        })
        .max_by_key(|(used, _, _)| *used)?;
    let (percent, model, resets_at) = most_used;
    Some(vec![UsageWindow {
        percent,
        resets_at,
        label: (!model.is_empty()).then(|| model.to_string().into()),
        kind: WindowKind::Unknown,
        short_of_full: false,
    }])
}

/// What a quota reply means for the display. Its body is read for the numbers
/// only and never shown: an authenticated endpoint's error can echo the token.
pub fn outcome_for_quota(status: u16, body: &str) -> Outcome {
    let (kind, message): (FailureKind, Message) = match status {
        200..=299 => match parse_quota(body) {
            Some(windows) => return Outcome::Windows(windows.into()),
            None => (
                FailureKind::Parse,
                mark("the quota reply could not be read").into(),
            ),
        },
        401 => (
            FailureKind::StaleToken,
            mark("sign-in refused; open Gemini CLI to sign in again").into(),
        ),
        403 => (
            FailureKind::NoSubscription,
            mark("this account has no Gemini Code Assist quota").into(),
        ),
        // A redirect is not followed, so it is no answer at all.
        300..=399 => (
            FailureKind::Network,
            mark("the quota endpoint could not be reached").into(),
        ),
        429 => (FailureKind::RateLimited, mark("asked too often").into()),
        500..=599 => (
            FailureKind::Server,
            tr_message!("Quota fetch failed ({status})", status),
        ),
        _ => (
            FailureKind::Unknown,
            tr_message!("Quota fetch failed ({status})", status),
        ),
    };
    Outcome::Keep(Failure::new(kind, message))
}

/// [`outcome_for_quota`] with the wait the reply asked for.
fn outcome_for_answer(status: u16, wait: Option<Duration>, body: &str) -> Outcome {
    match outcome_for_quota(status, body) {
        Outcome::Keep(failure) if failure.kind == FailureKind::RateLimited => {
            Outcome::Keep(failure.retry_after(wait, Utc::now()))
        }
        outcome => outcome,
    }
}

async fn post(
    http_client: &Arc<dyn HttpClient>,
    url: &str,
    access_token: &str,
    body: String,
) -> Result<(u16, Option<Duration>, String), Outcome> {
    let authorization = Zeroizing::new(format!("Bearer {access_token}"));
    let Ok(mut authorization) = http_client::http::HeaderValue::from_str(&authorization) else {
        return Err(Outcome::Clear(Failure::new(
            FailureKind::MissingCredentials,
            mark("the stored sign-in is not a valid header"),
        )));
    };
    // Keeps the token out of any header dump the HTTP layer logs.
    authorization.set_sensitive(true);
    let request = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Authorization", authorization)
        // A redirect would carry the token somewhere else.
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::from(body))
        .map_err(|_| {
            Outcome::Keep(Failure::new(
                FailureKind::Unknown,
                mark("the quota request could not be built"),
            ))
        })?;
    let mut response = http_client.send(request).await.map_err(|_| {
        Outcome::Keep(Failure::new(
            FailureKind::Network,
            mark("the quota endpoint could not be reached"),
        ))
    })?;
    let status = response.status().as_u16();
    let wait = claude::retry_after(&response);
    let body = match capped_body(response.body_mut(), MAX_BODY_BYTES).await {
        Ok(body) => body,
        // The status of a refusal still says what it says.
        Err(NoReply::TooLarge) if !(200..=299).contains(&status) => Vec::new(),
        Err(no_reply) => {
            let kind = match no_reply {
                NoReply::TooLarge => FailureKind::Parse,
                NoReply::TimedOut | NoReply::Unreachable => FailureKind::Network,
            };
            return Err(Outcome::Keep(Failure::new(
                kind,
                mark("the quota reply could not be read"),
            )));
        }
    };
    Ok((status, wait, String::from_utf8_lossy(&body).into_owned()))
}

/// Asks for the quota of the account `access_token` signs into, with no
/// deadline of its own: a deadline is a policy, and under gpui's test executor a
/// timer races the request on a virtual clock.
pub async fn request_quota(
    http_client: Arc<dyn HttpClient>,
    access_token: &str,
    configured_project: Option<String>,
) -> Outcome {
    // What Gemini CLI itself sends, so the reply is the one it gets.
    let mut metadata = serde_json::json!({
        "metadata": { "ideName": "IDE_UNSPECIFIED", "pluginType": "GEMINI" }
    });
    if let Some(project) = &configured_project {
        metadata["cloudaicompanionProject"] = Value::from(project.as_str());
    }
    let (status, wait, body) = match post(
        &http_client,
        LOAD_CODE_ASSIST_URL,
        access_token,
        metadata.to_string(),
    )
    .await
    {
        Ok(reply) => reply,
        Err(outcome) => return outcome,
    };
    let project = match status {
        200..=299 => project_from_reply(&body),
        // The quota call would fail the same way; say it once.
        _ => return outcome_for_answer(status, wait, ""),
    };
    // A Code Assist Standard or Enterprise seat is tied to the project the user
    // set for Gemini CLI, which the reply leaves out.
    let Some(project) = project.or(configured_project) else {
        return Outcome::Keep(Failure::new(
            FailureKind::UsageUnavailable,
            mark("Gemini project ID not found"),
        ));
    };
    let request = serde_json::json!({ "project": project });
    match post(
        &http_client,
        RETRIEVE_QUOTA_URL,
        access_token,
        request.to_string(),
    )
    .await
    {
        Ok((status, wait, body)) => outcome_for_answer(status, wait, &body),
        Err(outcome) => outcome,
    }
}

/// Whether a sign-in can still be used at `now`, with a minute to spare.
pub fn is_expired(credentials: &GeminiCredentials, now: DateTime<Utc>) -> bool {
    credentials
        .expires_at_ms
        .is_some_and(|expires| expires <= now.timestamp_millis() + 60_000)
}

/// Reads Gemini CLI's quota with the sign-in it keeps on this machine.
pub async fn fetch(http_client: Arc<dyn HttpClient>, executor: BackgroundExecutor) -> Outcome {
    let path = credentials_path(util::paths::home_dir(), |name| std::env::var(name).ok());
    fetch_from(path, http_client, executor).await
}

pub(crate) async fn fetch_from(
    path: PathBuf,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Outcome {
    let credentials = match executor.spawn(async move { read_credentials(&path) }).await {
        Ok(Some(credentials)) => credentials,
        Ok(None) => return Outcome::Absent,
        Err(failure) => return Outcome::Keep(failure),
    };
    let project = ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|project| project.trim().to_string())
        .filter(|project| !project.is_empty());
    read_with(&credentials, project, http_client, executor).await
}

pub(crate) async fn read_with(
    credentials: &GeminiCredentials,
    project: Option<String>,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Outcome {
    ask_with(credentials, project, http_client, executor)
        .await
        .of_account(credentials.account)
}

async fn ask_with(
    credentials: &GeminiCredentials,
    project: Option<String>,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Outcome {
    if is_expired(credentials, Utc::now()) {
        return Outcome::Keep(Failure::new(
            FailureKind::DelegatedRefresh,
            mark("Gemini CLI's sign-in has lapsed; it renews when Gemini CLI runs"),
        ));
    }
    let read = request_quota(http_client, &credentials.access_token, project);
    let timeout = async {
        executor.timer(REQUEST_TIMEOUT).await;
        Outcome::Keep(Failure::new(
            FailureKind::Network,
            mark("the quota endpoint did not answer in time"),
        ))
    };
    smol::future::or(read, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::AsyncReadExt as _;
    use http_client::{FakeHttpClient, RedirectPolicy, Response};

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .map(|at| at.with_timezone(&Utc))
            .unwrap()
    }

    #[test]
    fn the_credentials_live_under_gemini_cli_home_when_it_is_set() {
        let home = Path::new("/home/someone");
        assert_eq!(
            credentials_path(home, |_| None),
            PathBuf::from("/home/someone/.gemini/oauth_creds.json")
        );
        // `/elsewhere` names no drive, so Windows does not take it for absolute.
        let elsewhere = if cfg!(windows) {
            r"C:\elsewhere"
        } else {
            "/elsewhere"
        };
        let moved = credentials_path(home, |name| {
            (name == "GEMINI_CLI_HOME").then(|| elsewhere.to_string())
        });
        assert_eq!(
            moved,
            Path::new(elsewhere)
                .join(".gemini")
                .join("oauth_creds.json")
        );
        let relative = credentials_path(home, |_| Some("relative".to_string()));
        assert_eq!(
            relative,
            PathBuf::from("/home/someone/.gemini/oauth_creds.json")
        );
    }

    #[test]
    fn a_sign_in_without_an_access_token_is_none() {
        let signed_in = parse_credentials(
            r#"{"access_token":"ya29.a","refresh_token":"1//r","expiry_date":1766400000000}"#,
        )
        .unwrap();
        assert_eq!(signed_in.access_token.as_str(), "ya29.a");
        assert_eq!(signed_in.expires_at_ms, Some(1_766_400_000_000));
        assert!(parse_credentials(r#"{"access_token":"  "}"#).is_none());
        assert!(parse_credentials(r#"{"refresh_token":"1//r"}"#).is_none());
        assert!(parse_credentials("not json").is_none());
    }

    #[test]
    fn a_token_about_to_lapse_counts_as_lapsed() {
        let now = at("2026-12-22T10:00:00Z");
        let expiring = |ms: i64| GeminiCredentials {
            access_token: Zeroizing::new("t".into()),
            expires_at_ms: Some(ms),
            account: [0; 32].into(),
        };
        assert!(is_expired(&expiring(now.timestamp_millis() + 30_000), now));
        assert!(!is_expired(
            &expiring(now.timestamp_millis() + 600_000),
            now
        ));
        let undated = GeminiCredentials {
            access_token: Zeroizing::new("t".into()),
            expires_at_ms: None,
            account: [0; 32].into(),
        };
        assert!(!is_expired(&undated, now));
    }

    #[test]
    fn the_project_is_read_in_either_shape() {
        assert_eq!(
            project_from_reply(r#"{"cloudaicompanionProject":"proj-1"}"#).as_deref(),
            Some("proj-1")
        );
        assert_eq!(
            project_from_reply(r#"{"cloudaicompanionProject":{"id":"proj-2"}}"#).as_deref(),
            Some("proj-2")
        );
        assert_eq!(project_from_reply(r#"{"currentTier":{}}"#), None);
    }

    #[test]
    fn the_most_used_bucket_is_the_window() {
        let body = r#"{"buckets":[
            {"remainingFraction":0.9,"resetTime":"2026-12-23T00:00:00Z","modelId":"gemini-2.5-flash"},
            {"remainingFraction":0.25,"resetTime":"2026-12-23T08:00:00Z","modelId":"gemini-2.5-pro"},
            {"remainingFraction":"x","modelId":"broken"}
        ]}"#;
        assert_eq!(
            parse_quota(body),
            Some(vec![UsageWindow {
                percent: 75,
                resets_at: Some(at("2026-12-23T08:00:00Z")),
                label: Some("gemini-2.5-pro".into()),
                kind: WindowKind::Unknown,
                short_of_full: false,
            }])
        );
        assert_eq!(parse_quota(r#"{"buckets":[]}"#), None);
        assert_eq!(parse_quota("<html>"), None);
    }

    #[test]
    fn each_failure_says_what_happened_without_the_body() {
        for (status, kind) in [
            (401, FailureKind::StaleToken),
            (403, FailureKind::NoSubscription),
            (429, FailureKind::RateLimited),
            (500, FailureKind::Server),
            (302, FailureKind::Network),
            (418, FailureKind::Unknown),
        ] {
            let Outcome::Keep(failure) = outcome_for_quota(status, "ya29.secret") else {
                panic!("{status} keeps what is on screen");
            };
            assert_eq!(failure.kind, kind, "{status}");
            assert!(!failure.message.contains("ya29"), "{status}");
        }
        assert_eq!(
            outcome_for_quota(200, "<html>").kept(),
            Some(FailureKind::Parse)
        );
    }

    /// The outcome, and whether each request refused redirects, from a server
    /// that answers `loadCodeAssist` with `load` and the quota call with `quota`.
    async fn answered(
        load: u16,
        quota: u16,
        retry_after: Option<&'static str>,
        cx: &mut gpui::TestAppContext,
    ) -> (Outcome, Vec<bool>) {
        let refused = Arc::new(std::sync::Mutex::new(Vec::new()));
        let http_client = FakeHttpClient::create({
            let refused = refused.clone();
            move |request| {
                refused.lock().unwrap().push(
                    request.extensions().get::<RedirectPolicy>() == Some(&RedirectPolicy::NoFollow),
                );
                let status = if request.uri().path().ends_with(":loadCodeAssist") {
                    load
                } else {
                    quota
                };
                async move {
                    let mut response = Response::builder().status(status);
                    if let Some(wait) = retry_after {
                        response = response.header("retry-after", wait);
                    }
                    Ok(
                        response
                            .body(AsyncBody::from(r#"{"cloudaicompanionProject":"proj-1"}"#))?,
                    )
                }
            }
        });
        let outcome = cx
            .background_executor
            .spawn(request_quota(http_client, "ya29.token", None))
            .await;
        let refused = refused.lock().unwrap().clone();
        (outcome, refused)
    }

    #[gpui::test]
    async fn neither_request_follows_a_redirect(cx: &mut gpui::TestAppContext) {
        let (outcome, refused) = answered(200, 302, None, cx).await;
        assert_eq!(refused, [true, true]);
        assert_eq!(outcome.kept(), Some(FailureKind::Network));

        let (outcome, refused) = answered(302, 200, None, cx).await;
        assert_eq!(refused, [true], "no quota is asked for after a redirect");
        assert_eq!(outcome.kept(), Some(FailureKind::Network));
    }

    #[gpui::test]
    async fn a_rate_limit_waits_as_long_as_google_says(cx: &mut gpui::TestAppContext) {
        for (load, quota, retry_after, wait) in [
            (429, 200, Some("90"), Some(90)),
            (200, 429, Some("90"), Some(90)),
            (429, 200, None, None),
            (200, 429, Some("soon"), None),
            (200, 503, Some("90"), None),
        ] {
            let before = Utc::now();
            let (outcome, _) = answered(load, quota, retry_after, cx).await;
            let Outcome::Keep(failure) = outcome else {
                panic!("{load}/{quota}: {outcome:?}");
            };
            let waited = failure.retry_at.map(|at| (at - before).num_seconds());
            match wait {
                Some(wait) => assert!(
                    waited.is_some_and(|waited| (wait..=wait + 1).contains(&waited)),
                    "{load}/{quota} {retry_after:?}: {waited:?}"
                ),
                None => assert_eq!(waited, None, "{load}/{quota} {retry_after:?}"),
            }
        }
    }

    #[gpui::test]
    async fn the_quota_is_asked_for_the_project_the_sign_in_belongs_to(
        cx: &mut gpui::TestAppContext,
    ) {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let http_client = FakeHttpClient::create({
            let asked = asked.clone();
            move |request| {
                let asked = asked.clone();
                async move {
                    let authorized = request
                        .headers()
                        .get("Authorization")
                        .is_some_and(|value| value == "Bearer ya29.token");
                    let mut body = String::new();
                    let mut request = request;
                    request.body_mut().read_to_string(&mut body).await.ok();
                    asked
                        .lock()
                        .unwrap()
                        .push((request.uri().to_string(), body));
                    let reply = if !authorized {
                        (401, String::new())
                    } else if request.uri().path().ends_with(":loadCodeAssist") {
                        (200, r#"{"cloudaicompanionProject":"proj-1"}"#.to_string())
                    } else {
                        (
                            200,
                            r#"{"buckets":[{"remainingFraction":0.6,"resetTime":"2026-12-23T00:00:00Z","modelId":"gemini-2.5-pro"}]}"#
                                .to_string(),
                        )
                    };
                    Ok(Response::builder()
                        .status(reply.0)
                        .body(AsyncBody::from(reply.1))
                        .unwrap())
                }
            }
        });
        let outcome = cx
            .background_executor
            .spawn(request_quota(http_client, "ya29.token", None))
            .await;
        assert_eq!(
            outcome,
            Outcome::Windows(
                vec![UsageWindow {
                    percent: 40,
                    resets_at: Some(at("2026-12-23T00:00:00Z")),
                    label: Some("gemini-2.5-pro".into()),
                    kind: WindowKind::Unknown,
                    short_of_full: false,
                }]
                .into()
            )
        );
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[1].0.ends_with(":retrieveUserQuota"));
        assert_eq!(asked[1].1, r#"{"project":"proj-1"}"#);
    }
}
