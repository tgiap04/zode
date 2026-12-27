//! How plans, amounts and counts are written, as Orca writes them in US
//! English. Zode has no locale of its own to write them in.

use i18n::{t, tr};
use project::CLAUDE_CODE_AGENT_ID;

use crate::{
    Money,
    api_spend::ApiSpend,
    usage_balance::{Balance, MAX_EXPONENT, currency_digits, rescale},
};

/// Today's spend as one short amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendAmount {
    /// `~$4.20`, `~$4.20+` when part of today has no price, `<$0.01`, or a
    /// token count such as `1.2M`.
    pub amount: String,
    /// The amount counts tokens because nothing used today has a price.
    pub tokens: bool,
    /// Nothing was used today.
    pub idle: bool,
}

impl SpendAmount {
    /// `~$4.20 today`, or `1.2M tok today`.
    pub fn today(&self) -> String {
        if self.tokens {
            tr!("{amount} tok today", amount = self.amount)
        } else {
            tr!("{amount} today", amount = self.amount)
        }
    }
}

/// `$4.20`, `CN¥12.50`, `$1,234.00`.
pub fn format_money(money: &Money) -> String {
    let code = money.currency.trim();
    let code = if code.is_empty() { "USD" } else { code };
    // Only a three-letter code is a currency; anything else is written beside
    // the number as it came.
    let is_code = code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_alphabetic());
    let code = if is_code {
        code.to_ascii_uppercase()
    } else {
        code.to_string()
    };
    let decimals = display_digits(&code);
    let units = rescale(money.minor, money.exponent, decimals);
    let sign = if units < 0 { "-" } else { "" };
    let scale = 10_u128.pow(u32::from(decimals));
    let whole = (units.unsigned_abs() / scale).to_string();
    let mut number = if is_code { grouped(&whole) } else { whole };
    if decimals > 0 {
        let fraction = units.unsigned_abs() % scale;
        number = format!("{number}.{fraction:0width$}", width = usize::from(decimals));
    }
    if !is_code {
        return format!("{code} {sign}{number}");
    }
    match symbol(&code) {
        Some(symbol) => {
            // A symbol that ends as a word does is held off the digits.
            let ends_as_a_word = symbol.ends_with(|last: char| last.is_alphabetic() || last == '.');
            let space = if ends_as_a_word { "\u{a0}" } else { "" };
            format!("{sign}{symbol}{space}{number}")
        }
        None => format!("{sign}{code}\u{a0}{number}"),
    }
}

/// The decimals `en-US` writes `code` with, which for some is fewer than its
/// amounts are counted in.
fn display_digits(code: &str) -> u8 {
    match code {
        "AFN" | "ALL" | "COP" | "HUF" | "IDR" | "IQD" | "IRR" | "KPW" | "LAK" | "LBP" | "MGA"
        | "MMK" | "PKR" | "SLL" | "SOS" | "SYP" | "YER" => 0,
        _ => currency_digits(code),
    }
}

fn symbol(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "CNY" => "CN¥",
        "JPY" => "¥",
        "KRW" => "₩",
        "INR" => "₹",
        "VND" => "₫",
        "ILS" => "₪",
        "BRL" => "R$",
        "CAD" => "CA$",
        "AUD" => "A$",
        "NZD" => "NZ$",
        "HKD" => "HK$",
        "TWD" => "NT$",
        "MXN" => "MX$",
        "PHP" => "₱",
        "XAF" => "FCFA",
        "XCD" => "EC$",
        "XCG" => "Cg.",
        "XOF" => "F\u{202f}CFA",
        "XPF" => "CFPF",
        _ => return None,
    })
}

