//! Antigravity's quota, as `agy usage` reports it.
//!
//! No token is used here: only `agy` can authenticate against its quota
//! endpoint with the Google credential it keeps in the OS keychain, and its
//! `usage` subcommand does that silently, never by opening a browser. Before
//! asking it, this checks -- without reading the secret -- that a credential
//! exists at all, so a machine where agy was never signed in never starts it.
//!
//! Ported from Orca's `rate-limits/providers/antigravity` (MIT).

use i18n::{mark, tr_message};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::BackgroundExecutor;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, UsageWindow, WindowKind,
    usage_account_key::account_key,
    usage_cli::{Call, NotRun, Programs},
    usage_keyring::SECURITY,
    usage_reading::AccountKey,
    usage_secrets::Secret,
    zcode_credentials::read_capped,
};

/// Before this, `agy usage` was not a subcommand: older builds take the word
/// as a prompt, which spends a billed model turn.
const MIN_USAGE_VERSION: (u64, u64, u64) = (1, 5, 22);
const TOKEN_FILE_LIMIT: usize = 1024 * 1024;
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

const SIGNED_OUT: &str =
    mark("Antigravity usage is not available. Sign in with `agy` to report this account’s quota.");
const NO_QUOTA: &str =
    mark("Antigravity usage is not available. agy reported no quota for this account.");
const RATE_LIMITED: &str = mark(
    "Antigravity usage is not available right now. The Antigravity API is \
                            rate-limiting this account.",
);
const NOT_ENTITLED: &str = mark(
    "Antigravity usage is not available. This account is signed in but not \
                            entitled to Antigravity quota.",
);
const SERVER_ERROR: &str = mark(
    "Antigravity usage is not available right now. The Antigravity API \
                            returned a server error.",
);
const UNVERIFIED: &str = mark(
    "Antigravity usage is not available right now. Could not verify \
                          Antigravity sign-in. Try refreshing again; if this keeps happening, run \
                          `agy` to sign in.",
);
const PROXY_AUTH: &str = mark(
    "Antigravity usage is not available. The network proxy requires \
                          authentication (HTTP 407).",
);
const UNREAD: &str =
    mark("Antigravity usage is not available. The Antigravity CLI did not report a quota.");
const TIMED_OUT: &str =
    mark("Antigravity usage is not available. The Antigravity CLI did not answer in time.");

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
pub enum ReadFailure {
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
        short_of_full: false,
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

fn classify_structured(line: &str) -> Option<ReadFailure> {
    let payload = line.split_once(AGY_ERROR_PREFIX)?.1.trim();
    let error: Value = serde_json::from_str(payload).ok()?;
    let status = error
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_uppercase();
    let code = error.get("error_code").and_then(Value::as_u64);
    if status == "UNAUTHENTICATED" || code == Some(401) {
        Some(ReadFailure::SignedOut)
    } else if status == "PERMISSION_DENIED" || code == Some(403) {
        Some(ReadFailure::Other(Outcome::Keep(Failure::new(
            FailureKind::NoSubscription,
            NOT_ENTITLED,
        ))))
    } else if status == "RESOURCE_EXHAUSTED" || code == Some(429) {
        Some(ReadFailure::Other(Outcome::Keep(Failure::new(
            FailureKind::RateLimited,
            RATE_LIMITED,
        ))))
    } else if code.is_some_and(|code| (500..600).contains(&code)) {
        Some(ReadFailure::Other(Outcome::Keep(Failure::new(
            FailureKind::Server,
            SERVER_ERROR,
        ))))
    } else {
        None
    }
}

/// Whether `output`, in lower case, reports an HTTP 407 from a proxy. The
/// number alone is not enough: it has to stand on a line about the proxy.
fn asks_for_proxy_credentials(output: &str) -> bool {
    output.contains("proxy authentication required")
        || output.lines().any(|line| {
            let has = |word: &str| {
                line.split(|character: char| !character.is_ascii_alphanumeric())
                    .any(|found| found == word)
            };
            has("407") && has("proxy")
        })
}

/// Why agy gave no reading, from what it printed. Its text is never shown:
/// it can name the account.
pub fn classify_failure(stdout: &str, stderr: &str) -> ReadFailure {
    let output = format!("{stdout}\n{stderr}");
    if let Some(failure) = output.lines().find_map(classify_structured) {
        return failure;
    }
    let lower = output.to_lowercase();
    if asks_for_proxy_credentials(&lower) {
        ReadFailure::Other(Outcome::Keep(Failure::new(
            FailureKind::Network,
            PROXY_AUTH,
        )))
    } else if lower.contains(AMBIGUOUS_SIGN_IN_PHRASE) {
        ReadFailure::Other(Outcome::Keep(Failure::new(
            FailureKind::UsageUnavailable,
            UNVERIFIED,
        )))
    } else if SIGNED_OUT_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        ReadFailure::SignedOut
    } else if lower.contains(NO_QUOTA_PHRASE) {
        ReadFailure::Other(no_quota())
    } else {
        ReadFailure::Other(Outcome::Keep(Failure::new(FailureKind::Parse, UNREAD)))
    }
}

