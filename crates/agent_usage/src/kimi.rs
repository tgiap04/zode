//! Kimi Code's quota, asked with the token the Kimi CLI keeps. The CLI alone
//! renews it: its file is read and never written.

use i18n::{Message, mark, tr_message};
use std::{io::ErrorKind, path::Path, path::PathBuf, time::Duration};

use chrono::Utc;
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, Reading, kimi_config, kimi_reply, retry_after,
    usage_account_key::{account_by, subject_of},
    usage_agents::Reach,
    usage_http::{self, NoReply},
    usage_machine::{Handed, Machine},
    zcode_credentials::read_capped,
};

const DEADLINE: Duration = Duration::from_secs(10);
const BODY_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: usize = 1024 * 1024;
/// How long a token must have left to be sent.
const SKEW_SECONDS: f64 = 5.0;
const LAPSED: &str =
    mark("Kimi session expired — run kimi on the computer running Zode, then retry usage.");

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move {
        let programs = &handed.machine.programs;
        if programs
            .find("kimi")
            .or_else(|| programs.find("kimi-code"))
            .is_none()
        {
            return Outcome::Absent;
        }
        match read(&reach, &handed.machine).await {
            Ok(outcome) => outcome,
            Err(failure) => Outcome::Keep(failure),
        }
    }
    .boxed()
}

pub(crate) fn is_fresh(expires_at: Option<f64>, now: i64) -> bool {
    expires_at.is_some_and(|expires_at| expires_at - now as f64 > SKEW_SECONDS)
}

fn home(machine: &Machine) -> PathBuf {
    machine
        .variable("KIMI_CODE_HOME")
        .map(|home| PathBuf::from(home.trim()))
        // A relative one would name a folder of whatever Zode was started in.
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| Path::join(&machine.home, ".kimi-code"))
}

fn unknown(message: impl Into<Message>) -> Failure {
    Failure::new(FailureKind::Unknown, message)
}

fn invalid_file() -> Failure {
    Failure::new(FailureKind::Parse, mark("Kimi credentials file is invalid")).of_unread_sign_in()
}

async fn read(reach: &Reach, machine: &Machine) -> Result<Outcome, Failure> {
    let home = home(machine);
    // A config that cannot be read leaves the CLI's own addresses.
    let toml = read_capped(&home.join("config.toml"), FILE_LIMIT).unwrap_or_default();
    let config = kimi_config::resolve(std::str::from_utf8(&toml).unwrap_or_default(), |name| {
        machine.variable(name).map(|value| value.to_string())
    });

    let path = home
        .join("credentials")
        .join(format!("{}.json", config.token_name));
    let content = match read_capped(&path, FILE_LIMIT) {
        Ok(content) => content,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Outcome::Absent);
        }
        Err(_) => return Err(unknown(mark("Unable to read Kimi credentials")).of_unread_sign_in()),
    };
    let credentials: Value = serde_json::from_slice(&content).map_err(|_| invalid_file())?;
    if !credentials.is_object() {
        return Err(invalid_file());
    }
    let token = credentials
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| unknown(mark("Kimi credentials file is missing an access token")))?;
    let account = {
        let text = |name: &str| credentials.get(name).and_then(Value::as_str);
        let subject = subject_of(token);
        account_by(
            &config.token_name,
            [subject.as_deref(), text("refresh_token"), Some(token)],
        )
    };
    let expires_at = credentials.get("expires_at").and_then(Value::as_f64);
    if !is_fresh(expires_at, Utc::now().timestamp()) {
        return Err(Failure::new(FailureKind::DelegatedRefresh, LAPSED).of_account(account));
    }
    if !config.usage_url.starts_with("https://") {
        return Err(unknown(mark("Kimi base URL must use HTTPS")).of_account(account));
    }
    usage(reach, &config.usage_url, token)
        .await
        .map(|outcome| outcome.of_account(account))
        .map_err(|failure| failure.of_account(account))
}

async fn usage(reach: &Reach, url: &str, token: &str) -> Result<Outcome, Failure> {
    let unsent = || Failure::new(FailureKind::Network, mark("Kimi usage request failed"));
    let unparsed = || {
        Failure::new(
            FailureKind::Parse,
            mark("Kimi usage response could not be parsed"),
        )
    };
    let bearer = Zeroizing::new(format!("Bearer {token}"));
    let headers = vec![
        (
            HeaderName::from_static("authorization"),
            usage_http::secret_header(&bearer).ok_or_else(unsent)?,
        ),
        (
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        ),
    ];
    let reply = usage_http::get(
        &reach.http_client,
        &reach.executor,
        url,
        headers,
        BODY_LIMIT,
        DEADLINE,
    )
    .await
    .map_err(|no_reply| match no_reply {
        NoReply::TimedOut => {
            Failure::new(FailureKind::Network, mark("Kimi usage request timed out"))
        }
        NoReply::Unreachable => unsent(),
        NoReply::TooLarge => unparsed(),
    })?;
    let status = reply.status.as_u16();
    match status {
        200..=299 => {}
        401 | 403 => {
            return Err(unknown(tr_message!(
                "Kimi usage request unauthorized (HTTP {status})",
                status
            )));
        }
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            return Err(Failure::new(
                FailureKind::RateLimited,
                tr_message!("Kimi usage request failed (HTTP {status})", status),
            )
            .retry_after(wait, now));
        }
        _ => {
            return Err(unknown(tr_message!(
                "Kimi usage request failed (HTTP {status})",
                status
            )));
        }
    }
    let data: Value = serde_json::from_slice(&reply.body).map_err(|_| unparsed())?;
    let windows = kimi_reply::windows(&data);
    if windows.is_empty() {
        return Err(unknown(mark(
            "Kimi usage response did not include quota windows",
        )));
    }
    Ok(Outcome::Windows(Reading::from(windows)))
}

#[cfg(test)]
#[path = "kimi_tests.rs"]
mod tests;
