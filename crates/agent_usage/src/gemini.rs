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

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Method, Request};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{Outcome, UsageWindow, WindowKind};

const LOAD_CODE_ASSIST_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const RETRIEVE_QUOTA_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota";
/// Larger than any real credentials file or reply; past this it is not one.
const MAX_FILE_BYTES: u64 = 1_000_000;
const MAX_BODY_BYTES: usize = 1_000_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Gemini CLI's own sign-in, as much of it as a read needs.
pub struct GeminiCredentials {
    pub access_token: Zeroizing<String>,
    /// Milliseconds since the epoch, as Gemini CLI writes it.
    pub expires_at_ms: Option<i64>,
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
    Some(GeminiCredentials {
        access_token: Zeroizing::new(access_token.to_string()),
        expires_at_ms: value.get("expiry_date").and_then(Value::as_i64),
    })
}

fn read_credentials() -> Option<GeminiCredentials> {
    let path = credentials_path(util::paths::home_dir(), |name| std::env::var(name).ok());
    let metadata = std::fs::metadata(&path).ok()?;
    if metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let text = Zeroizing::new(std::fs::read_to_string(&path).ok()?);
    parse_credentials(&text)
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
    }])
}

/// What a quota reply means for the display. Its body is read for the numbers
/// only and never shown: an authenticated endpoint's error can echo the token.
pub fn outcome_for_quota(status: u16, body: &str) -> Outcome {
    match status {
        200..=299 => match parse_quota(body) {
            Some(windows) => Outcome::Windows(windows),
            None => Outcome::Keep("the quota reply could not be read".into()),
        },
        401 => Outcome::Clear("sign-in refused; open Gemini CLI to sign in again".into()),
        403 => Outcome::Clear("this account has no Gemini Code Assist quota".into()),
        429 => Outcome::Keep("asked too often".into()),
        status => Outcome::Keep(format!("the quota endpoint answered {status}").into()),
    }
}

async fn post(
    http_client: &Arc<dyn HttpClient>,
    url: &str,
    access_token: &str,
    body: String,
) -> Result<(u16, String), Outcome> {
    let authorization = Zeroizing::new(format!("Bearer {access_token}"));
    let Ok(mut authorization) = http_client::http::HeaderValue::from_str(&authorization) else {
        return Err(Outcome::Clear(
            "the stored sign-in is not a valid header".into(),
        ));
    };
    // Keeps the token out of any header dump the HTTP layer logs.
    authorization.set_sensitive(true);
    let request = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Authorization", authorization)
        .body(AsyncBody::from(body))
        .map_err(|_| Outcome::Keep("the quota request could not be built".into()))?;
    let mut response = http_client
        .send(request)
        .await
        .map_err(|_| Outcome::Keep("the quota endpoint could not be reached".into()))?;
    let status = response.status().as_u16();
    let mut body = String::new();
    response
        .body_mut()
        .read_to_string(&mut body)
        .await
        .map_err(|_| Outcome::Keep("the quota reply could not be read".into()))?;
    Ok((status, body))
}

/// Asks for the quota of the account `access_token` signs into, with no
/// deadline of its own (see `opencode_go::request_usage`).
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
    let (status, body) = match post(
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
        _ => return outcome_for_quota(status, ""),
    };
    // A Code Assist Standard or Enterprise seat is tied to the project the user
    // set for Gemini CLI, which the reply leaves out.
    let Some(project) = project.or(configured_project) else {
        return Outcome::Clear("no Google Cloud project is set for Gemini CLI".into());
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
        Ok((status, body)) => outcome_for_quota(status, &body),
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
    let Some(credentials) = executor.spawn(async { read_credentials() }).await else {
        return Outcome::Absent;
    };
    if is_expired(&credentials, Utc::now()) {
        return Outcome::Keep(
            "Gemini CLI's sign-in has lapsed; it renews when Gemini CLI runs".into(),
        );
    }
    let project = ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|project| project.trim().to_string())
        .filter(|project| !project.is_empty());
    let read = request_quota(http_client, &credentials.access_token, project);
    let timeout = async {
        executor.timer(REQUEST_TIMEOUT).await;
        Outcome::Keep("the quota endpoint did not answer in time".into())
    };
    smol::future::or(read, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_client::{FakeHttpClient, Response};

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
        };
        assert!(is_expired(&expiring(now.timestamp_millis() + 30_000), now));
        assert!(!is_expired(
            &expiring(now.timestamp_millis() + 600_000),
            now
        ));
        let undated = GeminiCredentials {
            access_token: Zeroizing::new("t".into()),
            expires_at_ms: None,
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
            }])
        );
        assert_eq!(parse_quota(r#"{"buckets":[]}"#), None);
        assert_eq!(parse_quota("<html>"), None);
    }

    #[test]
    fn each_failure_says_what_happened_without_the_body() {
        assert_eq!(
            outcome_for_quota(401, "ya29.secret"),
            Outcome::Clear("sign-in refused; open Gemini CLI to sign in again".into())
        );
        assert!(matches!(outcome_for_quota(429, ""), Outcome::Keep(_)));
        match outcome_for_quota(500, "ya29.secret") {
            Outcome::Keep(reason) => assert!(!reason.contains("ya29")),
            other => panic!("{other:?}"),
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
            Outcome::Windows(vec![UsageWindow {
                percent: 40,
                resets_at: Some(at("2026-12-23T00:00:00Z")),
                label: Some("gemini-2.5-pro".into()),
                kind: WindowKind::Unknown,
            }])
        );
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[1].0.ends_with(":retrieveUserQuota"));
        assert_eq!(asked[1].1, r#"{"project":"proj-1"}"#);
    }
}
