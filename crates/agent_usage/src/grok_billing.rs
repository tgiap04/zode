//! What xAI's billing views and `grok usage --json` say, as windows.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{Reading, UsageWindow, WindowKind};

const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The fields of a billing view that is not wrapped in `config`.
const FLAT_FIELDS: [&str; 10] = [
    "creditUsagePercent",
    "currentPeriod",
    "billingPeriodStart",
    "billingPeriodEnd",
    "subscriptionTier",
    "monthlyLimit",
    "used",
    "onDemandCap",
    "onDemandUsed",
    "prepaidBalance",
];

const MONEY_FIELDS: [&str; 5] = [
    "onDemandCap",
    "onDemandUsed",
    "prepaidBalance",
    "monthlyLimit",
    "used",
];

pub(crate) type Config = Map<String, Value>;

/// The billing fields of a view, `None` where it has none.
pub(crate) fn config(data: &Value) -> Option<Config> {
    let data = data.as_object()?;
    match data.get("config") {
        Some(Value::Object(config)) => Some(config.clone()),
        _ => FLAT_FIELDS
            .iter()
            .any(|field| data.contains_key(*field))
            .then(|| data.clone()),
    }
}

pub(crate) fn tier(config: &Config) -> Option<String> {
    let tier = config.get("subscriptionTier")?.as_str()?.trim();
    (!tier.is_empty()).then(|| tier.to_string())
}

pub(crate) fn reports_percent(config: &Config) -> bool {
    config
        .get("creditUsagePercent")
        .is_some_and(Value::is_number)
}

/// An amount of money, which the server writes as `{"val": …}`.
fn money(config: &Config, field: &str) -> Option<f64> {
    let amount = match config.get(field)?.get("val")? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    amount.filter(|amount: &f64| amount.is_finite())
}

pub(crate) fn reports_spend(config: &Config) -> bool {
    ["onDemandUsed", "used"]
        .iter()
        .any(|field| money(config, field).is_some_and(|amount| amount > 0.0))
}

fn text<'a>(config: &'a Config, field: &str) -> Option<&'a str> {
    config.get(field)?.as_str()
}

fn instant(at: &str) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(at).ok()?;
    Some(at.with_timezone(&Utc))
}

fn period_end(config: &Config) -> Option<DateTime<Utc>> {
    config
        .get("currentPeriod")
        .and_then(|period| period.get("end"))
        .and_then(Value::as_str)
        .or_else(|| text(config, "billingPeriodEnd"))
        .and_then(instant)
}

fn window(percent: f64, resets_at: Option<DateTime<Utc>>, kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent: percent.clamp(0.0, 100.0).round() as u8,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    }
}

/// Whether both views bound one week alike, which shows that there is a week
/// though not how much of it is gone.
fn is_confirmed_week(config: &Config) -> bool {
    let Some(period) = config.get("currentPeriod") else {
        return false;
    };
    let matches = |bound: &str, billing: &str| {
        let bound = period.get(bound).and_then(Value::as_str).and_then(instant);
        bound.is_some() && bound == text(config, billing).and_then(instant)
    };
    period.get("type").and_then(Value::as_str) == Some("USAGE_PERIOD_TYPE_WEEKLY")
        && matches("start", "billingPeriodStart")
        && matches("end", "billingPeriodEnd")
}

/// Whether a percentage left out stands for something unknown rather than
/// nothing used.
fn leaves_usage_unsaid(config: &Config) -> bool {
    if money(config, "onDemandCap") == Some(0.0) {
        return reports_spend(config);
    }
    MONEY_FIELDS
        .iter()
        .any(|field| money(config, field) == Some(0.0))
}

fn is_free(config: &Config) -> bool {
    tier(config).is_some_and(|tier| {
        let tier = tier.to_ascii_lowercase();
        tier.strip_prefix("subscription_tier_").unwrap_or(&tier) == "free"
    })
}

pub(crate) fn weekly(config: &Config) -> Option<UsageWindow> {
    let percent = match config.get("creditUsagePercent") {
        Some(reported) => reported.as_f64()?,
        None => {
            // A free account leaves it out while another cap is metered.
            let unknown =
                is_free(config) || leaves_usage_unsaid(config) || monthly(config).is_some();
            if unknown || !is_confirmed_week(config) {
                return None;
            }
            0.0
        }
    };
    Some(window(percent, period_end(config), WindowKind::Weekly))
}

pub(crate) fn monthly(config: &Config) -> Option<UsageWindow> {
    let limit = money(config, "monthlyLimit").filter(|limit| *limit > 0.0)?;
    let used = money(config, "used")?;
    Some(window(
        used / limit * 100.0,
        period_end(config),
        WindowKind::Span(MONTH),
    ))
}

/// What `grok usage --json` prints.
#[derive(Deserialize)]
struct CliUsage {
    status: String,
    plan: Option<String>,
    period: Option<String>,
    #[serde(rename = "usedPercent")]
    used_percent: f64,
    #[serde(rename = "resetsAt")]
    resets_at: Option<String>,
}

/// The reading of what the CLI printed, which may have words around it.
pub(crate) fn cli_reading(printed: &[u8]) -> Option<Reading> {
    let start = printed.iter().position(|byte| *byte == b'{')?;
    let end = printed.iter().rposition(|byte| *byte == b'}')?;
    let usage: CliUsage = serde_json::from_slice(printed.get(start..=end)?).ok()?;
    if usage.status != "ok" {
        return None;
    }
    let monthly = usage
        .period
        .is_some_and(|period| period.trim().eq_ignore_ascii_case("monthly"));
    let kind = if monthly {
        WindowKind::Span(MONTH)
    } else {
        WindowKind::Weekly
    };
    let mut reading = Reading::from(vec![window(
        usage.used_percent,
        usage.resets_at.as_deref().and_then(instant),
        kind,
    )]);
    reading.plan = usage
        .plan
        .map(|plan| plan.trim().to_string())
        .filter(|plan| !plan.is_empty())
        .map(Into::into);
    Some(reading)
}
