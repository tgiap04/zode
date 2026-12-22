//! Antigravity's quota, as `agy usage` reports it.
//!
//! No token is read here: only `agy` can authenticate against its quota
//! endpoint with the Google credential it keeps in the OS keychain, and its
//! `usage` subcommand does that silently, never by opening a browser. Before
//! asking it, this checks -- without reading the secret -- that a credential
//! exists at all, so a machine where agy was never signed in never starts it.
//!
//! Ported from Orca's `rate-limits/providers/antigravity` (MIT).

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::BackgroundExecutor;
use serde_json::Value;
use util::command::{Stdio, new_command};

use crate::{Outcome, UsageWindow, WindowKind};

/// Before this, `agy usage` was not a subcommand: older builds take the word
/// as a prompt, which spends a billed model turn.
const MIN_USAGE_VERSION: (u64, u64, u64) = (1, 5, 22);
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// A warm read takes two to three seconds; a cold one also self-checks.
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);

const SIGNED_OUT_PHRASES: &[&str] = &[
    "not logged into antigravity",
    "not logged in",
    "not signed in",
    "not authenticated",
    "not-authenticated",
    "unauthenticated",
    "run agy login",
    "please log in",
    "sign in to antigravity",
    "no credentials",
    "authentication required",
];
/// `agy usage` prints this for a revoked token and for a transient refresh
/// error alike, so it is not proof of being signed out.
const AMBIGUOUS_SIGN_IN_PHRASE: &str = "please sign in to view account usage";
const NO_QUOTA_PHRASE: &str = "no quota summary is available for this account";
const AGY_ERROR_PREFIX: &str = "AGY_ERROR:";

const NO_QUOTA: &str = "this plan reports no quota windows";

/// Whether agy holds a login on this machine, as far as can be told without
/// reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credentials {
    Present,
    Missing,
    /// The keychain could not say; asking agy might raise an unlock prompt.
    Unknown,
}

/// Why `agy usage` gave no reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    SignedOut,
    Other(Outcome),
}

/// The first `major.minor.patch` in `agy --version`'s output.
pub fn parse_version(output: &str) -> Option<(u64, u64, u64)> {
    output.split_whitespace().find_map(|token| {
        let token = token.trim_start_matches('v');
        let core = token.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
        Some((parts.next()??, parts.next()??, parts.next()??))
    })
}

pub fn supports_usage_subcommand(version: (u64, u64, u64)) -> bool {
    version >= MIN_USAGE_VERSION
}

fn reset_instant(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(value?.as_str()?)
        .ok()?
        .with_timezone(&Utc);
    // agy sends a zero-value timestamp for a window with no reset scheduled.
    (at.timestamp() > 0).then_some(at)
}

fn window_from_bucket(bucket: &Value, group: &str) -> Option<UsageWindow> {
    bucket.get("id")?.as_str().filter(|id| !id.is_empty())?;
    let remaining = bucket
        .get("remaining_fraction")?
        .as_f64()
        .filter(|fraction| fraction.is_finite())?;
    let kind = match bucket.get("window").and_then(Value::as_str) {
        Some("weekly") => WindowKind::Weekly,
        Some("5h") => WindowKind::Session,
        _ => WindowKind::Unknown,
    };
    Some(UsageWindow {
        percent: ((1.0 - remaining) * 100.0).round().clamp(0.0, 100.0) as u8,
        resets_at: reset_instant(bucket.get("reset_time")),
        label: Some(group.to_string().into()),
        kind,
    })
}

/// The windows in one `{"status":"SUCCESS","command":{"name":"usage",...}}`
/// envelope, or `None` when it is not a quota reply.
fn parse_envelope(envelope: &Value) -> Option<Vec<UsageWindow>> {
    if envelope.get("status")?.as_str()? != "SUCCESS" {
        return None;
    }
    let command = envelope.get("command")?;
    if command.get("name")?.as_str()? != "usage" {
        return None;
    }
    let groups = command.get("data")?.get("groups")?.as_array()?;
    let mut windows = Vec::new();
    for group in groups {
        let Some(name) = group
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let buckets = group.get("buckets").and_then(Value::as_array);
        for bucket in buckets.into_iter().flatten() {
            // A disabled bucket is unmetered; drawing it as unused would
            // invent headroom beside a pool that has run out.
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            windows.extend(window_from_bucket(bucket, name));
        }
    }
    if !groups.is_empty() && windows.is_empty() {
        return None;
    }
    Some(windows)
}

