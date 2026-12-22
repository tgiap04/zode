//! List prices of the models the agents use, for an estimate of what a
//! subscription's use would have cost through the API.
//!
//! In US dollars per million tokens. A model that is not listed has no price:
//! its tokens are shown and its cost is not, because a guess taken from a
//! neighbouring model has been off by a factor of ten before.
//!
//! Taken from Orca (MIT), checked by it against the vendors' price pages.

use crate::token_stats::Tokens;

#[derive(Clone, Copy)]
struct Rates {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    cache_write_1h: f64,
}

struct Price {
    model: &'static str,
    rates: Rates,
    /// Prompt size above which the whole request costs the second set.
    long: Option<(u64, Rates)>,
}

const fn claude(input: f64, output: f64, cache_read: f64) -> Rates {
    Rates {
        input,
        output,
        cache_read,
        cache_write: input * 1.25,
        cache_write_1h: input * 2.0,
    }
}

/// OpenAI bills what is written to its cache as input.
const fn openai(input: f64, cache_read: f64, output: f64) -> Rates {
    Rates {
        input,
        output,
        cache_read,
        cache_write: input,
        cache_write_1h: input,
    }
}

const fn flat(model: &'static str, rates: Rates) -> Price {
    Price {
        model,
        rates,
        long: None,
    }
}

const fn tiered(model: &'static str, rates: Rates, above: u64, long: Rates) -> Price {
    Price {
        model,
        rates,
        long: Some((above, long)),
    }
}

const OPENAI_LONG: u64 = 272_000;
const SONNET_4_LONG: Rates = claude(6.0, 22.5, 0.6);

const PRICES: &[Price] = &[
    flat("claude-fable-5-2", claude(8.0, 40.0, 0.2)),
    flat("claude-fable-5-1", claude(10.0, 50.0, 0.25)),
    flat("claude-fable-5", claude(10.0, 50.0, 1.0)),
    flat("claude-opus-5-6", claude(4.0, 20.0, 0.2)),
    flat("claude-opus-5-5", claude(4.0, 20.0, 0.2)),
    flat("claude-opus-5", claude(5.0, 25.0, 0.5)),
    flat("claude-opus-4-8", claude(5.0, 25.0, 0.5)),
    flat("claude-opus-4-7", claude(5.0, 25.0, 0.5)),
    flat("claude-opus-4-6", claude(5.0, 25.0, 0.5)),
    flat("claude-opus-4-5", claude(5.0, 25.0, 0.5)),
    flat("claude-opus-4-1", claude(15.0, 75.0, 1.5)),
    flat("claude-opus-4", claude(15.0, 75.0, 1.5)),
    flat("claude-sonnet-5-6", claude(2.0, 10.0, 0.1)),
    flat("claude-sonnet-5-5", claude(2.0, 10.0, 0.1)),
    flat("claude-sonnet-5", claude(2.0, 10.0, 0.2)),
    flat("claude-sonnet-4-6", claude(3.0, 15.0, 0.3)),
    tiered(
        "claude-sonnet-4-5",
        claude(3.0, 15.0, 0.3),
        200_000,
        SONNET_4_LONG,
    ),
    tiered(
        "claude-sonnet-4",
        claude(3.0, 15.0, 0.3),
        200_000,
        SONNET_4_LONG,
    ),
    tiered(
        "claude-haiku-5-5",
        claude(0.1, 0.5, 0.01),
        100_000,
        claude(0.5, 2.5, 0.05),
    ),
    flat("claude-haiku-4-5", claude(1.0, 5.0, 0.1)),
    flat("gpt-5", openai(1.25, 0.125, 10.0)),
    flat("gpt-5-codex", openai(1.25, 0.125, 10.0)),
    flat("gpt-5.1", openai(1.25, 0.125, 10.0)),
    flat("gpt-5.1-codex", openai(1.25, 0.125, 10.0)),
    flat("gpt-5.1-codex-max", openai(1.25, 0.125, 10.0)),
    flat("gpt-5.1-codex-mini", openai(0.25, 0.025, 2.0)),
    flat("gpt-5.2", openai(1.75, 0.175, 14.0)),
    flat("gpt-5.2-codex", openai(1.75, 0.175, 14.0)),
    flat("gpt-5.3", openai(1.75, 0.175, 14.0)),
    flat("gpt-5.3-codex", openai(1.75, 0.175, 14.0)),
    flat("gpt-5.3-codex-spark", openai(1.75, 0.175, 14.0)),
    flat("gpt-5.4-mini", openai(0.75, 0.075, 4.5)),
    flat("gpt-5.4-nano", openai(0.2, 0.02, 1.25)),
    tiered(
        "gpt-5.4",
        openai(2.5, 0.25, 15.0),
        OPENAI_LONG,
        openai(5.0, 0.5, 22.5),
    ),
    tiered(
        "gpt-5.5",
        openai(5.0, 0.5, 30.0),
        OPENAI_LONG,
        openai(10.0, 1.0, 45.0),
    ),
    tiered(
        "gpt-5.6-sol",
        openai(4.0, 0.4, 20.0),
        OPENAI_LONG,
        openai(8.0, 0.8, 30.0),
    ),
    tiered(
        "gpt-5.6-terra",
        openai(2.0, 0.2, 12.0),
        OPENAI_LONG,
        openai(4.0, 0.4, 18.0),
    ),
    tiered(
        "gpt-5.6-luna",
        openai(0.2, 0.02, 1.2),
        OPENAI_LONG,
        openai(0.4, 0.04, 1.8),
    ),
    tiered(
        "gpt-6-astra",
        openai(10.0, 1.0, 50.0),
        OPENAI_LONG,
        openai(20.0, 2.0, 75.0),
    ),
    tiered(
        "gpt-6-sol",
        openai(2.0, 0.2, 10.0),
        OPENAI_LONG,
        openai(4.0, 0.4, 15.0),
    ),
    tiered(
        "gpt-6-luna",
        openai(0.1, 0.01, 0.5),
        OPENAI_LONG,
        openai(0.2, 0.02, 0.75),
    ),
    tiered(
        "gpt-6.1-sol",
        openai(2.0, 0.1, 10.0),
        OPENAI_LONG,
        openai(4.0, 0.2, 15.0),
    ),
    tiered(
        "gpt-6.1-terra",
        openai(1.0, 0.05, 5.0),
        OPENAI_LONG,
        openai(2.0, 0.1, 7.5),
    ),
    tiered(
        "gpt-6.2-astra",
        openai(8.0, 0.4, 40.0),
        OPENAI_LONG,
        openai(16.0, 0.8, 60.0),
    ),
    tiered(
        "gpt-6.2-sol",
        openai(2.0, 0.1, 10.0),
        OPENAI_LONG,
        openai(4.0, 0.2, 15.0),
    ),
    tiered(
        "gpt-6.3-astra",
        openai(8.0, 0.4, 40.0),
        OPENAI_LONG,
        openai(16.0, 0.8, 60.0),
    ),
];

