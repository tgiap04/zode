use chrono::NaiveDate;
use project::{CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX};

use super::*;
use crate::Credits;

fn money(minor: i64, exponent: u8, currency: &str) -> Money {
    Money {
        minor,
        exponent,
        currency: currency.to_string().into(),
    }
}

#[test]
fn money_is_written_with_its_currency_s_own_decimals() {
    for (amount, expected) in [
        (money(420, 2, "USD"), "$4.20"),
        (money(420, 2, ""), "$4.20"),
        (money(1250, 2, "CNY"), "CN¥12.50"),
        (money(5_000_000, 2, "IDR"), "IDR\u{a0}50,000"),
        (money(150, 2, "HUF"), "HUF\u{a0}2"),
        (money(123_456, 2, "PHP"), "₱1,234.56"),
        (money(123_456, 2, "XAF"), "FCFA\u{a0}1,235"),
        (money(123_456, 2, "XOF"), "F\u{202f}CFA\u{a0}1,235"),
        (money(123_456, 2, "XPF"), "CFPF\u{a0}1,235"),
        (money(-420, 2, "XCD"), "-EC$4.20"),
        (money(420, 2, "XCG"), "Cg.\u{a0}4.20"),
        (money(5, 0, "USD"), "$5.00"),
        (money(4205, 3, "usd"), "$4.21"),
        (money(1234, 0, "JPY"), "¥1,234"),
        (money(123_450, 2, "JPY"), "¥1,235"),
        (money(4205, 3, "KWD"), "KWD\u{a0}4.205"),
        (money(0, 2, "EUR"), "€0.00"),
        (money(-420, 2, "GBP"), "-£4.20"),
        (money(123_456_789, 2, "USD"), "$1,234,567.89"),
        (money(420, 2, "CHF"), "CHF\u{a0}4.20"),
        (money(420, 2, "points"), "points 4.20"),
        (money(i64::MAX, 6, "USD"), "$9,223,372,036,854.78"),
        (money(i64::MIN, 0, "USD"), "-$9,223,372,036,854,775,808.00"),
    ] {
        assert_eq!(format_money(&amount), expected, "{amount:?}");
    }
}

fn credits(balance: Option<&str>, unlimited: bool) -> Balance {
    Balance::Credits(Credits {
        balance: balance.map(|balance| balance.to_string().into()),
        unlimited,
    })
}

#[test]
fn what_is_left_is_stated_as_a_balance_a_count_or_no_limit() {
    for (balance, expected) in [
        (credits(Some("40"), false), Some("40 credits")),
        (credits(Some("1.2"), false), Some("1 credit")),
        (credits(Some("40.5"), false), Some("41 credits")),
        (credits(Some("0"), false), Some("0 credits")),
        (credits(Some("1234567"), false), Some("1,234,567 credits")),
        (
            credits(Some("99999999999999999999999.9"), false),
            Some("100,000,000,000,000,000,000,000 credits"),
        ),
        (credits(Some("40"), true), Some("Unlimited")),
        (credits(None, true), Some("Unlimited")),
        (credits(None, false), None),
        (credits(Some("lots"), false), None),
        // An unlimited seat states no balance, as Orca draws none.
        (Balance::Unlimited, None),
        (Balance::Money(money(500, 2, "USD")), Some("$5.00 bal")),
        (
            Balance::Spend {
                spent: None,
                limit: money(5000, 2, "USD"),
                percent: None,
                balance: Some(money(500, 2, "USD")),
            },
            Some("$5.00 bal"),
        ),
        (
            Balance::Spend {
                spent: Some(money(1, 2, "USD")),
                limit: money(5000, 2, "USD"),
                percent: Some(0),
                balance: None,
            },
            None,
        ),
    ] {
        assert_eq!(format_balance(&balance).as_deref(), expected, "{balance:?}");
    }
}

#[test]
fn tokens_are_shortened_as_orca_shortens_them() {
    for (tokens, expected) in [
        (0, "0"),
        (981, "981"),
        (1_000, "1k"),
        (18_600, "18.6k"),
        (981_400, "981.4k"),
        (999_949, "999.9k"),
        (999_960, "1M"),
        (1_000_000, "1M"),
        (1_234_567, "1.2M"),
        (u64::MAX, "18446744073709.6M"),
    ] {
        assert_eq!(format_token_count(tokens), expected, "{tokens}");
    }
}

fn spend(micros: Option<i64>, partly_unpriced: bool, tokens: u64) -> ApiSpend {
    ApiSpend {
        day: NaiveDate::default(),
        cost: micros.map(|minor| money(minor, 6, "USD")),
        partly_unpriced,
        tokens,
        prices_known: true,
    }
}

