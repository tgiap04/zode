//! MiniMax's Coding Plan quota, asked with the user's API key or the session
//! cookie of its console. Ported from Orca's `minimax-fetcher.ts` and
//! `minimax-request-context.ts` (MIT).

use i18n::mark;
use std::time::Duration;

use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use settings::MiniMaxEndpoint;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, Reading, UsageWindow,
    minimax_cookie::Cookie,
    minimax_reply::{self, Sent},
    usage_account_key::account_key,
    usage_agents::Reach,
    usage_http::{self, NoReply, Reply},
    usage_machine::Handed,
    usage_secrets::{API_KEY, COOKIE},
};

pub(crate) const SECRETS: &[&str] = &[API_KEY, COOKIE];

const OVERSEAS_URL: &str = "https://platform.minimax.io/v1/api/openplatform/coding_plan/remains";
const CHINA_URL: &str = "https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains";
/// China's newer console, which takes a cookie and no key.
const CHINA_PLAN_URL: &str = "https://www.minimax.cn/backend/account/token_plan/remains_percent";
const KEY_DEADLINE: Duration = Duration::from_secs(10);
/// For all the addresses a cookie is tried at.
const COOKIE_DEADLINE: Duration = Duration::from_secs(15);
/// The most one of them takes while another is still to be tried.
const FIRST_DEADLINE: Duration = Duration::from_millis(7_500);
const MAX_BODY: usize = 256 * 1024;
/// MiniMax turns away what does not look like a browser.
const BROWSER: &str = if cfg!(windows) {
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:152.0) Gecko/20100101 Firefox/152.0"
} else if cfg!(target_os = "macos") {
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:152.0) Gecko/20100101 Firefox/152.0"
} else {
    "Mozilla/5.0 (X11; Linux x86_64; rv:152.0) Gecko/20100101 Firefox/152.0"
};

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move { read(&reach, &handed).await }.boxed()
}

async fn read(reach: &Reach, handed: &Handed) -> Outcome {
    let options = &handed.options.minimax;
    let answered = |answered: Result<Vec<UsageWindow>, Failure>, secret: &str| {
        let outcome = match answered {
            Ok(windows) => Outcome::Windows(Reading::from(windows)),
            Err(failure) => Outcome::Keep(failure),
        };
        // Another site, or another group of a cookie, has numbers of its own.
        let site = match options.endpoint {
            MiniMaxEndpoint::Overseas => "overseas",
            MiniMaxEndpoint::Cn => "cn",
        };
        outcome.of_account(account_key(&[secret, site, options.group_id.trim()]))
    };
    match handed.secret(API_KEY, mark("MiniMax API key")) {
        Ok(Some(key)) => return answered(with_key(reach, handed, &key).await, &key),
        Ok(None) => {}
        // What was read before may be of another secret.
        Err(failure) => return Outcome::Clear(failure),
    }
    match handed.secret(COOKIE, mark("MiniMax session cookie")) {
        Ok(Some(cookie)) => answered(
            with_cookie(reach, handed, &Cookie::parse(&cookie)).await,
            &cookie,
        ),
        Ok(None) => Outcome::Absent,
        Err(failure) => Outcome::Clear(failure),
    }
}

async fn with_key(reach: &Reach, handed: &Handed, key: &str) -> Result<Vec<UsageWindow>, Failure> {
    let url = match handed.options.minimax.endpoint {
        MiniMaxEndpoint::Overseas => OVERSEAS_URL,
        MiniMaxEndpoint::Cn => CHINA_URL,
    };
    let bearer = Zeroizing::new(format!("Bearer {key}"));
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
    let reply = get(reach, url, headers, KEY_DEADLINE).await?;
    minimax_reply::windows(
        &reply,
        Sent::ApiKey,
        &handed.options.minimax.models,
        |said| said.replace(key, "[redacted]"),
    )
}

