//! Cursor's monthly usage, from the dashboard's own `cursor.com/api/usage-summary`.
//!
//! The dashboard is signed into with Cursor Agent's access token, sent as the
//! `WorkosCursorSessionToken` cookie the website sets. Cursor Agent keeps that
//! token in `auth.json` up to mid-2026 and in the OS keychain after. The file
//! is read whenever it is there; the macOS keychain only when the user has
//! turned `status_bar.cursor_usage_from_keychain` on, because macOS asks the
//! user to allow the first read and that prompt must not appear unasked.
//! Nothing is written, and the token goes to cursor.com alone.
//!
//! Ported from Orca's `rate-limits/providers/cursor` (MIT), without its Cursor
//! IDE database, Linux keyring and Windows DPAPI sources, and without its
//! fallbacks to the dashboard's older usage routes.

use i18n::{mark, tr_message};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, TimeZone as _, Utc};
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Balance, Failure, FailureKind, Outcome, Reading, UsageWindow, WindowKind, claude,
    usage_account_key::account_key,
    usage_cli::{Call, Programs},
    usage_http::{NoReply, capped_body},
    usage_keyring::SECURITY,
};

const USAGE_URL: &str = "https://cursor.com/api/usage-summary";
const DASHBOARD_ORIGIN: &str = "https://cursor.com";
const KEYCHAIN_SERVICE: &str = "cursor-access-token";
const KEYCHAIN_ACCOUNT: &str = "cursor-user";
const MAX_FILE_BYTES: u64 = 1_000_000;
const MAX_BODY_BYTES: usize = 1_000_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(30);
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

const SIGN_IN_AGAIN: &str = mark("sign-in refused; run `cursor-agent login`");
const REQUEST_FAILED: &str = mark("Cursor usage request failed");

/// A Cursor access token and what its JWT says about itself.
pub struct CursorToken {
    pub raw: Zeroizing<String>,
    /// The account (`auth0|user_…`), the first half of the dashboard cookie.
    pub subject: String,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Reads `sub` and `exp` out of a JWT's payload. The signature is not checked:
/// the token is only ever handed back to the service that issued it.
pub fn parse_token(raw: &str) -> Option<CursorToken> {
    let raw = raw.trim();
    let payload = raw.split('.').nth(1)?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let payload: Value = serde_json::from_slice(&payload).ok()?;
    let subject = payload.get("sub")?.as_str()?.trim();
    if subject.is_empty() {
        return None;
    }
    let expires_at = payload
        .get("exp")
        .and_then(Value::as_i64)
        .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single());
    Some(CursorToken {
        raw: Zeroizing::new(raw.to_string()),
        subject: subject.to_string(),
        expires_at,
    })
}

/// The dashboard cookie: `<subject>::<jwt>`, URL-escaped as the website sends it.
pub fn session_cookie(token: &CursorToken) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "WorkosCursorSessionToken={}%3A%3A{}",
        urlencoding::encode(&token.subject),
        token.raw.as_str()
    ))
}

/// Where Cursor Agent keeps its files: `auth.json`, and `cli-config.json`,
/// which names the signed-in account but holds no token.
pub fn config_directory(home: &Path, var: impl Fn(&str) -> Option<String>) -> PathBuf {
    let absolute = |name: &str| {
        var(name)
            .map(|value| PathBuf::from(value.trim()))
            .filter(|path| path.is_absolute())
    };
    if cfg!(target_os = "macos") {
        home.join(".cursor")
    } else if cfg!(windows) {
        absolute("APPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Cursor")
    } else {
        absolute("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("cursor")
    }
}

/// The token in an `auth.json`, when the file still holds one. Newer Cursor
/// Agents write only `{"storedIn": "os-secret-store"}` there.
pub fn token_from_auth_file(text: &str) -> Option<Zeroizing<String>> {
    let value: Value = serde_json::from_str(text).ok()?;
    let token = value.get("accessToken")?.as_str()?.trim();
    (!token.is_empty()).then(|| Zeroizing::new(token.to_string()))
}

/// Whether `cli-config.json` says someone is signed in.
pub fn config_names_an_account(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.get("authInfo").cloned())
        .is_some_and(|info| info.is_object() && !info.as_object().is_some_and(|o| o.is_empty()))
}

fn read_small(path: &Path) -> Option<Zeroizing<String>> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok().map(Zeroizing::new)
}