#[test]
fn an_estimate_is_rounded_at_the_chip_s_boundaries() {
    for (micros, expected) in [
        (4_000, "<$0.01"),
        (5_000, "~$0.01"),
        (4_200_000, "~$4.20"),
        (99_994_000, "~$99.99"),
        (99_996_000, "~$100"),
        (999_490_000, "~$999"),
        (999_500_000, "~$1.0k"),
        (1_234_000_000, "~$1.2k"),
        (12_345_000_000, "~$12.3k"),
        (1_234_567_000_000, "~$1,234.6k"),
    ] {
        let shown = format_api_spend(&spend(Some(micros), false, 1));
        assert_eq!(shown.amount, expected, "{micros}");
        assert_eq!((shown.tokens, shown.idle), (false, false));
    }
}

#[test]
fn a_lower_bound_is_marked_only_when_part_of_today_has_no_price() {
    assert_eq!(
        format_api_spend(&spend(Some(4_200_000), true, 1)).amount,
        "~$4.20+"
    );
    assert_eq!(
        format_api_spend(&spend(Some(1_000), true, 1)).amount,
        "<$0.01+"
    );
}

#[test]
fn an_estimate_falls_back_to_tokens_and_to_nothing_used() {
    let unpriced = format_api_spend(&spend(None, false, 1_234_567));
    assert_eq!(
        (unpriced.amount.as_str(), unpriced.tokens, unpriced.idle),
        ("1.2M", true, false)
    );
    assert_eq!(unpriced.today(), "1.2M tok today");

    let idle = format_api_spend(&spend(None, false, 0));
    assert_eq!(
        (idle.amount.as_str(), idle.tokens, idle.idle),
        ("$0", false, true)
    );
    assert_eq!(idle.today(), "$0 today");

    let unpriceable = format_api_spend(&ApiSpend {
        prices_known: false,
        ..spend(None, false, 0)
    });
    assert_eq!(
        (unpriceable.amount.as_str(), unpriceable.tokens),
        ("0", true)
    );
    assert_eq!(
        format_api_spend(&spend(Some(4_200_000), false, 9)).today(),
        "~$4.20 today"
    );
}

#[test]
fn a_plan_is_title_cased_and_an_unknown_one_is_no_plan() {
    for (agent, raw, expected) in [
        (CLAUDE, "max_5x", Some("Max")),
        (CLAUDE, "max_20x", Some("Ultra")),
        (CLAUDE, " MAX_20X ", Some("Ultra")),
        (CLAUDE, "max", Some("Max")),
        (CODEX, "max_20x", Some("Max 20x")),
        (CODEX, "pro", Some("Pro")),
        (CODEX, "self_serve_business", Some("Self Serve Business")),
        (CODEX, "chatgpt-plus", Some("ChatGPT Plus")),
        (CODEX, "Pro+", Some("Pro+")),
        (CODEX, "unknown", None),
        (CODEX, "Unknown", None),
        (CODEX, "", None),
        (CODEX, "  ", None),
        (CODEX, "_", None),
    ] {
        assert_eq!(
            plan_label(agent, raw).as_deref(),
            expected,
            "{agent} {raw:?}"
        );
    }
}

/// Orca's list: what `en-US` writes with no decimals, which is not what the
/// amounts are counted in.
#[test]
fn a_currency_written_with_no_decimals_in_us_english_has_none() {
    for code in [
        "AFN", "ALL", "BIF", "CLP", "COP", "DJF", "GNF", "HUF", "IDR", "IQD", "IRR", "ISK", "JPY",
        "KMF", "KPW", "KRW", "LAK", "LBP", "MGA", "MMK", "PKR", "PYG", "RWF", "SLL", "SOS", "SYP",
        "UGX", "VND", "VUV", "XAF", "XOF", "XPF", "YER",
    ] {
        let shown = format_money(&money(100, 2, code));
        assert!(
            !shown.contains('.') && shown.ends_with('1'),
            "{code}: {shown}"
        );
    }
}

/// L6
#[test]
fn a_cost_too_small_to_count_still_reads_as_under_a_cent() {
    let spent = agent_toolkit::token_stats::Spent {
        requests: 1,
        tokens: agent_toolkit::token_stats::Tokens {
            output: 1,
            ..Default::default()
        },
        cost: 0.000_000_1,
        unpriced: 0,
    };
    let spend = ApiSpend::of(&spent, NaiveDate::default());
    assert_eq!(format_api_spend(&spend).amount, "<$0.01");
}
