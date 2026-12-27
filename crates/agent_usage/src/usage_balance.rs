//! The money and allowance a reading states beside its windows. An amount is
//! a whole number of minor units, never a float: a rounding error here is a
//! wrong figure shown to someone about their own money.

use gpui::SharedString;
use i18n::mark;
use serde_json::Value;

use crate::Credits;

/// What is said of a prepaid account that lists nothing.
pub(crate) const NO_BALANCE: &str = mark("No balance reported");
/// And of one that can no longer pay for calls.
pub(crate) const INSUFFICIENT_BALANCE: &str = mark("Insufficient balance for API calls");

/// The finest minor unit a provider is believed about: millionths.
pub(crate) const MAX_EXPONENT: u8 = 6;

/// An amount in minor units: 420 with an exponent of 2 is 4.20.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Money {
    pub minor: i64,
    pub exponent: u8,
    pub currency: SharedString,
}

/// What a plan has beside its windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Balance {
    /// Claude's usage credits under a monthly limit.
    Spend {
        spent: Option<Money>,
        limit: Money,
        /// Of the limit, 0 to 100.
        percent: Option<u8>,
        /// Prepaid money left, where the reply says.
        balance: Option<Money>,
    },
    /// Money left, with no limit to measure it against.
    Money(Money),
    /// Codex's pay-as-you-go credits.
    Credits(Credits),
    /// A seat with no allowance to run out of.
    Unlimited,
    /// Money paid in advance, which is the whole of what such an account has.
    Prepaid(Prepaid),
    /// Money an account may have beside its plan, which this read did not give.
    Unread(UnreadBalance),
}

/// Why an account's money is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreadBalance {
    /// What was asked does not speak of it.
    NotInReply,
    /// The provider was asked and named none.
    NoneNamed,
    RefreshFailed,
}

/// A prepaid account, in each currency it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepaid {
    /// Whether the account can still pay for calls.
    pub available: bool,
    /// Dollars first, then yuan, then the rest by code.
    pub entries: Vec<PrepaidEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepaidEntry {
    pub total: Money,
    /// Of the total, what the provider gave.
    pub granted: Money,
    /// Of the total, what the user paid in.
    pub topped_up: Money,
}

/// The exponent `value` states, two where it states none, and `None` for one
/// no currency has.
pub(crate) fn exponent(value: Option<&Value>) -> Option<u8> {
    let Some(stated) = value.and_then(Value::as_f64) else {
        return Some(2);
    };
    (stated.fract() == 0.0 && (0.0..=f64::from(MAX_EXPONENT)).contains(&stated))
        .then_some(stated as u8)
}

/// Further than any amount of money goes either way.
const MAX_POWER_OF_TEN: i32 = 30;

/// `text` with its power of ten written out: `1e3` as `1000`, `1.5e-6` as
/// `0.0000015`. `None` for a power no amount has. Text without one is given
/// back as it is, whatever it holds.
pub(crate) fn written_out(text: &str) -> Option<String> {
    let Some((number, power)) = text.split_once(['e', 'E']) else {
        return Some(text.to_string());
    };
    let power: i32 = power.parse().ok()?;
    if !(-MAX_POWER_OF_TEN..=MAX_POWER_OF_TEN).contains(&power) {
        return None;
    }
    let (sign, unsigned) = match number.strip_prefix('-') {
        Some(unsigned) => ("-", unsigned),
        None => ("", number),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return None;
    }
    let all = format!("{whole}{fraction}");
    // Where the point falls among the digits.
    let point = i64::try_from(whole.len()).ok()? + i64::from(power);
    let (whole, fraction) = match usize::try_from(point) {
        Ok(point) if point >= all.len() => (format!("{all:0<point$}"), String::new()),
        Ok(point) if point > 0 => {
            let (whole, fraction) = all.split_at_checked(point)?;
            (whole.to_string(), fraction.to_string())
        }
        _ => {
            let zeros = usize::try_from(point.checked_neg()?).ok()?;
            ("0".to_string(), format!("{}{all}", "0".repeat(zeros)))
        }
    };
    Some(if fraction.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    })
}

/// A count of units of `10^-exponent` as a reply writes it, with the exponent
/// that holds it: a count with a fraction keeps it, down to millionths.
pub(crate) fn minor_units(value: &Value, exponent: u8) -> Option<(i64, u8)> {
    let Value::Number(number) = value else {
        return None;
    };
    let text = written_out(&number.to_string())?;
    let fraction = text
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.trim_end_matches('0').len());
    let kept = u8::try_from(fraction)
        .unwrap_or(u8::MAX)
        .min(MAX_EXPONENT.saturating_sub(exponent));
    Some((shifted(&text, kept)?, exponent.checked_add(kept)?))
}

/// An amount written in whole units, as minor units of `exponent`. Read from
/// its digits, so that no arithmetic is done on a float.
pub(crate) fn whole_units(value: &Value, exponent: u8) -> Option<i64> {
    let Value::Number(number) = value else {
        return None;
    };
    shifted(&written_out(&number.to_string())?, exponent)
}

/// `text` times `10^places`, rounded half away from zero.
pub(crate) fn shifted(text: &str, places: u8) -> Option<i64> {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return None;
    }
    let mut fraction = fraction.bytes().map(|byte| i64::from(byte - b'0'));
    let mut minor: i64 = whole.parse().ok()?;
    for _ in 0..places {
        minor = minor
            .checked_mul(10)?
            .checked_add(fraction.next().unwrap_or(0))?;
    }
    if fraction.next().is_some_and(|digit| digit >= 5) {
        minor = minor.checked_add(1)?;
    }
    Some(if text.starts_with('-') { -minor } else { minor })
}

/// The decimals a currency is written with.
pub(crate) fn currency_digits(code: &str) -> u8 {
    match code.to_ascii_uppercase().as_str() {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

/// An amount in minor units of another exponent, rounded half away from zero.
pub(crate) fn rescale(minor: i64, from: u8, to: u8) -> i128 {
    let minor = i128::from(minor);
    if to >= from {
        minor * 10_i128.pow(u32::from(to - from))
    } else {
        let step = 10_i128.pow(u32::from(from - to));
        (minor + minor.signum() * (step / 2)) / step
    }
}

/// How much of `limit` is spent, 0 to 100. `None` for a limit of nothing.
pub(crate) fn percent_of(spent: &Money, limit: &Money) -> Option<u8> {
    let limit = rescale(limit.minor, limit.exponent, MAX_EXPONENT);
    if limit <= 0 {
        return None;
    }
    let spent = rescale(spent.minor, spent.exponent, MAX_EXPONENT).max(0);
    u8::try_from(((spent * 200 + limit) / (limit * 2)).min(100)).ok()
}

/// Whether [`percent_stated`] makes 100 of a `percent` that is less.
pub(crate) fn falls_short(percent: f64) -> bool {
    percent < 100. && percent.round() >= 100.
}

/// A percentage a reply states outright.
pub(crate) fn percent_stated(percent: f64) -> Option<u8> {
    percent
        .is_finite()
        .then(|| percent.round().clamp(0.0, 100.0) as u8)
}

#[cfg(test)]
#[path = "usage_balance_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "usage_prepaid_tests.rs"]
mod prepaid_tests;