/// Asks the macOS keychain for Cursor Agent's token. The first read raises
/// the system's "allow access" prompt; only called when the user opted in.
async fn token_from_keychain(executor: &BackgroundExecutor) -> Option<Zeroizing<String>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let call = Call {
        program: SECURITY.into(),
        args: [
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ]
        .map(Into::into)
        .to_vec(),
        env: Vec::new(),
        deadline: KEYCHAIN_TIMEOUT,
        limit: crate::usage_cli::OUTPUT_LIMIT,
    };
    let ran = Programs::default().run(executor, call).await.ok()?;
    if ran.code != Some(0) {
        return None;
    }
    let token = std::str::from_utf8(&ran.stdout).ok()?.trim();
    (!token.is_empty()).then(|| Zeroizing::new(token.to_string()))
}

/// Where a read found, or did not find, a token.
pub enum Found {
    Token(CursorToken),
    /// Cursor Agent is signed in, but keeps the token where this read was not
    /// allowed to look.
    InKeychain,
    Nothing,
}

async fn find_token(executor: &BackgroundExecutor, keychain_allowed: bool) -> Found {
    if keychain_allowed
        && let Some(token) = token_from_keychain(executor)
            .await
            .and_then(|raw| parse_token(&raw))
    {
        return Found::Token(token);
    }
    executor
        .spawn(async move {
            let directory =
                config_directory(util::paths::home_dir(), |name| std::env::var(name).ok());
            if let Some(token) = read_small(&directory.join("auth.json"))
                .and_then(|text| token_from_auth_file(&text))
                .and_then(|raw| parse_token(&raw))
            {
                return Found::Token(token);
            }
            let signed_in = read_small(&directory.join("cli-config.json"))
                .is_some_and(|text| config_names_an_account(&text));
            if signed_in && cfg!(target_os = "macos") && !keychain_allowed {
                Found::InKeychain
            } else {
                Found::Nothing
            }
        })
        .await
}

/// A dashboard number: a JSON number or a numeric string.
fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number: &f64| number.is_finite())
}

/// A billing date, as epoch seconds, epoch milliseconds or RFC 3339.
pub fn parse_instant(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let value = value?;
    if let Some(text) = value.as_str()
        && let Ok(at) = DateTime::parse_from_rfc3339(text.trim())
    {
        return Some(at.with_timezone(&Utc));
    }
    let number = number(Some(value))? as i64;
    let millis = if number > 1_000_000_000_000 {
        number
    } else {
        number.checked_mul(1000)?
    };
    Utc.timestamp_millis_opt(millis).single()
}

fn pool_percent(pool: &Value) -> Option<f64> {
    if let (Some(used), Some(limit)) = (number(pool.get("used")), number(pool.get("limit")))
        && limit > 0.0
    {
        return Some(used / limit * 100.0);
    }
    number(pool.get("totalPercentUsed"))
}

fn is_enabled(pool: &Value) -> Option<bool> {
    pool.get("enabled").and_then(Value::as_bool)
}

fn percent(value: f64) -> u8 {
    value.round().clamp(0.0, 100.0) as u8
}

/// The windows in a usage summary: the plan's included usage, then on-demand
/// spending when it is switched on.
pub fn parse_summary(body: &str) -> Option<Vec<UsageWindow>> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let summary: Value = serde_json::from_str(body).ok()?;
    let usage = summary.get("individualUsage")?;
    let start = parse_instant(summary.get("billingCycleStart"));
    let end = parse_instant(summary.get("billingCycleEnd"));
    let length = match (start, end) {
        (Some(start), Some(end)) if end > start => (end - start).to_std().unwrap_or(MONTH),
        _ => MONTH,
    };

    // A team seat reports the member's allowance as `overall`, and a disabled
    // `plan` must not hide the pool Cursor actually meters.
    let plan = usage.get("plan").filter(|pool| pool.is_object());
    let overall = usage.get("overall").filter(|pool| pool.is_object());
    let plan = match (plan, overall) {
        (Some(plan), Some(overall))
            if is_enabled(plan) == Some(false) && is_enabled(overall) == Some(true) =>
        {
            Some(overall)
        }
        (Some(plan), _) => Some(plan),
        (None, overall) => overall,
    };
    let mut windows = Vec::new();
    if let Some(plan) = plan.filter(|plan| is_enabled(plan) != Some(false))
        && let Some(used) = number(plan.get("totalPercentUsed")).or_else(|| pool_percent(plan))
    {
        windows.push(UsageWindow {
            percent: percent(used),
            resets_at: end,
            label: None,
            kind: WindowKind::Span(length),
            short_of_full: false,
        });
    }
    if let Some(on_demand) = usage
        .get("onDemand")
        .filter(|pool| is_enabled(pool) == Some(true))
        && let Some(used) = pool_percent(on_demand)
    {
        windows.push(UsageWindow {
            percent: percent(used),
            resets_at: end,
            label: None,
            kind: WindowKind::Named {
                tag: "od",
                name: "On-demand",
            },
            short_of_full: false,
        });
    }
    Some(windows)
}

