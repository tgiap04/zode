//! The GLM Coding Plan's quota, asked with the key saved in Zode or the one
//! ZCode holds. Ported from Orca's `zcode-usage-fetcher.ts` and
//! `zcode-usage-mapping.ts` (MIT).

use i18n::{mark, tr_message};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde_json::Value;
use settings::GlmPlanSite;

use crate::{
    Failure, FailureKind, Outcome, Reading, UsageWindow, WindowKind, retry_after,
    usage_agents::Reach,
    usage_http::{self, NoReply, Reply},
    usage_machine::Handed,
    usage_outside_text::first_line_without,
    usage_secrets::API_KEY,
    zcode_credentials::{BIGMODEL_ORIGIN, Found, Plan, ZAI_ORIGIN, from_files, plan_for},
    zcode_team::{self, Scope},
};

pub(crate) const SECRETS: &[&str] = &[API_KEY];

const QUOTA_PATH: &str = "/api/monitor/usage/quota/limit";
/// For all the requests of one read together.
const DEADLINE: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 256 * 1024;
/// Stands for the account of a saved key, which names none.
const SAVED_ACCOUNT: &str = "saved in Zode";
const SESSION_MINUTES: u64 = 300;
const WEEK_MINUTES: u64 = 10_080;
const MONTH_MINUTES: u64 = 30 * 24 * 60;
const MCP: WindowKind = WindowKind::Named {
    tag: "MCP",
    name: "MCP",
};

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move { read(&reach, &handed).await }.boxed()
}

async fn read(reach: &Reach, handed: &Handed) -> Outcome {
    let saved = match handed.secret(API_KEY, mark("GLM Coding Plan API key")) {
        Ok(saved) => saved,
        // What was read before may be of another key.
        Err(failure) => return Outcome::Clear(failure),
    };
    if let Some(key) = saved {
        let origin = match handed.options.glm_plan_site {
            GlmPlanSite::ZAi => ZAI_ORIGIN,
            GlmPlanSite::Bigmodel => BIGMODEL_ORIGIN,
        };
        let Some(plan) = plan_for(&key, origin, SAVED_ACCOUNT) else {
            return Outcome::Keep(Failure::new(
                FailureKind::Parse,
                mark("The saved GLM Coding Plan API key is unusable"),
            ));
        };
        return quota(reach, &plan, handed).await;
    }
    let plan = match from_files(&handed.machine) {
        Found::Plan(plan) => plan,
        Found::Nothing => return Outcome::Absent,
        // A failed read, not a missing sign-in: ZCode is signed in, and the
        // message says what Zode needs instead.
        Found::OsKeychain => {
            return Outcome::Keep(Failure::new(
                FailureKind::Parse,
                mark(
                    "ZCode CLI credentials use OS keychain encryption and cannot be read \
                 automatically. Save a GLM Coding Plan API key in Settings.",
                ),
            ));
        }
        Found::Unreadable => {
            return Outcome::Keep(Failure::new(
                FailureKind::Parse,
                mark("Could not read the selected ZCode CLI Coding Plan credential"),
            ));
        }
    };
    let outcome = quota(reach, &plan, handed).await;
    // ZCode may have been signed in to another account meanwhile.
    match from_files(&handed.machine) {
        Found::Plan(current) if current.identity == plan.identity => outcome,
        _ => Outcome::Clear(
            Failure::new(
                FailureKind::UsageUnavailable,
                mark("ZCode Coding Plan account changed during refresh"),
            )
            .unavailable(),
        ),
    }
}

async fn quota(reach: &Reach, plan: &Plan, handed: &Handed) -> Outcome {
    let session = Session {
        reach,
        plan,
        deadline: reach.executor.now() + DEADLINE,
    };
    match zcode_team::quota(&session, &handed.team).await {
        Ok(reading) => Outcome::Windows(Reading {
            account: Some(plan.identity.into()),
            ..reading
        }),
        Err(failure) => Outcome::Keep(failure.of_account(plan.identity.into())),
    }
}