/// What to show for a failed read. Signed out with a credential on file is a
/// sign-in that has lapsed; signed out with none is an agy nobody signed into.
pub fn failure_outcome(failure: ReadFailure, credentials: Credentials) -> Outcome {
    match (failure, credentials) {
        (ReadFailure::SignedOut, Credentials::Present) => {
            Outcome::Clear(Failure::new(FailureKind::MissingCredentials, SIGNED_OUT))
        }
        (ReadFailure::SignedOut, _) => Outcome::Absent,
        (ReadFailure::Other(outcome), _) => outcome,
    }
}

fn no_quota() -> Outcome {
    Outcome::Clear(Failure::new(FailureKind::UsageUnavailable, NO_QUOTA).unavailable())
}

/// What a successful read shows.
pub fn reading_outcome(windows: Vec<UsageWindow>) -> Outcome {
    if windows.is_empty() {
        no_quota()
    } else {
        Outcome::Windows(windows.into())
    }
}

/// The token files agy keeps when it bypasses the keychain.
fn token_files(home: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let directory = home.join(".gemini").join("antigravity-cli");
    ["antigravity-oauth-token", "antigravity-oauth-token-unified"]
        .into_iter()
        .map(move |name| directory.join(name))
        .filter(|file| file.is_file())
}

/// Whose the token files are: by the token that outlives a renewal where they
/// have one, else by all they hold, so that a changed file is another account.
/// `None` for a sign-in in the keychain, whose owner cannot be told without
/// asking for the secret.
fn account(home: &Path) -> Option<AccountKey> {
    let files: Vec<_> = token_files(home)
        .filter_map(|file| read_capped(&file, TOKEN_FILE_LIMIT).ok())
        .map(|content| {
            let lasting = serde_json::from_slice(&content)
                .ok()
                .and_then(refresh_token);
            lasting.unwrap_or_else(|| Zeroizing::new(String::from_utf8_lossy(&content).into()))
        })
        .collect();
    let parts: Vec<&str> = files.iter().map(|file| file.as_str()).collect();
    (!parts.is_empty()).then(|| account_key(&parts))
}

fn refresh_token(file: Value) -> Option<Secret> {
    [Some(&file), file.get("token")]
        .into_iter()
        .flatten()
        .find_map(|held| held.get("refresh_token")?.as_str())
        .map(|token| Zeroizing::new(token.to_string()))
}

/// Whether the keychain holds an item for either of agy's sign-in slots.
///
/// `find-generic-password` without `-w` or `-g` reads attributes only, which
/// never asks for the keychain password.
async fn keychain_item_present(programs: &Programs, executor: &BackgroundExecutor) -> Credentials {
    const ITEM_NOT_FOUND: i32 = 44;
    let mut missing = 0;
    for account in ["antigravity", "antigravity-unified"] {
        let call = Call {
            program: SECURITY.into(),
            args: ["find-generic-password", "-s", "gemini", "-a", account]
                .map(Into::into)
                .to_vec(),
            env: Vec::new(),
            deadline: VERSION_TIMEOUT,
            limit: crate::usage_cli::OUTPUT_LIMIT,
        };
        match programs.run(executor, call).await {
            Ok(ran) if ran.code == Some(0) => return Credentials::Present,
            Ok(ran) if ran.code == Some(ITEM_NOT_FOUND) => missing += 1,
            _ => {}
        }
    }
    if missing == 2 {
        Credentials::Missing
    } else {
        Credentials::Unknown
    }
}

