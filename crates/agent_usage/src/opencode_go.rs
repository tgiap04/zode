//! The OpenCode Go plan's quota, from `opencode.ai/zen/go/v1/usage`.
//!
//! Only users on the Go plan have one, and only they have a Go key: opencode
//! keeps it in its database (`credential`, `integration_id = 'opencode-go'`)
//! from version 2 on, and in `auth.json` before that. No key means no item.
//! The key is read, never written, and is sent to opencode.ai alone.
//!
//! Ported from Orca's `rate-limits/providers/opencode-go` (MIT).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Request};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{Outcome, UsageWindow, WindowKind};

const USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const INTEGRATION_ID: &str = "opencode-go";
const API_KEY_VARIABLE: &str = "OPENCODE_API_KEY";
/// Larger than any real reply; a body past this is not one.
const MAX_BODY_BYTES: usize = 1_000_000;
const MAX_AUTH_FILE_BYTES: u64 = 1_000_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// opencode's own order for picking among several stored credentials.
const CREDENTIAL_QUERY: &str = "select value from credential where integration_id = ?1 \
     order by active desc, time_created desc, id desc limit 8";

/// Where opencode keeps its data.
pub fn data_directory(home: &Path, var: impl Fn(&str) -> Option<String>) -> PathBuf {
    var("XDG_DATA_HOME")
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local").join("share"))
        .join("opencode")
}

/// A Go key from one stored credential's JSON value.
fn key_from_credential(value: &str, key_type: &str) -> Option<Zeroizing<String>> {
    let value: Value = serde_json::from_str(value).ok()?;
    if value.get("type")?.as_str()? != key_type {
        return None;
    }
    let key = value.get("key")?.as_str()?.trim();
    (!key.is_empty()).then(|| Zeroizing::new(key.to_string()))
}

/// The Go key in opencode's database, if it has one.
pub fn key_from_database(path: &Path) -> Option<Zeroizing<String>> {
    if !path.is_file() {
        return None;
    }
    // Read-only, so "nothing is written here" is sqlite's guarantee: opencode
    // may be running and writing to this file right now.
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| log::debug!("opencode go usage: the database could not be opened: {error}"))
    .ok()?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(|error| log::debug!("opencode go usage: {error}"))
        .ok()?;
    let mut statement = connection
        .prepare(CREDENTIAL_QUERY)
        .map_err(|error| log::debug!("opencode go usage: no credential table: {error}"))
        .ok()?;
    let values = statement
        .query_map([INTEGRATION_ID], |row| row.get::<_, String>(0))
        .ok()?;
    values
        .filter_map(Result::ok)
        .find_map(|value| key_from_credential(&value, "key"))
}

/// The Go key in a pre-2.0 `auth.json`, if it has one.
pub fn key_from_auth_file(auth: &str) -> Option<Zeroizing<String>> {
    let auth: Value = serde_json::from_str(auth).ok()?;
    let record = auth.get(INTEGRATION_ID)?;
    key_from_credential(&record.to_string(), "api")
}

fn read_api_key() -> Option<Zeroizing<String>> {
    let data = data_directory(util::paths::home_dir(), |name| std::env::var(name).ok());
    if let Some(key) = key_from_database(&data.join("opencode.db")) {
        return Some(key);
    }
    let auth_path = data.join("auth.json");
    let from_file = std::fs::metadata(&auth_path)
        .ok()
        .filter(|metadata| metadata.len() <= MAX_AUTH_FILE_BYTES)
        .and_then(|_| std::fs::read_to_string(&auth_path).ok())
        .and_then(|auth| key_from_auth_file(&Zeroizing::new(auth)));
    from_file.or_else(|| {
        std::env::var(API_KEY_VARIABLE)
            .ok()
            .map(|key| Zeroizing::new(key.trim().to_string()))
            .filter(|key| !key.is_empty())
    })
}

fn window(meter: Option<&Value>, kind: WindowKind) -> Option<UsageWindow> {
    let meter = meter?;
    let percent = meter
        .get("percent")?
        .as_f64()
        .filter(|percent| percent.is_finite())?;
    let resets_at = meter
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    Some(UsageWindow {
        percent: percent.round().clamp(0.0, 100.0) as u8,
        resets_at,
        label: None,
        kind,
    })
}