/// The requests of one read, all under one key and one deadline.
pub(crate) struct Session<'a> {
    pub(crate) reach: &'a Reach,
    pub(crate) plan: &'a Plan,
    deadline: Instant,
}

/// What asking for the quota once came to.
pub(crate) enum Attempt {
    Read(Reading),
    /// The one refusal that means the key may be a Team plan's.
    NoPersonalPlan(Failure),
    /// May be answered on another try.
    Transient(Failure),
    Refused(Failure),
}

impl Session<'_> {
    pub(crate) async fn get(&self, path: &str, team: Option<&Scope>) -> Result<Reply, NoReply> {
        let mut headers = vec![
            (
                HeaderName::from_static("authorization"),
                usage_http::secret_header(&self.plan.key).ok_or(NoReply::Unreachable)?,
            ),
            (
                HeaderName::from_static("accept-language"),
                HeaderValue::from_static("en-US,en"),
            ),
            (
                HeaderName::from_static("content-type"),
                HeaderValue::from_static("application/json"),
            ),
        ];
        if let Some(team) = team {
            for (name, value) in [
                ("bigmodel-organization", &team.organization),
                ("bigmodel-project", &team.project),
            ] {
                let value = HeaderValue::from_str(value).map_err(|_| NoReply::Unreachable)?;
                headers.push((HeaderName::from_static(name), value));
            }
        }
        usage_http::get(
            &self.reach.http_client,
            &self.reach.executor,
            &format!("{}{path}", self.plan.origin),
            headers,
            MAX_BODY,
            self.deadline
                .saturating_duration_since(self.reach.executor.now()),
        )
        .await
    }

    /// The quota of `team`'s project, or of the key's own plan.
    pub(crate) async fn quota(&self, team: Option<&Scope>) -> Attempt {
        let unparsed = || {
            Failure::new(
                FailureKind::Parse,
                mark("Could not parse ZCode quota response"),
            )
        };
        let unsent = || Failure::new(FailureKind::Network, mark("ZCode quota request failed"));
        let path = match team {
            Some(_) => format!("{QUOTA_PATH}?type=2"),
            None => QUOTA_PATH.to_string(),
        };
        let reply = match self.get(&path, team).await {
            Ok(reply) => reply,
            Err(NoReply::TooLarge) => return Attempt::Refused(unparsed()),
            Err(NoReply::TimedOut | NoReply::Unreachable) => return Attempt::Transient(unsent()),
        };
        let status = reply.status.as_u16();
        match status {
            200..=299 => {}
            // A redirect is not followed, so it is no answer at all.
            300..=399 => return Attempt::Transient(unsent()),
            _ => {
                let kind = if status == 429 {
                    FailureKind::RateLimited
                } else {
                    FailureKind::Server
                };
                let failure = Failure::new(
                    kind,
                    tr_message!("ZCode quota request failed ({status})", status),
                );
                return if status == 429 || status >= 500 {
                    Attempt::Transient(waiting(failure, &reply))
                } else {
                    Attempt::Refused(failure)
                };
            }
        }
        let Ok(payload) = serde_json::from_slice::<Value>(&reply.body) else {
            return Attempt::Refused(unparsed());
        };
        let code = payload.get("code");
        let accepted = payload.get("success") == Some(&Value::Bool(true))
            && code.is_none_or(
                |code| matches!(code.as_f64(), Some(code) if code == 0.0 || code == 200.0),
            );
        let data = payload.get("data");
        let limits = data.and_then(|data| data.get("limits")?.as_array());
        let Some(limits) = limits.filter(|_| accepted) else {
            let message = payload
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("Invalid ZCode quota response");
            let failure = Failure::new(
                FailureKind::Parse,
                // The server's words, which may quote the key it was sent.
                first_line_without(message, |text| {
                    text.replace(self.plan.key.as_str(), "[redacted]")
                }),
            );
            let team_may_have_it =
                code.and_then(Value::as_f64) == Some(500.0) && names_no_plan(message);
            return if team_may_have_it {
                Attempt::NoPersonalPlan(failure)
            } else {
                Attempt::Refused(failure)
            };
        };
        let windows = windows(limits, Utc::now());
        if windows.is_empty() {
            return Attempt::Refused(Failure::new(
                FailureKind::Parse,
                mark("ZCode quota response contained no usable limits"),
            ));
        }
        Attempt::Read(Reading {
            windows,
            plan: data
                .and_then(|data| data.get("level")?.as_str())
                .map(|level| level.to_string().into()),
            balance: None,
            ..Default::default()
        })
    }
}