/// The windows of a usage summary with the plan it names. A seat flagged as
/// unlimited is metered against nothing, which is an answer and not a failed
/// read.
fn parse_reading(body: &str) -> Option<Reading> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let summary: Value = serde_json::from_str(body).ok()?;
    let plan = summary
        .get("membershipType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .map(|plan| plan.to_string().into());
    let unlimited = summary.get("isUnlimited") == Some(&Value::Bool(true));
    let windows = if unlimited {
        // The figures such a seat still sends are measured against nothing.
        Vec::new()
    } else {
        parse_summary(body)?
    };
    Some(Reading {
        windows,
        plan,
        balance: unlimited.then_some(Balance::Unlimited),
        ..Default::default()
    })
}

/// What a reply means for the display. The body is read for the numbers only
/// and never shown.
pub fn outcome_for_reply(status: u16, body: &str) -> Outcome {
    match status {
        200..=299 => match parse_reading(body) {
            Some(reading) if !reading.windows.is_empty() || reading.balance.is_some() => {
                Outcome::Windows(reading)
            }
            Some(reading) => Outcome::Clear(
                Failure::new(
                    FailureKind::UsageUnavailable,
                    mark("Cursor reported no usage allowance for this account"),
                )
                .on_plan(reading.plan)
                .unavailable(),
            ),
            None => Outcome::Keep(Failure::new(
                FailureKind::Parse,
                mark("the usage reply could not be read"),
            )),
        },
        // A redirect is not followed, so it is no answer at all.
        300..=399 => Outcome::Keep(Failure::new(FailureKind::Network, REQUEST_FAILED)),
        401 => Outcome::Keep(Failure::new(FailureKind::StaleToken, SIGN_IN_AGAIN)),
        429 => Outcome::Keep(Failure::new(
            FailureKind::RateLimited,
            mark("asked too often"),
        )),
        status => Outcome::Keep(Failure::new(
            FailureKind::Server,
            tr_message!("the usage endpoint answered {status}", status),
        )),
    }
}

/// Asks for the usage of the account `token` signs into, with no deadline of
/// its own: a deadline is a policy, and under gpui's test executor a timer
/// races the request on a virtual clock.
pub async fn request_usage(http_client: Arc<dyn HttpClient>, token: &CursorToken) -> Outcome {
    let cookie = session_cookie(token);
    let Ok(mut cookie) = http_client::http::HeaderValue::from_str(&cookie) else {
        return Outcome::Clear(Failure::new(FailureKind::MissingCredentials, SIGN_IN_AGAIN));
    };
    // Keeps the token out of any header dump the HTTP layer logs.
    cookie.set_sensitive(true);
    let Ok(request) = Request::builder()
        .uri(USAGE_URL)
        .header("Accept", "application/json")
        .header("Origin", DASHBOARD_ORIGIN)
        .header("Referer", format!("{DASHBOARD_ORIGIN}/dashboard"))
        .header("Cookie", cookie)
        // A redirect would carry the token somewhere else.
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::default())
    else {
        return Outcome::Keep(Failure::new(
            FailureKind::Unknown,
            mark("the usage request could not be built"),
        ));
    };
    let Ok(mut response) = http_client.send(request).await else {
        return Outcome::Keep(Failure::new(FailureKind::Network, REQUEST_FAILED));
    };
    let status = response.status().as_u16();
    let wait = claude::retry_after(&response);
    let body = match capped_body(response.body_mut(), MAX_BODY_BYTES).await {
        Ok(body) => body,
        // The status still says what it says, and no body is no reading.
        Err(NoReply::TooLarge) => Vec::new(),
        Err(NoReply::TimedOut | NoReply::Unreachable) => {
            return Outcome::Keep(Failure::new(
                FailureKind::Network,
                mark("the usage reply could not be read"),
            ));
        }
    };
    match outcome_for_reply(status, &String::from_utf8_lossy(&body)) {
        Outcome::Keep(failure) if failure.kind == FailureKind::RateLimited => {
            Outcome::Keep(failure.retry_after(wait, Utc::now()))
        }
        outcome => outcome,
    }
}