/// The reading in `agy usage --output-format json`'s output, which may have log
/// lines around the JSON.
pub fn parse_usage(stdout: &str) -> Option<Vec<UsageWindow>> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|envelope| parse_envelope(&envelope))
}

fn classify_structured(line: &str) -> Option<Failure> {
    let payload = line.split_once(AGY_ERROR_PREFIX)?.1.trim();
    let error: Value = serde_json::from_str(payload).ok()?;
    let status = error
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_uppercase();
    let code = error.get("error_code").and_then(Value::as_u64);
    if status == "UNAUTHENTICATED" || code == Some(401) {
        Some(Failure::SignedOut)
    } else if status == "PERMISSION_DENIED" || code == Some(403) {
        Some(Failure::Other(Outcome::Clear(NO_QUOTA.into())))
    } else if status == "RESOURCE_EXHAUSTED" || code == Some(429) {
        Some(Failure::Other(Outcome::Keep("asked too often".into())))
    } else if code.is_some_and(|code| (500..600).contains(&code)) {
        Some(Failure::Other(Outcome::Keep(
            "the usage endpoint answered an error".into(),
        )))
    } else {
        None
    }
}

/// Why agy gave no reading, from what it printed. Its text is never shown:
/// it can name the account.
pub fn classify_failure(stdout: &str, stderr: &str) -> Failure {
    let output = format!("{stdout}\n{stderr}");
    if let Some(failure) = output.lines().find_map(classify_structured) {
        return failure;
    }
    let lower = output.to_lowercase();
    if lower.contains(AMBIGUOUS_SIGN_IN_PHRASE) {
        Failure::Other(Outcome::Keep("the sign-in could not be verified".into()))
    } else if SIGNED_OUT_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        Failure::SignedOut
    } else if lower.contains(NO_QUOTA_PHRASE) {
        Failure::Other(Outcome::Clear(NO_QUOTA.into()))
    } else {
        Failure::Other(Outcome::Keep("agy did not report a quota".into()))
    }
}

/// What to show for a failed read. Signed out with a credential on file is a
/// sign-in that has lapsed; signed out with none is an agy nobody signed into.
pub fn failure_outcome(failure: Failure, credentials: Credentials) -> Outcome {
    match (failure, credentials) {
        (Failure::SignedOut, Credentials::Present) => Outcome::Clear("sign in again in agy".into()),
        (Failure::SignedOut, _) => Outcome::Absent,
        (Failure::Other(outcome), _) => outcome,
    }
}

/// What a successful read shows.
pub fn reading_outcome(windows: Vec<UsageWindow>) -> Outcome {
    if windows.is_empty() {
        Outcome::Clear(NO_QUOTA.into())
    } else {
        Outcome::Windows(windows)
    }
}

/// Whether a token file agy keeps when it bypasses the keychain exists.
fn token_file_present(home: &Path) -> bool {
    let directory = home.join(".gemini").join("antigravity-cli");
    ["antigravity-oauth-token", "antigravity-oauth-token-unified"]
        .iter()
        .any(|name| directory.join(name).is_file())
}

/// Whether the keychain holds an item for either of agy's sign-in slots.
///
/// `find-generic-password` without `-w` or `-g` reads attributes only, which
/// never asks for the keychain password.
async fn keychain_item_present(executor: &BackgroundExecutor) -> Credentials {
    const ITEM_NOT_FOUND: i32 = 44;
    let mut missing = 0;
    for account in ["antigravity", "antigravity-unified"] {
        let mut command = new_command("/usr/bin/security");
        command
            .args(["find-generic-password", "-s", "gemini", "-a", account])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match run_within(executor, &mut command, VERSION_TIMEOUT).await {
            Some(output) if output.status.success() => return Credentials::Present,
            Some(output) if output.status.code() == Some(ITEM_NOT_FOUND) => missing += 1,
            _ => {}
        }
    }
    if missing == 2 {
        Credentials::Missing
    } else {
        Credentials::Unknown
    }
}