async fn with_cookie(
    reach: &Reach,
    handed: &Handed,
    cookie: &Cookie,
) -> Result<Vec<UsageWindow>, Failure> {
    if cookie.value("_token").is_none() {
        return Err(Failure::new(
            FailureKind::MissingCredentials,
            mark("MiniMax auth cookie not found — paste a Cookie header with _token"),
        ));
    }
    let options = &handed.options.minimax;
    let group = Some(options.group_id.trim())
        .filter(|group| !group.is_empty())
        .or_else(|| cookie.value("minimax_group_id_v2"));
    let urls: &[&str] = match options.endpoint {
        MiniMaxEndpoint::Overseas => &[OVERSEAS_URL],
        MiniMaxEndpoint::Cn => &[CHINA_PLAN_URL, CHINA_URL],
    };
    let deadline = reach.executor.now() + COOKIE_DEADLINE;
    let mut expired = None;
    let mut failed = None;
    for (index, url) in urls.iter().enumerate() {
        let mut left = deadline.saturating_duration_since(reach.executor.now());
        if left.is_zero() {
            break;
        }
        if index + 1 < urls.len() {
            left = left.min(FIRST_DEADLINE);
        }
        let reply = match cookie_headers(url, cookie, group) {
            Some(headers) => get(reach, url, headers, left).await,
            None => Err(unsent()),
        };
        let answered = reply.and_then(|reply| {
            minimax_reply::windows(&reply, Sent::Cookie, &options.models, |said| {
                cookie.redact(said)
            })
        });
        match answered {
            Ok(windows) => return Ok(windows),
            Err(failure) if failure.kind == FailureKind::StaleToken => expired = Some(failure),
            // A wait the server asked for is not lost to what another
            // address answers.
            Err(failure) => failed = Some(failure.keeping_wait(failed)),
        }
    }
    // The cookie is blamed only when no address failed for another reason, so
    // that an outage does not call a good cookie expired.
    Err(failed.or(expired).unwrap_or_else(unsent))
}

fn cookie_headers(
    url: &str,
    cookie: &Cookie,
    group: Option<&str>,
) -> Option<Vec<(HeaderName, HeaderValue)>> {
    // The console a browser would be on when it asks this address.
    let console = match url {
        CHINA_PLAN_URL => "https://platform.minimax.cn",
        CHINA_URL => "https://platform.minimaxi.com",
        _ => "https://platform.minimax.io",
    };
    let mut headers = vec![
        (
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json, text/plain, */*"),
        ),
        (
            HeaderName::from_static("accept-language"),
            HeaderValue::from_static("en-US,en;q=0.9"),
        ),
        (
            HeaderName::from_static("referer"),
            HeaderValue::from_str(&format!("{console}/console/usage")).ok()?,
        ),
        (
            HeaderName::from_static("user-agent"),
            HeaderValue::from_static(BROWSER),
        ),
        (
            HeaderName::from_static("cookie"),
            usage_http::secret_header(&cookie.header())?,
        ),
    ];
    if let Some(group) = group.and_then(|group| HeaderValue::from_str(group).ok()) {
        headers.push((HeaderName::from_static("x-group-id"), group));
    }
    Some(headers)
}

fn unsent() -> Failure {
    Failure::new(FailureKind::Network, mark("MiniMax usage fetch failed"))
}

async fn get(
    reach: &Reach,
    url: &str,
    headers: Vec<(HeaderName, HeaderValue)>,
    deadline: Duration,
) -> Result<Reply, Failure> {
    usage_http::get(
        &reach.http_client,
        &reach.executor,
        url,
        headers,
        MAX_BODY,
        deadline,
    )
    .await
    .map_err(|no_reply| match no_reply {
        NoReply::TooLarge => minimax_reply::invalid(),
        NoReply::TimedOut | NoReply::Unreachable => unsent(),
    })
}

#[cfg(test)]
#[path = "minimax_tests.rs"]
mod tests;
