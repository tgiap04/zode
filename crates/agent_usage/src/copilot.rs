//! GitHub Copilot's quota, as the account the Copilot CLI is signed into sees it.
//!
//! No token is read here. The Copilot CLI keeps its GitHub token in the OS
//! keychain, and the one place that serves the quota, `/copilot_internal/user`,
//! is asked through `gh api` -- so `gh` holds its own credential and this crate
//! only ever sees the answer. The CLI's `config.json` names which login it uses
//! (non-secret), and its `copilot-user-cache.json` holds a recent copy of the
//! same answer, used when `gh` cannot be asked or is signed into another
//! account.
//!
//! Ported from Orca's `rate-limits/providers/copilot` (MIT).

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use gpui::BackgroundExecutor;
use serde::Deserialize;
use util::command::{Stdio, new_command};

use crate::{Outcome, UsageWindow, WindowKind};

const GH_TIMEOUT: Duration = Duration::from_secs(8);

/// A cached answer older than this is not shown as live, even when its billing
/// period has not ended.
const MAX_CACHE_AGE_DAYS: i64 = 7;

const PREMIUM_REQUESTS: WindowKind = WindowKind::Named {
    tag: "pr",
    name: "Premium requests",
};
const CHAT: WindowKind = WindowKind::Named {
    tag: "chat",
    name: "Chat",
};
const COMPLETIONS: WindowKind = WindowKind::Named {
    tag: "code",
    name: "Completions",
};

