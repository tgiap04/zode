//! The console's own usage, read with a saved cookie where no key answers:
//! the workspaces of the account, then each one's plan until one has it, and
//! the prepaid Zen balance. Ported from Orca's `opencode-go-usage-fetcher.ts`
//! (MIT).

use i18n::{Message, mark, tr_message};
use std::time::Duration;

use chrono::Utc;
use http_client::http::{HeaderName, HeaderValue};

use crate::{
    Balance, Failure, FailureKind, Money, Outcome, Reading, UsageWindow,
    opencode_go::UNREACHED,
    opencode_go_console_reply::{self as reply, Status},
    retry_after,
    usage_agents::Reach,
    usage_balance::UnreadBalance,
    usage_http::{self, Reply},
};

const WORKSPACES_URL: &str = "https://opencode.ai/_server?id=def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f";
const SERVER_ID: &str = "def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f";
const STATUS_URL: &str = "https://opencode.ai/console/api/go/status";
const BILLING_URL: &str = "https://opencode.ai/console/api/billing/status";
const ORIGIN: &str = "https://opencode.ai";
const DEADLINE: Duration = Duration::from_secs(15);
/// The balance is beside the point, so it is not waited for as long.
const BILLING_DEADLINE: Duration = Duration::from_secs(5);
/// Other reads wait for this one, and an account may have many workspaces, so
/// the console as a whole has a deadline too.
const CONSOLE_DEADLINE: Duration = Duration::from_secs(20);
const MAX_BODY_BYTES: usize = 1_000_000;

const NO_COOKIE: &str =
    mark("No auth cookie found — paste the full Cookie header from opencode.ai DevTools");
const BAD_WORKSPACE: &str =
    mark("Invalid workspace ID format: must match ^(org|wrk|wk)_[A-Za-z0-9]+$");
const NO_WORKSPACE: &str = mark(
    "No workspace found for this cookie — add an OpenCode Go API key (or \
     run /connect in OpenCode), or set a Workspace ID override",
);
const COOKIE_REFUSED: &str = mark(
    "Usage fetch failed (401) — paste the full Cookie header including \
     __Host-console_session (auth alone is not enough)",
);
const UNREAD: &str = mark("Could not parse usage data");
const NOWHERE: &str = mark("Could not parse usage data from any available workspace");

struct Console<'a> {
    reach: &'a Reach,
    cookie: HeaderValue,
}