async fn credentials(
    home: &Path,
    programs: &Programs,
    executor: &BackgroundExecutor,
) -> Credentials {
    let home = home.to_path_buf();
    let file = executor
        .spawn(async move { token_files(&home).next().is_some() })
        .await;
    if file {
        Credentials::Present
    } else if cfg!(target_os = "macos") {
        keychain_item_present(programs, executor).await
    } else {
        Credentials::Unknown
    }
}

/// What to show instead of asking an `agy` of `version` for its quota, `None`
/// where it can be asked.
fn version_outcome(version: Option<(u64, u64, u64)>) -> Option<Outcome> {
    match version {
        Some(version) if supports_usage_subcommand(version) => None,
        Some(_) => {
            let (major, minor, patch) = MIN_USAGE_VERSION;
            let failure = Failure::new(
                FailureKind::UsageUnavailable,
                tr_message!(
                    "needs agy {major}.{minor}.{patch} or newer",
                    major,
                    minor,
                    patch
                ),
            );
            Some(Outcome::Clear(failure.unavailable()))
        }
        None => {
            let failure = Failure::new(
                FailureKind::UsageUnavailable,
                mark("the agy version could not be read"),
            );
            Some(Outcome::Keep(failure.unavailable()))
        }
    }
}

/// Reads Antigravity's quota from the `agy` on this machine.
pub async fn fetch(executor: BackgroundExecutor) -> Outcome {
    read(&Programs::default(), util::paths::home_dir(), executor).await
}

pub(crate) async fn read(
    programs: &Programs,
    home: &Path,
    executor: BackgroundExecutor,
) -> Outcome {
    // Before `agy` runs, which may renew them.
    let whose = executor
        .spawn({
            let home = home.to_path_buf();
            async move { account(&home) }
        })
        .await;
    let outcome = ask(programs, home, executor).await;
    match whose {
        Some(whose) => outcome.of_account(whose),
        None => outcome,
    }
}