/// What a sign-in the user has not let Zode look for gives.
fn kept_in_keychain() -> Outcome {
    Outcome::Clear(Failure::new(
        FailureKind::NeedsPermission,
        mark(
            "Cursor Agent keeps its sign-in in the keychain; turn on \
         Cursor Usage From Keychain to read it",
        ),
    ))
}

/// Reads Cursor's usage with the sign-in Cursor Agent keeps on this machine.
/// `keychain_allowed` is the user's opt-in to the macOS keychain read.
pub async fn fetch(
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    keychain_allowed: bool,
) -> Outcome {
    let token = match find_token(&executor, keychain_allowed).await {
        Found::Token(token) => token,
        Found::InKeychain => {
            return kept_in_keychain();
        }
        Found::Nothing => return Outcome::Absent,
    };
    read_with(&token, http_client, executor).await
}

pub(crate) async fn read_with(
    token: &CursorToken,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Outcome {
    ask_with(token, http_client, executor)
        .await
        .of_account(account_key(&[&token.subject]))
}

async fn ask_with(
    token: &CursorToken,
    http_client: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> Outcome {
    if token
        .expires_at
        .is_some_and(|expires| expires <= Utc::now())
    {
        return Outcome::Keep(Failure::new(
            FailureKind::StaleToken,
            mark("sign-in expired; run `cursor-agent login`"),
        ));
    }
    let read = request_usage(http_client, token);
    let timeout = async {
        executor.timer(REQUEST_TIMEOUT).await;
        Outcome::Keep(Failure::new(
            FailureKind::Network,
            mark("the usage endpoint did not answer in time"),
        ))
    };
    smol::future::or(read, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_client::{FakeHttpClient, RedirectPolicy, Response};

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .map(|at| at.with_timezone(&Utc))
            .unwrap()
    }

    fn jwt(payload: &str) -> String {
        let encode = |text: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
        format!(
            "{}.{}.signature",
            encode(r#"{"alg":"HS256"}"#),
            encode(payload)
        )
    }

    #[test]
    fn a_sign_in_behind_the_opt_in_asks_for_the_permission() {
        assert_eq!(
            kept_in_keychain().cleared(),
            Some(FailureKind::NeedsPermission)
        );
    }

    #[test]
    fn a_token_names_its_account_and_expiry() {
        let token = parse_token(&jwt(r#"{"sub":"auth0|user_1","exp":1766400000}"#)).unwrap();
        assert_eq!(token.subject, "auth0|user_1");
        assert_eq!(token.expires_at, Some(at("2025-12-22T10:40:00Z")));
        assert!(parse_token(&jwt(r#"{"exp":1}"#)).is_none(), "no account");
        assert!(parse_token("not-a-jwt").is_none());
    }

    #[test]
    fn the_cookie_is_the_subject_and_token_as_the_website_sends_them() {
        let raw = jwt(r#"{"sub":"auth0|user_1"}"#);
        let token = parse_token(&raw).unwrap();
        assert_eq!(
            session_cookie(&token).as_str(),
            format!("WorkosCursorSessionToken=auth0%7Cuser_1%3A%3A{raw}")
        );
    }

    #[test]
    fn only_an_auth_file_holding_a_token_gives_one() {
        assert_eq!(
            token_from_auth_file(r#"{"accessToken":"a.b.c","refreshToken":"r"}"#)
                .as_deref()
                .map(String::as_str),
            Some("a.b.c")
        );
        assert!(token_from_auth_file(r#"{"storedIn":"os-secret-store"}"#).is_none());
        assert!(token_from_auth_file("{").is_none());
        assert!(config_names_an_account(
            r#"{"authInfo":{"email":"someone@example.com"}}"#
        ));
        assert!(!config_names_an_account(r#"{"authInfo":{}}"#));
        assert!(!config_names_an_account(r#"{"version":1}"#));
    }

    #[test]
    fn billing_dates_come_in_three_shapes() {
        let expected = Some(at("2026-12-01T00:00:00Z"));
        assert_eq!(parse_instant(Some(&Value::from(1_796_083_200))), expected);
        assert_eq!(
            parse_instant(Some(&Value::from(1_796_083_200_000_i64))),
            expected
        );
        assert_eq!(
            parse_instant(Some(&Value::from("2026-12-01T00:00:00.000Z"))),
            expected
        );
        assert_eq!(parse_instant(Some(&Value::from("soon"))), None);
    }

    #[test]
    fn the_plan_and_on_demand_pools_become_windows() {
        let body = r#"{
            "billingCycleStart": "2026-12-01T00:00:00.000Z",
            "billingCycleEnd": "2026-12-31T00:00:00.000Z",
            "membershipType": "pro",
            "individualUsage": {
                "plan": {"enabled": true, "used": 1500, "limit": 2000, "totalPercentUsed": 42.4},
                "onDemand": {"enabled": true, "used": 5, "limit": 20}
            }
        }"#;
        let windows = parse_summary(body).unwrap();
        assert_eq!(
            windows,
            vec![
                UsageWindow {
                    percent: 42,
                    resets_at: Some(at("2026-12-31T00:00:00Z")),
                    label: None,
                    kind: WindowKind::Span(Duration::from_secs(30 * 24 * 60 * 60)),
                    short_of_full: false,
                },
                UsageWindow {
                    percent: 25,
                    resets_at: Some(at("2026-12-31T00:00:00Z")),
                    label: None,
                    kind: WindowKind::Named {
                        tag: "od",
                        name: "On-demand"
                    },
                    short_of_full: false,
                },
            ]
        );
    }

    #[test]
    fn a_team_seat_reads_its_overall_pool_and_skips_a_switched_off_one() {
        let body = r#"{"individualUsage": {
            "plan": {"enabled": false, "totalPercentUsed": 0},
            "overall": {"enabled": true, "used": 30, "limit": 40},
            "onDemand": {"enabled": false, "used": 9, "limit": 10}
        }}"#;
        let windows = parse_summary(body).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].percent, 75);
    }

    fn reading(body: &str) -> crate::Reading {
        match outcome_for_reply(200, body) {
            Outcome::Windows(reading) => reading,
            outcome => panic!("{body}: {outcome:?}"),
        }
    }

    #[test]
    fn only_a_seat_flagged_unlimited_is_good_with_no_windows() {
        // M4: a pool that is switched off says nothing of there being no limit.
        for body in [
            r#"{"membershipType": "team", "individualUsage": {"plan": {"enabled": false}}}"#,
            r#"{"membershipType": "team", "individualUsage":
                {"plan": {"enabled": false}, "overall": {"enabled": true}}}"#,
        ] {
            let now = Utc::now();
            let mut source = crate::SourceState::new(project::AgentId::new(
                project::CURSOR_AGENT_ID.to_string(),
            ));
            source.apply(outcome_for_reply(200, body), now);
            assert_eq!(source.balance, None, "{body}");
            assert_eq!(source.plan, Some("team".into()), "{body}");
            let failure = source.failure.expect("no allowance");
            assert!(failure.unavailable, "{body}");
            assert_eq!(failure.kind, FailureKind::UsageUnavailable, "{body}");
            assert_eq!(
                failure.message.as_ref(),
                "Cursor reported no usage allowance for this account"
            );
        }

        for body in [
            r#"{"membershipType": "enterprise", "isUnlimited": true}"#,
            r#"{"membershipType": " enterprise ", "isUnlimited": true, "individualUsage": null}"#,
            // The figures an unlimited seat still sends are not a quota.
            r#"{"membershipType": "enterprise", "isUnlimited": true, "individualUsage":
                {"plan": {"enabled": true, "totalPercentUsed": 4}}}"#,
        ] {
            let reading = reading(body);
            assert!(reading.windows.is_empty(), "{body}");
            assert_eq!(reading.balance, Some(crate::Balance::Unlimited), "{body}");
            assert_eq!(reading.plan, Some("enterprise".into()), "{body}");
        }
    }

    #[test]
    fn a_switched_off_plan_with_spending_on_demand_still_has_that_to_show() {
        let reading = reading(
            r#"{"individualUsage": {"plan": {"enabled": false},
                "onDemand": {"enabled": true, "used": 1, "limit": 2}}}"#,
        );
        assert_eq!((reading.windows.len(), reading.balance), (1, None));
        assert_eq!(reading.plan, None);
    }

    #[test]
    fn a_metered_seat_names_its_plan_and_one_reporting_nothing_is_not_unlimited() {
        let metered = reading(
            r#"{"membershipType": "pro", "isUnlimited": false,
                "individualUsage": {"plan": {"enabled": true, "totalPercentUsed": 10}}}"#,
        );
        assert_eq!(metered.plan, Some("pro".into()));
        assert_eq!(metered.balance, None);
        assert_eq!(
            outcome_for_reply(200, r#"{"individualUsage": {}}"#).cleared(),
            Some(FailureKind::UsageUnavailable)
        );
        assert_eq!(
            outcome_for_reply(200, "{}").kept(),
            Some(FailureKind::Parse)
        );
    }

    #[test]
    fn each_refusal_names_its_kind_without_the_body() {
        for (status, kind) in [
            (401, FailureKind::StaleToken),
            (403, FailureKind::Server),
            (429, FailureKind::RateLimited),
            (500, FailureKind::Server),
        ] {
            let Outcome::Keep(failure) = outcome_for_reply(status, "secret") else {
                panic!("{status} keeps what is on screen");
            };
            assert_eq!(failure.kind, kind, "{status}");
            assert!(!failure.message.contains("secret"), "{status}");
        }
        assert_eq!(
            outcome_for_reply(200, "<html>").kept(),
            Some(FailureKind::Parse)
        );
    }

    #[gpui::test]
    async fn a_rate_limit_carries_the_wait_cursor_asked_for(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let client = FakeHttpClient::create(|_| async move {
            Ok(Response::builder()
                .status(429)
                .header("retry-after", "90")
                .body("".into())
                .unwrap())
        });
        let token = parse_token(&jwt(r#"{"sub":"auth0|user_1","exp":4102444800}"#)).unwrap();
        let before = Utc::now();
        let Outcome::Keep(limited) = request_usage(client, &token).await else {
            panic!("a rate limit keeps");
        };
        assert_eq!(limited.kind, FailureKind::RateLimited);
        let wait = limited.retry_at.expect("cursor named a wait") - before;
        assert!((90..=91).contains(&wait.num_seconds()), "{wait}");
    }

    #[gpui::test]
    async fn the_cookie_follows_no_redirect(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let refused = Arc::new(std::sync::Mutex::new(Vec::new()));
        let client = FakeHttpClient::create({
            let refused = refused.clone();
            move |request| {
                refused.lock().unwrap().push(
                    request.extensions().get::<RedirectPolicy>() == Some(&RedirectPolicy::NoFollow),
                );
                async move {
                    Ok(Response::builder()
                        .status(302)
                        .header("location", "http://cursor.com/elsewhere")
                        .body("".into())?)
                }
            }
        });
        let token = parse_token(&jwt(r#"{"sub":"auth0|user_1","exp":4102444800}"#)).unwrap();
        let outcome = request_usage(client, &token).await;
        assert_eq!(*refused.lock().unwrap(), [true]);
        assert_eq!(
            outcome,
            Outcome::Keep(Failure::new(FailureKind::Network, REQUEST_FAILED))
        );
    }

    #[test]
    fn the_request_carries_the_cookie_and_reads_the_reply() {
        let raw = jwt(r#"{"sub":"auth0|user_1","exp":4102444800}"#);
        let token = parse_token(&raw).unwrap();
        let expected_cookie = session_cookie(&token).to_string();
        let client = FakeHttpClient::create(move |request| {
            let expected_cookie = expected_cookie.clone();
            async move {
                assert_eq!(request.uri().to_string(), USAGE_URL);
                assert_eq!(
                    request
                        .headers()
                        .get("Cookie")
                        .and_then(|value| value.to_str().ok()),
                    Some(expected_cookie.as_str())
                );
                Ok(Response::builder()
                    .status(200)
                    .body(
                        r#"{"individualUsage":{"plan":{"enabled":true,"totalPercentUsed":10}}}"#
                            .into(),
                    )
                    .unwrap())
            }
        });
        let outcome = smol::block_on(request_usage(client, &token));
        assert!(
            matches!(&outcome, Outcome::Windows(reading) if reading.windows.len() == 1 && reading.windows[0].percent == 10),
            "{outcome:?}"
        );
    }
}