/// `failure`, held until the time the server named.
pub(crate) fn waiting(failure: Failure, reply: &Reply) -> Failure {
    let now = Utc::now();
    let wait = reply
        .retry_after
        .as_deref()
        .and_then(|value| retry_after::parse(value, now));
    failure.retry_after(wait, now)
}

/// Whether `message` says that the key has no plan of its own, in either of the
/// languages the two sites answer in.
fn names_no_plan(message: &str) -> bool {
    let lower = message.to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    words.join("").contains("不存在codingplan") || words.join(" ").contains("no coding plan")
}

/// The session, weekly and monthly windows among `limits`, those that are told.
fn windows(limits: &[Value], now: DateTime<Utc>) -> Vec<UsageWindow> {
    let kind_of = |limit: &Value| {
        limit
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let plan_window = |minutes: u64, kind: WindowKind| {
        limits
            .iter()
            .filter(|limit| {
                matches!(
                    kind_of(limit).as_deref(),
                    Some("TOKENS_LIMIT" | "CREDIT_LIMIT")
                )
            })
            .find_map(|limit| {
                (length(limit)? == minutes)
                    .then(|| window(limit, kind, now))
                    .flatten()
            })
    };
    let monthly = limits
        .iter()
        .find(|limit| kind_of(limit).as_deref() == Some("TIME_LIMIT"))
        .and_then(|limit| {
            length(limit)?;
            window(limit, MCP, now)
        });
    [
        plan_window(SESSION_MINUTES, WindowKind::Session),
        plan_window(WEEK_MINUTES, WindowKind::Weekly),
        monthly,
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// How long a limit's window is, in minutes.
fn length(limit: &Value) -> Option<u64> {
    let number = |name| limit.get(name).and_then(Value::as_f64);
    let kind = limit.get("type").and_then(Value::as_str);
    let (unit, count) = (number("unit")?, number("number")?);
    // The monthly allowance of MCP calls is written as one minute.
    if kind == Some("TIME_LIMIT") && unit == 5.0 && count == 1.0 {
        return Some(MONTH_MINUTES);
    }
    if count <= 0.0 || count.fract() != 0.0 {
        return None;
    }
    let minutes = match unit {
        1.0 => 1_440,
        3.0 => 60,
        5.0 => 1,
        6.0 => WEEK_MINUTES,
        _ => return None,
    };
    (count as u64).checked_mul(minutes)
}

fn window(limit: &Value, kind: WindowKind, now: DateTime<Utc>) -> Option<UsageWindow> {
    let number = |name| limit.get(name).and_then(Value::as_f64);
    let counted = number("usage")
        .filter(|total| *total > 0.0)
        .and_then(|total| {
            let used = number("currentValue")
                .or_else(|| number("remaining").map(|remaining| total - remaining))?;
            Some(used / total * 100.0)
        });
    let percent = counted.or_else(|| number("percentage"))?;
    let resets_at = number("nextResetTime")
        .filter(|milliseconds| *milliseconds > 0.0)
        .and_then(|milliseconds| DateTime::from_timestamp_millis(milliseconds as i64))
        // A five-hour window cannot end further off than that.
        .filter(|resets_at| {
            kind != WindowKind::Session
                || *resets_at - now <= TimeDelta::minutes(SESSION_MINUTES as i64 + 1)
        });
    Some(UsageWindow {
        percent: percent.round().clamp(0.0, 100.0) as u8,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    })
}

#[cfg(test)]
#[path = "zcode_tests.rs"]
mod tests;