/// The windows in a usage reply: the rolling five hours and the week, which
/// every Go reply carries, then the month when it is there.
pub fn parse_usage(body: &str) -> Option<Vec<UsageWindow>> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let reply: Value = serde_json::from_str(body).ok()?;
    let usage = reply.get("usage")?;
    let rolling = window(usage.get("rolling"), WindowKind::Session)?;
    let weekly = window(usage.get("weekly"), WindowKind::Weekly)?;
    let mut windows = vec![rolling, weekly];
    windows.extend(window(usage.get("monthly"), WindowKind::Span(MONTH)));
    Some(windows)
}

/// What a reply means for the display. The body is read for opencode's error
/// name only and never shown: an authenticated endpoint's error body is the
/// kind of text that echoes a credential back.
pub fn outcome_for_reply(status: u16, is_html: bool, body: &str) -> Outcome {
    if (200..300).contains(&status) {
        return match parse_usage(body) {
            Some(windows) => Outcome::Windows(windows),
            // A sign-in page redirected to arrives as a successful HTML reply.
            None if is_html => Outcome::Clear("key refused; sign in again in opencode".into()),
            None => Outcome::Keep("the usage reply could not be read".into()),
        };
    }
    let error_type = serde_json::from_str::<Value>(body).ok().and_then(|reply| {
        reply
            .get("error")?
            .get("type")?
            .as_str()
            .map(str::to_string)
    });
    match (status, error_type.as_deref()) {
        // Signed in, but not to the Go plan: nothing to show, and nothing to say.
        (_, Some("EntitlementError")) => Outcome::Absent,
        (401, _) | (_, Some("AuthError")) => {
            Outcome::Clear("key refused; sign in again in opencode".into())
        }
        (429, _) => Outcome::Keep("asked too often".into()),
        (status, _) => Outcome::Keep(format!("the usage endpoint answered {status}").into()),
    }
}

/// Asks for the quota of `api_key`'s Go plan, with no deadline of its own: a
/// deadline is a policy, and under gpui's test executor a timer races this on
/// a virtual clock.
pub async fn request_usage(http_client: Arc<dyn HttpClient>, api_key: &str) -> Outcome {
    let authorization = Zeroizing::new(format!("Bearer {api_key}"));
    let Ok(mut authorization) = http_client::http::HeaderValue::from_str(&authorization) else {
        return Outcome::Clear("the stored key is not a valid header".into());
    };
    // Keeps the key out of any header dump the HTTP layer logs.
    authorization.set_sensitive(true);
    let Ok(request) = Request::builder()
        .uri(USAGE_URL)
        .header("Accept", "application/json")
        .header("Authorization", authorization)
        .body(AsyncBody::default())
    else {
        return Outcome::Keep("the usage request could not be built".into());
    };

    let Ok(mut response) = http_client.send(request).await else {
        return Outcome::Keep("the usage endpoint could not be reached".into());
    };
    let status = response.status().as_u16();
    let is_html = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/html"));
    let mut body = String::new();
    if response.body_mut().read_to_string(&mut body).await.is_err() {
        return Outcome::Keep("the usage reply could not be read".into());
    }
    outcome_for_reply(status, is_html, &body)
}