impl Console<'_> {
    async fn get(
        &self,
        url: &str,
        mut headers: Vec<(HeaderName, HeaderValue)>,
        deadline: Duration,
    ) -> Result<Reply, Failure> {
        headers.push((HeaderName::from_static("cookie"), self.cookie.clone()));
        headers.push((
            HeaderName::from_static("origin"),
            HeaderValue::from_static(ORIGIN),
        ));
        usage_http::get(
            &self.reach.http_client,
            &self.reach.executor,
            url,
            headers,
            MAX_BODY_BYTES,
            deadline,
        )
        .await
        .map_err(|_| Failure::new(FailureKind::Network, UNREACHED))
    }

    async fn workspaces(&self) -> Result<Vec<String>, Failure> {
        let instance = format!("server-fn:{}", uuid::Uuid::new_v4());
        let headers = vec![
            (
                HeaderName::from_static("x-server-id"),
                HeaderValue::from_static(SERVER_ID),
            ),
            (
                HeaderName::from_static("x-server-instance"),
                header(&instance)?,
            ),
            (
                HeaderName::from_static("accept"),
                HeaderValue::from_static("text/javascript, application/json;q=0.9, */*;q=0.8"),
            ),
            (
                HeaderName::from_static("referer"),
                HeaderValue::from_static(ORIGIN),
            ),
        ];
        let reply = self.get(WORKSPACES_URL, headers, DEADLINE).await?;
        let status = reply.status.as_u16();
        if !reply.status.is_success() {
            return Err(refused(
                &reply,
                tr_message!("Workspaces fetch failed ({status})", status),
            ));
        }
        let ids = reply::workspace_ids(&String::from_utf8_lossy(&reply.body));
        if ids.is_empty() {
            return Err(Failure::new(FailureKind::Parse, NO_WORKSPACE));
        }
        Ok(ids)
    }

    /// The headers of a request about `workspace`, as sent from its `page`.
    fn about(workspace: &str, page: &str) -> Result<Vec<(HeaderName, HeaderValue)>, Failure> {
        Ok(vec![
            (
                HeaderName::from_static("accept"),
                HeaderValue::from_static("application/json"),
            ),
            (
                HeaderName::from_static("referer"),
                header(&format!("{ORIGIN}/console/{workspace}/{page}"))?,
            ),
            (HeaderName::from_static("x-org-id"), header(workspace)?),
        ])
    }

    /// The windows of `workspace`'s plan, `None` where it has no plan.
    async fn plan(&self, workspace: &str) -> Result<Option<Vec<UsageWindow>>, Failure> {
        let headers = Self::about(workspace, "go")?;
        let reply = self.get(STATUS_URL, headers, DEADLINE).await?;
        let status = reply.status.as_u16();
        if status == 401 {
            return Err(Failure::new(FailureKind::StaleToken, COOKIE_REFUSED));
        }
        if !reply.status.is_success() {
            return Err(refused(
                &reply,
                tr_message!("Usage fetch failed ({status})", status),
            ));
        }
        match reply::status(&reply.body) {
            Status::Usage(windows) => Ok(Some(windows)),
            Status::NoPlan => Ok(None),
            Status::Unread => Err(Failure::new(FailureKind::Parse, UNREAD)),
        }
    }

    /// The Zen balance, or why it is not to be had.
    async fn balance(&self, workspace: &str) -> Result<Money, UnreadBalance> {
        let failed = |_: Failure| UnreadBalance::RefreshFailed;
        let headers = Self::about(workspace, "billing").map_err(failed)?;
        let reply = self
            .get(BILLING_URL, headers, BILLING_DEADLINE)
            .await
            .map_err(failed)?;
        if !reply.status.is_success() {
            return Err(UnreadBalance::RefreshFailed);
        }
        reply::zen_balance(&reply.body).ok_or(UnreadBalance::NoneNamed)
    }

    /// The first workspace with a plan, else a balance alone, else why not.
    async fn read(&self, workspaces: Vec<String>) -> Result<Reading, Failure> {
        let mut balance_alone = None;
        let mut failed = None;
        for workspace in &workspaces {
            // Side by side, as Orca asks them.
            let (plan, balance) = futures::join!(self.plan(workspace), self.balance(workspace));
            match plan {
                Ok(Some(windows)) => return Ok(reading(windows, balance)),
                Ok(None) => balance_alone = balance_alone.or(balance.ok()),
                Err(failure) => failed = Some(failure.keeping_wait(failed)),
            }
        }
        if let Some(balance) = balance_alone {
            return Ok(reading(Vec::new(), Ok(balance)));
        }
        Err(failed.unwrap_or_else(|| Failure::new(FailureKind::Parse, NOWHERE)))
    }
}

fn reading(windows: Vec<UsageWindow>, balance: Result<Money, UnreadBalance>) -> Reading {
    Reading {
        windows,
        plan: None,
        balance: Some(balance.map_or_else(Balance::Unread, Balance::Money)),
        ..Default::default()
    }
}

fn header(value: &str) -> Result<HeaderValue, Failure> {
    HeaderValue::from_str(value).map_err(|_| {
        Failure::new(
            FailureKind::Unknown,
            mark("the usage request could not be built"),
        )
    })
}

fn refused(reply: &Reply, message: Message) -> Failure {
    match reply.status.as_u16() {
        401 | 403 => Failure::new(FailureKind::StaleToken, message),
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            Failure::new(FailureKind::RateLimited, message).retry_after(wait, now)
        }
        _ => Failure::new(FailureKind::Server, message),
    }
}

/// Reads with `pasted`, the cookie the user saved, in the workspace set as
/// `workspace` or, where none is, in those the account has.
pub(crate) async fn usage(reach: &Reach, pasted: &str, workspace: &str) -> Outcome {
    let asked = read(reach, pasted, workspace.trim());
    let given_up = async {
        reach.executor.timer(CONSOLE_DEADLINE).await;
        Err(Failure::new(FailureKind::Network, UNREACHED))
    };
    match smol::future::or(asked, given_up).await {
        Ok(reading) => Outcome::Windows(reading),
        Err(failure) => Outcome::Keep(failure),
    }
}

async fn read(reach: &Reach, pasted: &str, workspace: &str) -> Result<Reading, Failure> {
    let cookie = reply::auth_cookie(pasted)
        .and_then(|cookie| usage_http::secret_header(&cookie))
        .ok_or_else(|| Failure::new(FailureKind::MissingCredentials, NO_COOKIE))?;
    let console = Console { reach, cookie };
    let workspaces = if workspace.is_empty() {
        console.workspaces().await?
    } else if reply::is_workspace_id(workspace) {
        vec![workspace.to_string()]
    } else {
        return Err(Failure::new(FailureKind::Parse, BAD_WORKSPACE));
    };
    console.read(workspaces).await
}

#[cfg(test)]
#[path = "opencode_go_console_tests.rs"]
mod tests;
