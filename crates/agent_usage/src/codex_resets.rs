//! Codex's reset credits as either reply states them, and the request for
//! them where a reply leaves something out. Ported from Orca's
//! `codex-reset-credit-client.ts` (MIT).

use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::Value;

use crate::{reset_outcome::ResetOutcome, usage_resets::ResetCredits};

/// A time in seconds or milliseconds, as a number or its digits, or as a date.
fn time(raw: Option<&Value>) -> Option<DateTime<Utc>> {
    let number = match raw? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => match text.trim().parse::<f64>() {
            Ok(number) => number,
            Err(_) => {
                return DateTime::parse_from_rfc3339(text.trim())
                    .ok()
                    .map(|at| at.with_timezone(&Utc));
            }
        },
        _ => return None,
    };
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    let millis = if number < 10_000_000_000.0 {
        number * 1000.0
    } else {
        number
    };
    Utc.timestamp_millis_opt(millis as i64).single()
}

fn available(credits: &[Value]) -> impl Iterator<Item = &Value> {
    credits.iter().filter(|credit| {
        credit
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.eq_ignore_ascii_case("available"))
    })
}

fn whole(count: f64) -> Option<u32> {
    count
        .is_finite()
        .then(|| count.floor().clamp(0.0, f64::from(u32::MAX)) as u32)
}

fn listed(raw: &Value) -> Option<&Vec<Value>> {
    raw.get("credits").and_then(Value::as_array)
}

/// The app-server's `rateLimitResetCredits`.
pub(crate) fn from_app_server(raw: Option<&Value>) -> Option<ResetCredits> {
    let raw = raw?;
    let count = whole(raw.get("availableCount")?.as_f64()?)?;
    let first = listed(raw).and_then(|credits| {
        available(credits)
            .filter_map(|credit| time(credit.get("expiresAt")))
            .min()
    });
    Some(ResetCredits {
        count,
        next_expires_at: time(raw.get("nextExpiresAt")).or(first),
    })
}

/// The endpoint's `rate_limit_reset_credits`, which is also its whole reply
/// about them.
pub(crate) fn from_endpoint(raw: Option<&Value>) -> Option<ResetCredits> {
    let raw = raw?;
    let credits = listed(raw);
    let count = match raw.get("available_count").and_then(Value::as_f64) {
        Some(count) => whole(count)?,
        None => u32::try_from(available(credits?).count()).ok()?,
    };
    Some(ResetCredits {
        count,
        next_expires_at: credits.and_then(|credits| {
            available(credits)
                .filter_map(|credit| time(credit.get("expires_at")))
                .min()
        }),
    })
}

/// What the app-server says came of using one. Anything it is not known to say
/// settles nothing.
pub(crate) fn app_server_outcome(result: Option<&Value>) -> ResetOutcome {
    match result
        .and_then(|result| result.get("outcome"))
        .and_then(Value::as_str)
    {
        Some("reset") => ResetOutcome::Reset,
        Some("nothingToReset") => ResetOutcome::NotLimited,
        Some("noCredit") => ResetOutcome::NoCredit,
        Some("alreadyRedeemed") => ResetOutcome::AlreadyUsed,
        _ => ResetOutcome::Unconfirmed,
    }
}

/// The same of the endpoint.
pub(crate) fn endpoint_outcome(reply: &Value) -> ResetOutcome {
    match reply.get("code").and_then(Value::as_str) {
        Some("reset") => ResetOutcome::Reset,
        Some("nothing_to_reset") => ResetOutcome::NotLimited,
        Some("no_credit") => ResetOutcome::NoCredit,
        Some("already_redeemed") => ResetOutcome::AlreadyUsed,
        _ => ResetOutcome::Unconfirmed,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(seconds: i64) -> Option<DateTime<Utc>> {
        Utc.timestamp_opt(seconds, 0).single()
    }

    #[test]
    fn the_app_server_s_reset_credits_are_read() {
        let read =
            |raw: Value| from_app_server(Some(&raw)).map(|read| (read.count, read.next_expires_at));
        assert_eq!(
            read(json!({"availableCount": 2, "nextExpiresAt": 4_102_444_800i64})),
            Some((2, at(4_102_444_800)))
        );
        assert_eq!(
            read(json!({"availableCount": 2.9, "nextExpiresAt": 4_102_444_800_000i64})),
            Some((2, at(4_102_444_800)))
        );
        assert_eq!(read(json!({"availableCount": -1})), Some((0, None)));
        assert_eq!(
            read(json!({"availableCount": 3, "credits": [
                {"status": "used", "expiresAt": 4_000_000_000i64},
                {"status": "Available", "expiresAt": "4102444900"},
                {"status": "available", "expiresAt": "2100-01-01T00:00:00Z"},
            ]})),
            Some((3, at(4_102_444_800)))
        );
        assert_eq!(read(json!({"availableCount": "2"})), None);
        assert_eq!(read(Value::Null), None);
        assert_eq!(from_app_server(None), None);
    }

    #[test]
    fn the_endpoint_s_reset_credits_are_read() {
        let read =
            |raw: Value| from_endpoint(Some(&raw)).map(|read| (read.count, read.next_expires_at));
        let credits = json!([
            {"status": "available", "expires_at": "2100-01-01T00:00:00Z"},
            {"status": "redeemed", "expires_at": "2000-01-01T00:00:00Z"},
        ]);
        assert_eq!(
            read(json!({"credits": credits})),
            Some((1, at(4_102_444_800)))
        );
        assert_eq!(
            read(json!({"available_count": 4, "credits": credits})),
            Some((4, at(4_102_444_800)))
        );
        assert_eq!(read(json!({"available_count": 1})), Some((1, None)));
        assert_eq!(read(json!({"available_count": null})), None);
        assert_eq!(read(Value::Null), None);
    }

    #[test]
    fn each_word_for_a_codex_reset_is_known_and_any_other_settles_nothing() {
        for (app_server, endpoint, outcome) in [
            ("reset", "reset", ResetOutcome::Reset),
            (
                "nothingToReset",
                "nothing_to_reset",
                ResetOutcome::NotLimited,
            ),
            ("noCredit", "no_credit", ResetOutcome::NoCredit),
            (
                "alreadyRedeemed",
                "already_redeemed",
                ResetOutcome::AlreadyUsed,
            ),
            ("made_up", "made_up", ResetOutcome::Unconfirmed),
        ] {
            assert_eq!(
                app_server_outcome(Some(&json!({"outcome": app_server}))),
                outcome
            );
            assert_eq!(endpoint_outcome(&json!({"code": endpoint})), outcome);
        }
        assert_eq!(app_server_outcome(None), ResetOutcome::Unconfirmed);
        assert_eq!(
            app_server_outcome(Some(&json!({"outcome": 1}))),
            ResetOutcome::Unconfirmed
        );
        assert_eq!(endpoint_outcome(&json!([])), ResetOutcome::Unconfirmed);
    }
}
