//! The money in Claude's usage reply, in its newer `spend` shape and its older
//! `extra_usage` one. Ported from Orca's `claude-usage-credits.ts` (MIT).

use gpui::SharedString;
use serde_json::Value;

use crate::{
    Money,
    usage_balance::{
        Balance, MAX_EXPONENT, currency_digits, exponent, falls_short, minor_units, percent_of,
        percent_stated, rescale, whole_units,
    },
};

/// The money of one of the reply's two shapes.
struct Extra {
    enabled: bool,
    spent: Option<Money>,
    limit: Option<Money>,
    percent: Option<u8>,
    /// The percentage is 100 only by rounding.
    short_of_full: bool,
    balance: Option<Money>,
}

/// Whether `spent` is less than all of `limit`.
fn is_less(spent: &Money, limit: &Money) -> bool {
    let in_full = |money: &Money| rescale(money.minor, money.exponent, MAX_EXPONENT);
    in_full(spent) < in_full(limit)
}

/// `spend`, when it states a limit or a balance.
fn spend(reply: &Value) -> Option<Extra> {
    let spend = reply.get("spend")?.as_object()?;
    let cap = spend.get("cap").and_then(|cap| cap.get("money"));
    let currency = currency(
        [
            spend.get("used"),
            spend.get("limit"),
            cap,
            spend.get("balance"),
        ]
        .into_iter()
        .find_map(|money| money?.get("currency")?.as_str()),
    );
    let money = |value: Option<&Value>| {
        let value = value?;
        let (minor, exponent) =
            minor_units(value.get("amount_minor")?, exponent(value.get("exponent"))?)?;
        Some(Money {
            minor,
            exponent,
            currency: currency.clone(),
        })
    };
    let balance = match spend.get("balance") {
        // A bare number is in whole units.
        Some(number @ Value::Number(_)) => {
            let exponent = currency_digits(&currency);
            whole_units(number, exponent).map(|minor| Money {
                minor,
                exponent,
                currency: currency.clone(),
            })
        }
        other => money(other),
    };
    let limit = money(spend.get("limit")).or_else(|| money(cap));
    if limit.is_none() && balance.is_none() {
        return None;
    }
    let spent = money(spend.get("used"));
    let stated = spend
        .get("percent")
        .and_then(Value::as_f64)
        .and_then(|stated| Some((percent_stated(stated)?, falls_short(stated))));
    let (percent, short_of_full) = stated
        .or_else(|| {
            let (spent, limit) = (spent.as_ref()?, limit.as_ref()?);
            let percent = percent_of(spent, limit)?;
            Some((percent, percent == 100 && is_less(spent, limit)))
        })
        .unzip();
    Some(Extra {
        enabled: spend.get("enabled") == Some(&Value::Bool(true)),
        spent,
        limit,
        percent,
        short_of_full: short_of_full.unwrap_or_default(),
        balance,
    })
}

/// `extra_usage`, the older shape, which counts only under a monthly limit.
fn extra_usage(reply: &Value) -> Option<Extra> {
    let extra = reply.get("extra_usage")?.as_object()?;
    let exponent = exponent(extra.get("decimal_places"))?;
    let currency = currency(extra.get("currency").and_then(Value::as_str));
    let money = |name: &str| {
        let (minor, exponent) = minor_units(extra.get(name)?, exponent)?;
        Some(Money {
            minor,
            exponent,
            currency: currency.clone(),
        })
    };
    let limit = money("monthly_limit")?;
    let spent = money("used_credits");
    // Amounts first: `utilization` has been seen as a fraction as well as a
    // percentage.
    let (percent, short_of_full) = spent
        .as_ref()
        .and_then(|spent| {
            let percent = percent_of(spent, &limit)?;
            Some((percent, percent == 100 && is_less(spent, &limit)))
        })
        .or_else(|| {
            extra
                .get("utilization")
                .and_then(Value::as_f64)
                .and_then(|stated| Some((percent_stated(stated)?, falls_short(stated))))
        })
        .unzip();
    Some(Extra {
        enabled: extra.get("is_enabled") == Some(&Value::Bool(true)),
        spent,
        limit: Some(limit),
        percent,
        short_of_full: short_of_full.unwrap_or_default(),
        balance: None,
    })
}

fn currency(stated: Option<&str>) -> SharedString {
    stated
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .unwrap_or("USD")
        .to_string()
        .into()
}

/// How much of the monthly spend cap is used, where there is a cap above
/// nothing, and whether that is 100 only by rounding. It binds whether or not
/// usage credits are switched on.
pub(crate) fn spend_cap_percent(reply: &Value) -> Option<(u8, bool)> {
    let capped = |extra: Option<Extra>| {
        let extra = extra?;
        extra
            .percent
            .filter(|_| extra.limit.is_some_and(|limit| limit.minor > 0))
            .map(|percent| (percent, extra.short_of_full))
    };
    capped(spend(reply)).or_else(|| capped(extra_usage(reply)))
}

/// The usage credits, when the account has them switched on.
pub(crate) fn balance(reply: &Value) -> Option<Balance> {
    let extra = spend(reply).or_else(|| extra_usage(reply))?;
    if !extra.enabled {
        return None;
    }
    match extra.limit {
        Some(limit) => Some(Balance::Spend {
            spent: extra.spent,
            limit,
            percent: extra.percent,
            balance: extra.balance,
        }),
        None => extra.balance.map(Balance::Money),
    }
}