async fn credentials(executor: &BackgroundExecutor) -> Credentials {
    let file = executor
        .spawn(async { token_file_present(util::paths::home_dir()) })
        .await;
    if file {
        Credentials::Present
    } else if cfg!(target_os = "macos") {
        keychain_item_present(executor).await
    } else {
        Credentials::Unknown
    }
}

async fn run_within(
    executor: &BackgroundExecutor,
    command: &mut util::command::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    let output = async { command.output().await.ok() };
    let deadline = async {
        executor.timer(timeout).await;
        None
    };
    smol::future::or(output, deadline).await
}

/// Reads Antigravity's quota from the `agy` on this machine.
pub async fn fetch(executor: BackgroundExecutor) -> Outcome {
    let Some(agy) = executor.spawn(async { which::which("agy").ok() }).await else {
        return Outcome::Absent;
    };
    let credentials = credentials(&executor).await;
    match credentials {
        Credentials::Missing => return Outcome::Absent,
        Credentials::Unknown if cfg!(target_os = "macos") => {
            return Outcome::Keep("the keychain could not be checked".into());
        }
        _ => {}
    }

    let agy_command = |args: &[&str]| {
        let mut command = new_command(&agy);
        command
            .args(args)
            // The updater must not run, or replace the binary, during a read.
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    };

    let version = run_within(&executor, &mut agy_command(&["--version"]), VERSION_TIMEOUT)
        .await
        .filter(|output| output.status.success())
        .and_then(|output| {
            parse_version(&String::from_utf8_lossy(&output.stdout))
                .or_else(|| parse_version(&String::from_utf8_lossy(&output.stderr)))
        });
    match version {
        Some(version) if supports_usage_subcommand(version) => {}
        Some(_) => {
            let (major, minor, patch) = MIN_USAGE_VERSION;
            return Outcome::Clear(format!("needs agy {major}.{minor}.{patch} or newer").into());
        }
        None => return Outcome::Keep("the agy version could not be read".into()),
    }

    let Some(output) = run_within(
        &executor,
        &mut agy_command(&["usage", "--output-format", "json"]),
        USAGE_TIMEOUT,
    )
    .await
    else {
        return Outcome::Keep("agy did not answer in time".into());
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_usage(&stdout) {
        Some(windows) => reading_outcome(windows),
        None => failure_outcome(
            classify_failure(&stdout, &String::from_utf8_lossy(&output.stderr)),
            credentials,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .map(|at| at.with_timezone(&Utc))
            .unwrap()
    }

    /// Recorded from `agy usage --output-format json` 1.6.1, with log noise
    /// around it as agy sometimes prints.
    const RECORDED: &str = concat!(
        "jetski: starting\n",
        r#"{"conversation_id":"","status":"SUCCESS","response":"Gemini Models\tWeekly Limit Remaining\t98%\t2026-12-26T09:45:57Z\n","duration_seconds":0,"num_turns":0,"command":{"name":"usage","data":{"description":"Within each group, models share a weekly limit.","groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.9823343753814697,"reset_time":"2026-12-26T09:45:57Z"}]}]}}}"#,
        "\n"
    );

    #[test]
    fn a_recorded_reading_parses_to_a_weekly_window_per_group() {
        assert_eq!(
            parse_usage(RECORDED),
            Some(vec![UsageWindow {
                percent: 2,
                resets_at: Some(at("2026-12-26T09:45:57Z")),
                label: Some("Gemini Models".into()),
                kind: WindowKind::Weekly,
            }])
        );
    }

    #[test]
    fn zero_value_reset_times_read_as_no_reset_and_disabled_buckets_are_skipped() {
        let envelope = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-weekly","window":"weekly","remaining_fraction":0.25,"reset_time":"2026-12-10T12:00:00Z"},
                {"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},
                {"id":"3p-off","window":"5h","remaining_fraction":1,"disabled":true}
            ]},
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-5h","window":"5h","remaining_fraction":1,"reset_time":"0001-01-01T00:00:00Z"},
                {"id":"gemini-odd","window":"daily","remaining_fraction":0.5}
            ]}
        ]}}}"#
            .replace('\n', "");
        let windows = parse_usage(&envelope).expect("a quota reply");
        let summary: Vec<(WindowKind, u8, Option<DateTime<Utc>>)> = windows
            .iter()
            .map(|window| (window.kind, window.percent, window.resets_at))
            .collect();
        assert_eq!(
            summary,
            vec![
                (WindowKind::Weekly, 75, Some(at("2026-12-10T12:00:00Z"))),
                (WindowKind::Session, 0, None),
                (WindowKind::Session, 0, None),
                (WindowKind::Unknown, 50, None),
            ]
        );
    }

    #[test]
    fn a_reply_that_is_not_a_quota_reply_is_no_reading() {
        assert_eq!(parse_usage(""), None);
        assert_eq!(
            parse_usage(r#"{"status":"SUCCESS","response":"hello","num_turns":1}"#),
            None,
            "a model turn is not a quota"
        );
        assert_eq!(parse_usage(r#"{"status":"ERROR","error":"boom"}"#), None);
        assert_eq!(
            parse_usage(
                r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"x"}]}]}}}"#
            ),
            None,
            "groups with no readable bucket are a shape change, not an empty quota"
        );
        assert_eq!(
            parse_usage(r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#),
            Some(Vec::new())
        );
        assert_eq!(reading_outcome(Vec::new()), Outcome::Clear(NO_QUOTA.into()));
    }

    #[test]
    fn the_usage_subcommand_is_used_only_from_the_version_that_has_it() {
        assert_eq!(parse_version("1.6.1\n"), Some((1, 6, 1)));
        assert_eq!(parse_version("agy version v1.5.22-beta"), Some((1, 5, 22)));
        assert_eq!(parse_version("agy"), None);
        assert!(supports_usage_subcommand((1, 5, 22)));
        assert!(supports_usage_subcommand((2, 0, 0)));
        assert!(!supports_usage_subcommand((1, 5, 21)));
    }

    #[test]
    fn a_signed_out_agy_is_hidden_unless_a_credential_says_it_lapsed() {
        let signed_out = classify_failure("", "Error: not logged in. Run agy login.");
        assert_eq!(signed_out, Failure::SignedOut);
        assert_eq!(
            failure_outcome(signed_out.clone(), Credentials::Unknown),
            Outcome::Absent,
            "signed out with nothing on file: not set up here"
        );
        assert_eq!(
            failure_outcome(signed_out, Credentials::Present),
            Outcome::Clear("sign in again in agy".into())
        );
        assert_eq!(
            classify_failure(
                r#"AGY_ERROR: {"status":"UNAUTHENTICATED","error_code":401}"#,
                ""
            ),
            Failure::SignedOut
        );
    }

    #[test]
    fn other_failures_say_what_happened_without_echoing_agy() {
        assert_eq!(
            classify_failure(
                r#"AGY_ERROR: {"status":"RESOURCE_EXHAUSTED","error_code":429}"#,
                ""
            ),
            Failure::Other(Outcome::Keep("asked too often".into()))
        );
        assert_eq!(
            classify_failure(r#"AGY_ERROR: {"error_code":503}"#, ""),
            Failure::Other(Outcome::Keep("the usage endpoint answered an error".into()))
        );
        assert_eq!(
            classify_failure("", "Please sign in to view account usage."),
            Failure::Other(Outcome::Keep("the sign-in could not be verified".into())),
            "ambiguous: a revoked token or a transient refresh error"
        );
        assert_eq!(
            classify_failure("", "No quota summary is available for this account."),
            Failure::Other(Outcome::Clear(NO_QUOTA.into()))
        );
        assert_eq!(
            classify_failure("", "someone@example.com ya29.secret-looking-token"),
            Failure::Other(Outcome::Keep("agy did not report a quota".into()))
        );
    }
}