/// Reads the Go plan's quota with the key opencode keeps on this machine.
pub async fn fetch(http_client: Arc<dyn HttpClient>, executor: BackgroundExecutor) -> Outcome {
    let Some(api_key) = executor.spawn(async { read_api_key() }).await else {
        return Outcome::Absent;
    };
    let read = request_usage(http_client, &api_key);
    let timeout = async {
        executor.timer(REQUEST_TIMEOUT).await;
        Outcome::Keep("the usage endpoint did not answer in time".into())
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

    const REPLY: &str = r#"{"usage":{
        "rolling":{"percent":12.5,"resetsAt":"2026-11-27T00:00:00.000Z"},
        "weekly":{"percent":40,"resetsAt":"2026-12-01T00:00:00.000Z"},
        "monthly":{"percent":7,"resetsAt":"2026-12-26T00:00:00.000Z"}}}"#;

    #[test]
    fn a_reply_maps_rolling_weekly_and_monthly_onto_windows() {
        assert_eq!(
            parse_usage(REPLY),
            Some(vec![
                UsageWindow {
                    percent: 13,
                    resets_at: Some(at("2026-11-27T00:00:00Z")),
                    label: None,
                    kind: WindowKind::Session,
                },
                UsageWindow {
                    percent: 40,
                    resets_at: Some(at("2026-12-01T00:00:00Z")),
                    label: None,
                    kind: WindowKind::Weekly,
                },
                UsageWindow {
                    percent: 7,
                    resets_at: Some(at("2026-12-26T00:00:00Z")),
                    label: None,
                    kind: WindowKind::Span(MONTH),
                },
            ])
        );
        assert_eq!(
            parse_usage(r#"{"usage":{"rolling":{"percent":150},"weekly":{"percent":-3}}}"#).map(
                |windows| windows
                    .iter()
                    .map(|window| window.percent)
                    .collect::<Vec<_>>()
            ),
            Some(vec![100, 0]),
            "clamped, and the month is optional"
        );
        assert_eq!(
            parse_usage(r#"{"usage":{"weekly":{"percent":40}}}"#),
            None,
            "the rolling window is part of every Go reply"
        );
    }

    #[test]
    fn replies_map_onto_outcomes_without_echoing_the_body() {
        assert!(matches!(
            outcome_for_reply(200, false, REPLY),
            Outcome::Windows(_)
        ));
        assert_eq!(
            outcome_for_reply(200, true, "<html>sign in</html>"),
            Outcome::Clear("key refused; sign in again in opencode".into())
        );
        assert_eq!(
            outcome_for_reply(403, false, r#"{"error":{"type":"EntitlementError"}}"#),
            Outcome::Absent,
            "no Go plan: no item"
        );
        assert_eq!(
            outcome_for_reply(
                401,
                false,
                r#"{"error":{"type":"AuthError","message":"bad key sk-123"}}"#
            ),
            Outcome::Clear("key refused; sign in again in opencode".into())
        );
        assert_eq!(
            outcome_for_reply(429, false, ""),
            Outcome::Keep("asked too often".into())
        );
        assert_eq!(
            outcome_for_reply(503, false, "upstream sk-123"),
            Outcome::Keep("the usage endpoint answered 503".into()),
            "an HTTP error is unavailable, and keeps what is on screen"
        );
    }

    #[test]
    fn the_go_key_comes_from_the_database_then_auth_json() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "create table credential (id text primary key, integration_id text, label text not null, \
                 value text not null, active integer, time_created integer not null, time_updated integer not null);
                 insert into credential values ('a', 'opencode', 'console', '{\"type\":\"oauth\",\"access\":\"console\"}', 1, 3, 3);
                 insert into credential values ('b', 'opencode-go', 'old', '{\"type\":\"key\",\"key\":\"old-key\"}', 0, 1, 1);
                 insert into credential values ('c', 'opencode-go', 'new', '{\"type\":\"key\",\"key\":\" new-key \"}', 1, 2, 2);",
            )
            .unwrap();
        drop(connection);
        assert_eq!(
            key_from_database(&path).as_deref().map(String::as_str),
            Some("new-key"),
            "the active key, trimmed; never the console sign-in"
        );
        assert!(key_from_database(&directory.path().join("missing.db")).is_none());

        assert_eq!(
            key_from_auth_file(r#"{"opencode-go":{"type":"api","key":"file-key"}}"#)
                .as_deref()
                .map(String::as_str),
            Some("file-key")
        );
        assert!(key_from_auth_file(r#"{"anthropic":{"type":"api","key":"x"}}"#).is_none());

        assert_eq!(
            data_directory(Path::new("/home/someone"), |_| None),
            PathBuf::from("/home/someone/.local/share/opencode")
        );
    }

    #[gpui::test]
    async fn the_key_goes_only_to_opencode_and_a_failure_keeps_the_numbers() {
        let client = FakeHttpClient::create(|request| async move {
            assert_eq!(request.uri().to_string(), USAGE_URL);
            assert_eq!(
                request
                    .headers()
                    .get("Authorization")
                    .and_then(|value| value.to_str().ok()),
                Some("Bearer the-key")
            );
            Ok(Response::builder()
                .status(500)
                .body("internal".into())
                .unwrap())
        });
        assert_eq!(
            request_usage(client, "the-key").await,
            Outcome::Keep("the usage endpoint answered 500".into())
        );

        let client = FakeHttpClient::create(|_| async move {
            Ok(Response::builder().status(200).body(REPLY.into()).unwrap())
        });
        assert!(matches!(
            request_usage(client, "the-key").await,
            Outcome::Windows(windows) if windows.len() == 3
        ));
    }
}