/// Which account the Copilot CLI is signed into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    pub login: String,
    /// `github.com`, or a GitHub Enterprise host.
    pub host: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct UserResponse {
    pub login: Option<String>,
    endpoints: Option<Endpoints>,
    quota_reset_date_utc: Option<String>,
    quota_reset_date: Option<String>,
    quota_snapshots: Option<Snapshots>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct Endpoints {
    api: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct Snapshots {
    premium_interactions: Option<Snapshot>,
    chat: Option<Snapshot>,
    completions: Option<Snapshot>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct Snapshot {
    entitlement: Option<f64>,
    remaining: Option<f64>,
    percent_remaining: Option<f64>,
    unlimited: Option<bool>,
    has_quota: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    last_logged_in_user: Option<ConfigUser>,
    logged_in_users: Option<Vec<ConfigUser>>,
    #[serde(rename = "logged_in_users")]
    logged_in_users_snake: Option<Vec<ConfigUser>>,
}

#[derive(Deserialize)]
struct ConfigUser {
    login: Option<String>,
    host: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheFile {
    copilot_user_cache: std::collections::BTreeMap<String, CacheEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheEntry {
    retrieved_at: Option<String>,
    response: UserResponse,
}

/// What `gh api /copilot_internal/user` said.
#[derive(Clone, Debug, PartialEq)]
pub enum GhRead {
    Answered(UserResponse),
    /// `gh` is not installed or not signed in for the host.
    Unusable,
    RateLimited,
    Failed,
}

/// The bare, lower-cased host of a GitHub URL or host name.
pub fn normalize_host(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split(':').next().unwrap_or_default().to_lowercase();
    if host.is_empty() {
        "github.com".into()
    } else {
        host
    }
}

/// Where the Copilot CLI keeps `config.json`.
pub fn config_paths(home: &Path, var: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    if let Some(copilot_home) = absolute_var(&var, "COPILOT_HOME") {
        return vec![copilot_home.join("config.json")];
    }
    let mut paths = vec![home.join(".copilot").join("config.json")];
    if cfg!(target_os = "linux")
        && let Some(config_home) = absolute_var(&var, "XDG_CONFIG_HOME")
    {
        paths.push(config_home.join("copilot").join("config.json"));
    }
    paths
}

/// Where the Copilot CLI keeps its cached `/copilot_internal/user` answers.
pub fn cache_paths(home: &Path, var: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    const FILE: &str = "copilot-user-cache.json";
    let mut paths = Vec::new();
    if let Some(copilot_home) = absolute_var(&var, "COPILOT_HOME") {
        paths.push(copilot_home.join(FILE));
    }
    if cfg!(target_os = "macos") {
        paths.push(home.join("Library/Caches/copilot").join(FILE));
    } else if cfg!(target_os = "windows") {
        let local = var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        paths.push(local.join("copilot").join(FILE));
    } else {
        let cache_root =
            absolute_var(&var, "XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        paths.push(cache_root.join("copilot").join(FILE));
    }
    paths
}

fn absolute_var(var: &impl Fn(&str) -> Option<String>, name: &str) -> Option<PathBuf> {
    var(name)
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute())
}

/// The login named by a `config.json`, which may carry comments and trailing
/// commas.
pub fn parse_login(config: &str) -> Option<Login> {
    let config: Config = serde_json_lenient::from_str(config).ok()?;
    let user = config
        .last_logged_in_user
        .into_iter()
        .chain(config.logged_in_users.into_iter().flatten())
        .chain(config.logged_in_users_snake.into_iter().flatten())
        .find(|user| {
            user.login
                .as_deref()
                .is_some_and(|login| !login.trim().is_empty())
        })?;
    Some(Login {
        login: user.login?.trim().to_string(),
        host: normalize_host(user.host.as_deref()),
    })
}

/// The newest cached answer that belongs to `login` on `host`, is under a
/// week old and is still inside its billing period.
///
/// With no login to match against, a cache holding more than one account is
/// refused rather than guessed from.
pub fn pick_cached(
    cache: &str,
    login: Option<&str>,
    host: Option<&str>,
    now: DateTime<Utc>,
) -> Option<UserResponse> {
    let cache: CacheFile = serde_json_lenient::from_str(cache).ok()?;
    let login = login.map(|login| login.trim().to_lowercase());
    let mut seen_logins = std::collections::BTreeSet::new();
    let mut newest: Option<(DateTime<Utc>, UserResponse)> = None;
    for entry in cache.copilot_user_cache.into_values() {
        let Some(entry_login) = entry
            .response
            .login
            .as_deref()
            .map(|login| login.trim().to_lowercase())
            .filter(|login| !login.is_empty())
        else {
            continue;
        };
        if login.as_ref().is_some_and(|login| *login != entry_login) {
            continue;
        }
        if host.is_some_and(|host| !entry_matches_host(&entry.response, host)) {
            continue;
        }
        seen_logins.insert(entry_login);
        let Some(retrieved_at) = entry
            .retrieved_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc))
        else {
            continue;
        };
        if now - retrieved_at > chrono::Duration::days(MAX_CACHE_AGE_DAYS) {
            continue;
        }
        if reset_at(&entry.response).is_some_and(|reset| reset <= now) {
            continue;
        }
        if newest
            .as_ref()
            .is_none_or(|(newest_at, _)| retrieved_at >= *newest_at)
        {
            newest = Some((retrieved_at, entry.response));
        }
    }
    if login.is_none() && seen_logins.len() > 1 {
        return None;
    }
    newest.map(|(_, response)| response)
}

fn entry_matches_host(response: &UserResponse, host: &str) -> bool {
    let Some(api) = response
        .endpoints
        .as_ref()
        .and_then(|endpoints| endpoints.api.as_deref())
        .filter(|api| !api.trim().is_empty())
    else {
        return true;
    };
    let api_host = normalize_host(Some(api));
    let matches = |domain: &str| api_host == domain || api_host.ends_with(&format!(".{domain}"));
    if host == "github.com" {
        matches("githubcopilot.com") || matches("github.com")
    } else {
        matches(host)
    }
}

fn reset_at(response: &UserResponse) -> Option<DateTime<Utc>> {
    let raw = response
        .quota_reset_date_utc
        .as_deref()
        .or(response.quota_reset_date.as_deref())?
        .trim();
    DateTime::parse_from_rfc3339(raw)
        .map(|at| at.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|at| at.and_utc())
        })
}

fn used_percent(snapshot: &Snapshot) -> Option<f64> {
    // A zero entitlement is a plan with no allowance at all (premium requests on
    // Free): "0% remaining" there is not "100% used".
    if snapshot.entitlement == Some(0.0) {
        return None;
    }
    if let Some(remaining) = snapshot.percent_remaining.filter(|value| value.is_finite()) {
        return Some(100.0 - remaining);
    }
    match (snapshot.entitlement, snapshot.remaining) {
        (Some(entitlement), Some(remaining)) if entitlement > 0.0 && remaining.is_finite() => {
            Some((entitlement - remaining) / entitlement * 100.0)
        }
        _ => None,
    }
}

fn window(
    kind: WindowKind,
    snapshot: Option<&Snapshot>,
    resets_at: Option<DateTime<Utc>>,
) -> Option<UsageWindow> {
    let snapshot = snapshot?;
    let used = if snapshot.unlimited == Some(true) {
        // An unlimited seat whose organisation budget ran out says so only
        // through `has_quota`; `percent_remaining` stays at 100. Any other
        // unlimited quota has nothing to run out of, and a bar that sits at
        // 0% for ever is noise on a status bar.
        (snapshot.has_quota == Some(false)).then_some(100.0)?
    } else {
        used_percent(snapshot)?
    };
    Some(UsageWindow {
        percent: used.round().clamp(0.0, 100.0) as u8,
        resets_at,
        label: None,
        kind,
    })
}

/// The windows in an answer: premium requests first, as the one that runs out.
pub fn windows_from(response: &UserResponse) -> Vec<UsageWindow> {
    let resets_at = reset_at(response);
    let snapshots = response.quota_snapshots.clone().unwrap_or_default();
    [
        window(
            PREMIUM_REQUESTS,
            snapshots.premium_interactions.as_ref(),
            resets_at,
        ),
        window(CHAT, snapshots.chat.as_ref(), resets_at),
        window(COMPLETIONS, snapshots.completions.as_ref(), resets_at),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn answer(response: &UserResponse) -> Outcome {
    let windows = windows_from(response);
    if windows.is_empty() {
        Outcome::Clear("this plan reports no quota windows".into())
    } else {
        Outcome::Windows(windows)
    }
}

/// What to show for the account the Copilot CLI uses, given what `gh` said and
/// the CLI's own cached answer.
///
/// `gh` may be signed into a different GitHub account than the Copilot CLI, and
/// showing that other account's quota would be showing the wrong numbers.
pub fn decide(expected_login: &str, gh: GhRead, cached: Option<&UserResponse>) -> Outcome {
    match gh {
        GhRead::Answered(response)
            if response
                .login
                .as_deref()
                .is_some_and(|login| login.eq_ignore_ascii_case(expected_login)) =>
        {
            answer(&response)
        }
        GhRead::Answered(_) => match cached {
            Some(cached) => answer(cached),
            None => Outcome::Clear("gh is signed into another account".into()),
        },
        GhRead::Unusable => match cached {
            Some(cached) => answer(cached),
            None => Outcome::Clear("sign gh into the Copilot account".into()),
        },
        GhRead::RateLimited => match cached {
            Some(cached) => answer(cached),
            None => Outcome::Keep("asked too often".into()),
        },
        GhRead::Failed => match cached {
            Some(cached) => answer(cached),
            None => Outcome::Keep("the usage could not be read".into()),
        },
    }
}

/// How a failed `gh api` call reads, from its error text. The text itself is
/// never shown.
pub fn classify_gh_failure(stderr: &str) -> GhRead {
    let lower = stderr.to_lowercase();
    if lower.contains("401") || lower.contains("not logged") || lower.contains("auth login") {
        GhRead::Unusable
    } else if lower.contains("429") || lower.contains("rate limit") {
        GhRead::RateLimited
    } else {
        GhRead::Failed
    }
}

/// Reads Copilot's quota for the account its CLI is signed into on this machine.
pub async fn fetch(executor: BackgroundExecutor) -> Outcome {
    let (login, cached) = executor
        .spawn(async {
            let home = util::paths::home_dir();
            let var = |name: &str| std::env::var(name).ok();
            let login = config_paths(home, var)
                .iter()
                .filter_map(|path| std::fs::read_to_string(path).ok())
                .find_map(|config| parse_login(&config));
            let host = login.as_ref().map(|login| login.host.clone());
            let now = Utc::now();
            let cached = cache_paths(home, var)
                .iter()
                .filter_map(|path| std::fs::read_to_string(path).ok())
                .find_map(|cache| {
                    pick_cached(
                        &cache,
                        login.as_ref().map(|login| login.login.as_str()),
                        host.as_deref(),
                        now,
                    )
                });
            (login, cached)
        })
        .await;

    // Never guessed from whichever account `gh` happens to hold when the
    // Copilot CLI names none.
    let Some(expected_login) = login
        .as_ref()
        .map(|login| login.login.clone())
        .or_else(|| cached.as_ref().and_then(|cached| cached.login.clone()))
    else {
        return Outcome::Absent;
    };
    let host = normalize_host(login.as_ref().map(|login| login.host.as_str()));
    let gh = read_through_gh(&executor, &host).await;
    decide(&expected_login, gh, cached.as_ref())
}

async fn read_through_gh(executor: &BackgroundExecutor, host: &str) -> GhRead {
    let Some(gh) = executor.spawn(async { which::which("gh").ok() }).await else {
        return GhRead::Unusable;
    };
    let mut command = new_command(gh);
    // `--hostname` always, so an ambient GH_HOST cannot point the read at
    // another GitHub.
    command
        .args(["api", "/copilot_internal/user", "--hostname", host])
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = async { Some(command.output().await) };
    let timeout = async {
        executor.timer(GH_TIMEOUT).await;
        None
    };
    match smol::future::or(output, timeout).await {
        Some(Ok(output)) if output.status.success() => {
            match serde_json::from_slice::<UserResponse>(&output.stdout) {
                Ok(response) => GhRead::Answered(response),
                Err(_) => GhRead::Failed,
            }
        }
        Some(Ok(output)) => classify_gh_failure(&String::from_utf8_lossy(&output.stderr)),
        Some(Err(error)) => {
            log::debug!("copilot usage: gh could not be started: {error}");
            GhRead::Unusable
        }
        None => GhRead::Failed,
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

    fn response(json: &str) -> UserResponse {
        serde_json::from_str(json).unwrap()
    }

    fn percents(response: &UserResponse) -> Vec<(&'static str, u8)> {
        windows_from(response)
            .iter()
            .map(|window| match window.kind {
                WindowKind::Named { tag, .. } => (tag, window.percent),
                _ => ("?", window.percent),
            })
            .collect()
    }

    #[test]
    fn the_login_comes_from_a_jsonc_config_and_its_host_is_normalised() {
        let config = r#"// Copilot CLI configuration
            {
              "lastLoggedInUser": {
                "host": "https://ghe.example.com",
                "login": "WorkUser",
              },
            }"#;
        assert_eq!(
            parse_login(config),
            Some(Login {
                login: "WorkUser".into(),
                host: "ghe.example.com".into()
            })
        );
        assert_eq!(
            parse_login(r#"{"loggedInUsers":[{"host":"https://github.com","login":"CamelUser"}]}"#),
            Some(Login {
                login: "CamelUser".into(),
                host: "github.com".into()
            })
        );
        assert_eq!(parse_login(r#"{"trustedFolders": []}"#), None, "signed out");
        assert_eq!(normalize_host(None), "github.com");
        assert_eq!(
            normalize_host(Some("GHE.example.com:8443/path")),
            "ghe.example.com"
        );
    }

    #[test]
    fn copilot_home_replaces_the_default_config_path() {
        // Absolute on every platform: a bare `/custom` has no drive on Windows.
        let copilot_home = std::env::temp_dir().join("custom-copilot");
        let home = Path::new("/home/someone");
        let var = |name: &str| {
            (name == "COPILOT_HOME").then(|| copilot_home.to_string_lossy().into_owned())
        };
        assert_eq!(
            config_paths(home, var),
            vec![copilot_home.join("config.json")]
        );
        assert_eq!(
            config_paths(home, |_| None),
            vec![home.join(".copilot").join("config.json")]
        );
        assert_eq!(
            cache_paths(home, var).first(),
            Some(&copilot_home.join("copilot-user-cache.json"))
        );
        assert_eq!(
            config_paths(home, |_| Some("relative/copilot".to_string())),
            vec![home.join(".copilot").join("config.json")],
            "a relative COPILOT_HOME is ignored"
        );
    }

    const CACHE: &str = r#"// Disposable cache for Copilot user responses
    {
      "copilotUserCache": {
        "staleWork": {
          "retrievedAt": "2026-11-01T00:00:00.000Z",
          "response": {
            "login": "workuser",
            "endpoints": { "api": "https://api.ghe.example.com" },
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 50 } }
          }
        },
        "expiredPeriod": {
          "retrievedAt": "2026-12-03T14:00:00.000Z",
          "response": {
            "login": "workuser",
            "endpoints": { "api": "https://api.ghe.example.com" },
            "quota_reset_date_utc": "2026-12-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 0 } }
          }
        },
        "wrongHostSameLogin": {
          "retrievedAt": "2026-12-03T14:30:00.000Z",
          "response": {
            "login": "workuser",
            "endpoints": { "api": "https://api.individual.githubcopilot.com" },
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 95 } }
          }
        },
        "freshWork": {
          "retrievedAt": "2026-12-03T12:00:00.000Z",
          "response": {
            "login": "workuser",
            "endpoints": { "api": "https://api.ghe.example.com" },
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 7 } }
          }
        },
        "personalNewer": {
          "retrievedAt": "2026-12-03T13:00:00.000Z",
          "response": {
            "login": "personaluser",
            "endpoints": { "api": "https://api.individual.githubcopilot.com" },
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 99 } }
          }
        }
      }
    }"#;

    #[test]
    fn the_cache_is_filtered_by_login_host_age_and_billing_period() {
        let now = at("2026-12-03T15:00:00Z");
        let matched = pick_cached(CACHE, Some("WorkUser"), Some("ghe.example.com"), now)
            .expect("the fresh work entry");
        assert_eq!(percents(&matched), vec![("pr", 93)]);

        assert_eq!(
            pick_cached(
                CACHE,
                Some("WorkUser"),
                Some("ghe.example.com"),
                at("2026-12-15T00:00:00Z")
            ),
            None,
            "older than a week is not live"
        );
        assert_eq!(
            pick_cached(CACHE, None, None, now),
            None,
            "two accounts and no login to choose between them"
        );
        let personal = pick_cached(CACHE, Some("personaluser"), Some("github.com"), now)
            .expect("the github.com entry");
        assert_eq!(percents(&personal), vec![("pr", 1)]);
    }

    #[test]
    fn premium_chat_and_completions_map_to_named_windows_on_one_reset() {
        let reading = response(
            r#"{
              "login": "nwparker",
              "copilot_plan": "individual_max",
              "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
              "quota_snapshots": {
                "premium_interactions": { "entitlement": 20000, "remaining": 19959, "percent_remaining": 99.7, "unlimited": false },
                "chat": { "entitlement": 300, "remaining": 150 },
                "completions": { "percent_remaining": 75 }
              }
            }"#,
        );
        assert_eq!(
            percents(&reading),
            vec![("pr", 0), ("chat", 50), ("code", 25)]
        );
        let windows = windows_from(&reading);
        assert!(
            windows
                .iter()
                .all(|window| window.resets_at == Some(at("2027-01-01T00:00:00Z")))
        );
    }

    #[test]
    fn a_quota_with_no_allowance_is_left_out_rather_than_shown_full() {
        let free = response(
            r#"{
              "login": "freeuser",
              "quota_reset_date": "2027-01-01",
              "quota_snapshots": {
                "premium_interactions": { "entitlement": 0, "remaining": 0, "has_quota": false, "percent_remaining": 0 },
                "chat": { "entitlement": 200, "remaining": 200 },
                "completions": { "entitlement": 2000, "remaining": 2000 }
              }
            }"#,
        );
        assert_eq!(percents(&free), vec![("chat", 0), ("code", 0)]);
        assert_eq!(
            windows_from(&free)[0].resets_at,
            Some(at("2027-01-01T00:00:00Z")),
            "a bare date is midnight UTC"
        );
    }

    #[test]
    fn an_exhausted_quota_reads_full() {
        let pro = response(
            r#"{"login":"prouser","quota_snapshots":{
                "premium_interactions": { "entitlement": 300, "remaining": 0, "percent_remaining": 0 }}}"#,
        );
        assert_eq!(percents(&pro), vec![("pr", 100)]);
    }

    /// An unlimited seat whose organisation budget ran out reads 100%; an
    /// unlimited quota with budget left has nothing to show.
    #[test]
    fn an_unlimited_seat_is_full_only_when_its_budget_ran_out() {
        let blocked = r#"{ "unlimited": true, "has_quota": false, "percent_remaining": 100, "entitlement": 0 }"#;
        let open = r#"{ "unlimited": true, "has_quota": true, "percent_remaining": 100, "entitlement": 0 }"#;
        let business = response(&format!(
            r#"{{"login":"bizuser","quota_snapshots":{{"premium_interactions":{blocked},"chat":{open},"completions":{open}}}}}"#
        ));
        assert_eq!(percents(&business), vec![("pr", 100)]);
    }

    #[test]
    fn a_token_billed_seat_reports_no_quota_windows() {
        let token_billed = r#"{ "entitlement": 0, "remaining": 0, "percent_remaining": 100 }"#;
        let business = response(&format!(
            r#"{{"login":"bizuser","quota_snapshots":{{"premium_interactions":{token_billed},"chat":{token_billed}}}}}"#
        ));
        assert_eq!(
            decide("bizuser", GhRead::Answered(business), None),
            Outcome::Clear("this plan reports no quota windows".into())
        );
    }

    /// `gh` signed into another account must never lend that account's quota.
    #[test]
    fn another_account_s_quota_is_never_shown() {
        let personal = response(
            r#"{"login":"personal-user","quota_snapshots":{"premium_interactions":{"percent_remaining":99}}}"#,
        );
        let work = response(
            r#"{"login":"work-user","quota_snapshots":{"premium_interactions":{"percent_remaining":7}}}"#,
        );
        match decide("work-user", GhRead::Answered(personal.clone()), Some(&work)) {
            Outcome::Windows(windows) => assert_eq!(windows[0].percent, 93),
            other => panic!("the Copilot CLI's own cached answer, not {other:?}"),
        }
        assert_eq!(
            decide("work-user", GhRead::Answered(personal), None),
            Outcome::Clear("gh is signed into another account".into())
        );
        match decide("Work-User", GhRead::Answered(work), None) {
            Outcome::Windows(windows) => assert_eq!(windows[0].percent, 93),
            other => panic!("logins compare without case, not {other:?}"),
        }
    }

    #[test]
    fn a_gh_failure_falls_back_to_the_cache_and_otherwise_says_why() {
        let work = response(
            r#"{"login":"work-user","quota_snapshots":{"premium_interactions":{"percent_remaining":40}}}"#,
        );
        assert!(matches!(
            decide("work-user", GhRead::Failed, Some(&work)),
            Outcome::Windows(_)
        ));
        assert_eq!(
            decide("work-user", GhRead::Failed, None),
            Outcome::Keep("the usage could not be read".into()),
            "an HTTP error keeps what is on screen"
        );
        assert_eq!(
            decide("work-user", GhRead::RateLimited, None),
            Outcome::Keep("asked too often".into())
        );
        assert_eq!(
            decide("work-user", GhRead::Unusable, None),
            Outcome::Clear("sign gh into the Copilot account".into())
        );
    }

    #[test]
    fn gh_error_text_is_classified_and_never_echoed() {
        assert_eq!(
            classify_gh_failure(
                "HTTP 401: Bad credentials (https://api.github.com/copilot_internal/user)"
            ),
            GhRead::Unusable
        );
        assert_eq!(
            classify_gh_failure("To get started with GitHub CLI, please run:  gh auth login"),
            GhRead::Unusable
        );
        assert_eq!(
            classify_gh_failure("HTTP 429: rate limit exceeded"),
            GhRead::RateLimited
        );
        assert_eq!(classify_gh_failure("HTTP 502: Bad Gateway"), GhRead::Failed);
    }
}