async fn ask(programs: &Programs, home: &Path, executor: BackgroundExecutor) -> Outcome {
    let found = executor
        .spawn({
            let programs = programs.clone();
            async move { programs.find("agy") }
        })
        .await;
    let Some(agy) = found else {
        return Outcome::Absent;
    };
    let credentials = credentials(home, programs, &executor).await;
    match credentials {
        Credentials::Missing => return Outcome::Absent,
        Credentials::Unknown if cfg!(target_os = "macos") => {
            let failure = Failure::new(
                FailureKind::KeychainUnavailable,
                mark("the keychain could not be checked"),
            );
            return Outcome::Keep(failure.unavailable());
        }
        _ => {}
    }

    let call = |args: &[&'static str], deadline| {
        let call = Call {
            program: agy.clone(),
            args: args.iter().copied().map(Into::into).collect(),
            // The updater must not run, or replace the binary, during a read.
            env: vec![("AGY_CLI_DISABLE_AUTO_UPDATE", "true".into())],
            deadline,
            limit: crate::usage_cli::REPLY_LIMIT,
        };
        programs.run(&executor, call)
    };

    let version = call(&["--version"], VERSION_TIMEOUT)
        .await
        .ok()
        .filter(|ran| ran.code == Some(0))
        .and_then(|ran| {
            parse_version(&String::from_utf8_lossy(&ran.stdout))
                .or_else(|| parse_version(&String::from_utf8_lossy(&ran.stderr)))
        });
    if let Some(outcome) = version_outcome(version) {
        return outcome;
    }

    let ran = match call(&["usage", "--output-format", "json"], USAGE_TIMEOUT).await {
        Ok(ran) => ran,
        Err(NotRun::TooLarge) => {
            return Outcome::Keep(Failure::new(FailureKind::Parse, UNREAD));
        }
        Err(NotRun::Failed | NotRun::TimedOut) => {
            return Outcome::Keep(Failure::new(FailureKind::UsageUnavailable, TIMED_OUT));
        }
    };
    let stdout = String::from_utf8_lossy(&ran.stdout);
    match parse_usage(&stdout) {
        Some(windows) => reading_outcome(windows),
        None => failure_outcome(
            classify_failure(&stdout, &String::from_utf8_lossy(&ran.stderr)),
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

    /// Orca's gate calls these `unavailable`, and a timeout or an unverified
    /// sign-in a failed attempt.
    #[test]
    fn what_no_later_read_would_change_is_settled() {
        assert_eq!(version_outcome(Some(MIN_USAGE_VERSION)), None);
        for version in [Some((1, 0, 0)), None] {
            let outcome = version_outcome(version).expect("not to be asked");
            assert!(outcome.is_unavailable(), "{version:?}");
        }
        assert!(reading_outcome(Vec::new()).is_unavailable());
        let failed =
            |stderr: &str| failure_outcome(classify_failure("", stderr), Credentials::Present);
        assert!(failed(NO_QUOTA_PHRASE).is_unavailable());
        assert!(!failed(AMBIGUOUS_SIGN_IN_PHRASE).is_unavailable());
        assert!(!failed("something else went wrong").is_unavailable());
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
                short_of_full: false,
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
        assert_eq!(
            reading_outcome(Vec::new()).cleared(),
            Some(FailureKind::UsageUnavailable)
        );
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
        assert_eq!(signed_out, ReadFailure::SignedOut);
        assert_eq!(
            failure_outcome(signed_out.clone(), Credentials::Unknown),
            Outcome::Absent,
            "signed out with nothing on file: not set up here"
        );
        assert_eq!(
            failure_outcome(signed_out, Credentials::Present).cleared(),
            Some(FailureKind::MissingCredentials)
        );
        assert_eq!(
            classify_failure(
                r#"AGY_ERROR: {"status":"UNAUTHENTICATED","error_code":401}"#,
                ""
            ),
            ReadFailure::SignedOut
        );
    }

    #[test]
    fn a_proxy_asking_for_credentials_is_a_network_failure() {
        for output in [
            "Get https://example.invalid: Proxy Authentication Required",
            "proxy refused the connection: 407",
        ] {
            let ReadFailure::Other(outcome) = classify_failure("", output) else {
                panic!("not a sign-out: {output}");
            };
            assert_eq!(outcome.kept(), Some(FailureKind::Network), "{output}");
        }
        assert_eq!(
            match classify_failure("", "read 407 bytes") {
                ReadFailure::Other(outcome) => outcome.kept(),
                ReadFailure::SignedOut => None,
            },
            Some(FailureKind::Parse),
            "a number alone names no proxy"
        );
    }

    #[test]
    fn other_failures_say_what_happened_without_echoing_agy() {
        let other = |stdout: &str, stderr: &str| match classify_failure(stdout, stderr) {
            ReadFailure::Other(outcome) => outcome,
            ReadFailure::SignedOut => panic!("not a sign-out: {stdout}{stderr}"),
        };
        let structured = |payload: &str| other(&format!("AGY_ERROR: {payload}"), "");
        assert_eq!(
            structured(r#"{"status":"RESOURCE_EXHAUSTED","error_code":429}"#).kept(),
            Some(FailureKind::RateLimited)
        );
        assert_eq!(
            structured(r#"{"status":"PERMISSION_DENIED","error_code":403}"#).kept(),
            Some(FailureKind::NoSubscription)
        );
        assert_eq!(
            structured(r#"{"error_code":503}"#).kept(),
            Some(FailureKind::Server)
        );
        assert_eq!(
            other("", "Please sign in to view account usage.").kept(),
            Some(FailureKind::UsageUnavailable),
            "ambiguous: a revoked token or a transient refresh error"
        );
        assert_eq!(
            other("", "No quota summary is available for this account.").cleared(),
            Some(FailureKind::UsageUnavailable)
        );
        let Outcome::Keep(unread) = other("", "someone@example.com ya29.secret-looking-token")
        else {
            panic!("output that says nothing known keeps the numbers");
        };
        assert_eq!(unread.kind, FailureKind::Parse);
        assert!(!unread.message.contains("ya29") && !unread.message.contains('@'));
    }
}