/// `1234567` as `1,234,567`.
fn grouped(digits: &str) -> String {
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The whole number of credits in `balance`, rounded from its digits, which
/// may be more than any integer type holds.
pub(crate) fn credit_count(balance: &str) -> Option<String> {
    let (whole, fraction) = balance.split_once('.').unwrap_or((balance, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return None;
    }
    let mut whole = whole.as_bytes().to_vec();
    if fraction.bytes().next().is_some_and(|digit| digit >= b'5') {
        let carried = whole.iter_mut().rev().all(|digit| {
            let carries = *digit == b'9';
            *digit = if carries { b'0' } else { *digit + 1 };
            carries
        });
        if carried {
            whole.insert(0, b'1');
        }
    }
    let whole: String = whole.into_iter().map(char::from).collect();
    let whole = whole.trim_start_matches('0');
    Some(grouped(if whole.is_empty() { "0" } else { whole }))
}

/// `$5.00 bal`, `40 credits` or `Unlimited`; `None` where there is nothing
/// left to state.
pub fn format_balance(balance: &Balance) -> Option<String> {
    let money_left = |money: &Money| tr!("{money} bal", money = format_money(money));
    match balance {
        // Orca states none for a seat with no allowance: its plan says it.
        Balance::Unlimited | Balance::Unread(_) => None,
        Balance::Credits(credits) if credits.unlimited => Some(t("Unlimited").to_string()),
        Balance::Credits(credits) => {
            let count = credit_count(credits.balance.as_deref()?)?;
            Some(if count == "1" {
                tr!("{count} credit", count)
            } else {
                tr!("{count} credits", count)
            })
        }
        Balance::Money(money) => Some(money_left(money)),
        Balance::Spend { balance, .. } => balance.as_ref().map(money_left),
        // Every currency's total, or a dash where the account names none.
        Balance::Prepaid(prepaid) if prepaid.entries.is_empty() => Some("—".to_string()),
        Balance::Prepaid(prepaid) => Some(
            prepaid
                .entries
                .iter()
                .map(|entry| format_money(&entry.total))
                .collect::<Vec<_>>()
                .join(" · "),
        ),
    }
}

/// `981`, `18.6k`, `1.2M`.
pub fn format_token_count(tokens: u64) -> String {
    let tokens = u128::from(tokens);
    let with_unit = |unit_of_a_tenth: u128, unit: &str| {
        let tenths = (tokens + unit_of_a_tenth / 2) / unit_of_a_tenth;
        match tenths % 10 {
            0 => format!("{}{unit}", tenths / 10),
            tenth => format!("{}.{tenth}{unit}", tenths / 10),
        }
    };
    // Compared after rounding, so that 999,960 reads `1M` and not `1000k`.
    if (tokens + 50) / 100 >= 10_000 {
        with_unit(100_000, "M")
    } else if tokens >= 1_000 {
        with_unit(100, "k")
    } else {
        tokens.to_string()
    }
}

/// Two decimals under $100, whole dollars under $1,000, then `$1.2k`.
fn estimate(micros: i128) -> String {
    let rounded_to = |step: i128| (micros + step / 2) / step;
    if micros > 0 && micros < 5_000 {
        return "<$0.01".to_string();
    }
    let cents = rounded_to(10_000);
    if cents < 10_000 {
        return format!("${}.{:02}", cents / 100, cents % 100);
    }
    let dollars = rounded_to(1_000_000);
    if dollars < 1_000 {
        return format!("${dollars}");
    }
    let tenths_of_thousands = rounded_to(100_000_000);
    format!(
        "${}.{}k",
        grouped(&(tenths_of_thousands / 10).to_string()),
        tenths_of_thousands % 10
    )
}

pub fn format_api_spend(spend: &ApiSpend) -> SpendAmount {
    let micros = spend
        .cost
        .as_ref()
        .map(|cost| rescale(cost.minor, cost.exponent, MAX_EXPONENT).max(0));
    let idle = spend.tokens == 0 && micros.unwrap_or(0) == 0;
    let amount = |amount, tokens| SpendAmount {
        amount,
        tokens,
        idle,
    };
    if idle && spend.prices_known {
        return amount("$0".to_string(), false);
    }
    match micros {
        Some(micros) if !idle => {
            let money = estimate(micros);
            let about = if money.starts_with('<') { "" } else { "~" };
            let or_more = if spend.partly_unpriced { "+" } else { "" };
            amount(format!("{about}{money}{or_more}"), false)
        }
        _ => amount(format_token_count(spend.tokens), true),
    }
}

/// The plan as it is shown beside an agent's name, `None` for no plan.
pub fn plan_label(agent: &str, raw: &str) -> Option<String> {
    let plan = raw.trim().to_lowercase();
    // Codex says "unknown" when it cannot tell, which is no plan of that name.
    if plan == "unknown" {
        return None;
    }
    // Anthropic renamed these; Claude Code still stores the old tiers.
    if agent == CLAUDE_CODE_AGENT_ID {
        match plan.as_str() {
            "max_5x" => return Some("Max".to_string()),
            "max_20x" => return Some("Ultra".to_string()),
            _ => {}
        }
    }
    let words: Vec<String> = plan
        .split(|character: char| character.is_whitespace() || matches!(character, '_' | '-'))
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word == "chatgpt" {
                return "ChatGPT".to_string();
            }
            let mut characters = word.chars();
            characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect())
                .unwrap_or_default()
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

#[cfg(test)]
#[path = "usage_formats_tests.rs"]
mod tests;