/// `model` without what does not change its price: a date stamp, the context
/// suffix and the reasoning level Codex appends.
fn price_name(model: &str) -> &str {
    let mut name = model.trim();
    name = name.split(['[', '(', '@']).next().unwrap_or(name).trim();
    for suffix in ["-latest", "-1m"] {
        name = name.strip_suffix(suffix).unwrap_or(name);
    }
    if name.starts_with("gpt-") {
        for level in ["-minimal", "-low", "-medium", "-high", "-xhigh"] {
            name = name.strip_suffix(level).unwrap_or(name);
        }
    }
    for length in [9, 11] {
        // `-20261001` and `-2026-10-01`.
        if let Some(split) = name.len().checked_sub(length)
            && name.is_char_boundary(split)
            && name[split..].starts_with("-20")
            && name[split..]
                .chars()
                .all(|ch| ch.is_ascii_digit() || ch == '-')
        {
            name = &name[..split];
        }
    }
    name
}

/// Follows the name of a model run in its fast mode, which is billed at rates
/// the list does not have.
pub(crate) const FAST: &str = " (fast)";

/// What one request cost, or `None` for a model without a known price.
pub fn cost(model: &str, tokens: &Tokens) -> Option<f64> {
    if model.ends_with(FAST) {
        return None;
    }
    let name = price_name(model);
    let price = PRICES
        .iter()
        .find(|price| price.model.eq_ignore_ascii_case(name))?;
    let prompt = tokens.input + tokens.cache_read + tokens.cache_write + tokens.cache_write_1h;
    let rates = match price.long {
        Some((above, long)) if prompt > above => long,
        _ => price.rates,
    };
    let total = tokens.input as f64 * rates.input
        + tokens.output as f64 * rates.output
        + tokens.cache_read as f64 * rates.cache_read
        + tokens.cache_write as f64 * rates.cache_write
        + tokens.cache_write_1h as f64 * rates.cache_write_1h;
    Some(total / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a price");
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn every_kind_of_token_has_its_own_rate() {
        let tokens = Tokens {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 1_000_000,
            cache_write_1h: 1_000_000,
        };
        close(
            cost("claude-opus-5-6", &tokens),
            4.0 + 20.0 + 0.2 + 5.0 + 8.0,
        );
        assert_eq!(cost("claude-opus-5-6", &Tokens::default()), Some(0.0));
    }

    #[test]
    fn a_long_request_costs_the_long_rate_from_the_first_token() {
        let at = |cache_read| Tokens {
            cache_read,
            output: 1000,
            ..Tokens::default()
        };
        close(
            cost("claude-haiku-5-5", &at(100_000)),
            (100_000.0 * 0.01 + 1000.0 * 0.5) / 1e6,
        );
        close(
            cost("claude-haiku-5-5", &at(100_001)),
            (100_001.0 * 0.05 + 1000.0 * 2.5) / 1e6,
        );
    }

    #[test]
    fn a_dated_or_suffixed_name_is_the_same_model_and_an_unknown_one_has_no_price() {
        assert_eq!(price_name("claude-haiku-4-5-20251001"), "claude-haiku-4-5");
        assert_eq!(price_name("claude-sonnet-4-5[1m]"), "claude-sonnet-4-5");
        assert_eq!(price_name("gpt-5.4-2026-03-01"), "gpt-5.4");
        assert_eq!(price_name("gpt-6.1-sol-xhigh"), "gpt-6.1-sol");
        for unknown in ["claude-opus-9", "gpt-7", "<synthetic>", "", "é"] {
            assert_eq!(cost(unknown, &Tokens::default()), None, "{unknown}");
        }
    }
}
