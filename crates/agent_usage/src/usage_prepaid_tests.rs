//! A prepaid balance, wherever it is shown.

use chrono::{DateTime, TimeDelta, Utc};
use project::AgentId;
use settings::{AgentUsageDisplay, AgentUsagePercent};

use crate::{
    Balance, DEEPSEEK_AGENT_ID, Failure, FailureKind, Money, Outcome, Prepaid, PrepaidEntry,
    Reading, SourceState, format_balance,
    usage_chip_values::overage_carries_turns,
    usage_detail::{CardBody, Extra, PrepaidBlock, card},
    usage_roster::{RowBody, RowOptions, roster_row},
};

fn money(minor: i64, currency: &'static str) -> Money {
    Money {
        minor,
        exponent: 2,
        currency: currency.into(),
    }
}

fn entry(currency: &'static str, total: i64, granted: i64, topped_up: i64) -> PrepaidEntry {
    PrepaidEntry {
        total: money(total, currency),
        granted: money(granted, currency),
        topped_up: money(topped_up, currency),
    }
}

fn prepaid(available: bool, entries: Vec<PrepaidEntry>) -> Balance {
    Balance::Prepaid(Prepaid { available, entries })
}

fn two_currencies(available: bool) -> Balance {
    prepaid(
        available,
        vec![entry("USD", 1450, 100, 250), entry("CNY", 8880, 0, 8880)],
    )
}

fn fetched() -> DateTime<Utc> {
    DateTime::from_timestamp(1_780_000_000, 0).unwrap()
}

fn read(balance: Balance) -> SourceState {
    let mut source = SourceState::new_absent(AgentId::new(DEEPSEEK_AGENT_ID));
    source.apply(
        Outcome::Windows(Reading {
            windows: Vec::new(),
            plan: None,
            balance: Some(balance),
            ..Default::default()
        }),
        fetched(),
    );
    source
}

fn row_body(source: &SourceState, display: AgentUsageDisplay) -> RowBody {
    let options = RowOptions {
        display,
        percent: AgentUsagePercent::Used,
        now: fetched(),
    };
    roster_row(source, &options).body
}

#[test]
fn the_short_form_states_each_currency_s_total() {
    assert_eq!(
        format_balance(&two_currencies(true)).as_deref(),
        Some("$14.50 · CN¥88.80")
    );
    assert_eq!(
        format_balance(&prepaid(false, Vec::new())).as_deref(),
        Some("—")
    );
    assert_eq!(
        row_body(&read(two_currencies(true)), AgentUsageDisplay::Compact),
        RowBody::Balance("$14.50 · CN¥88.80".to_string())
    );
}

#[test]
fn the_detailed_row_adds_where_the_money_came_from_and_says_when_it_runs_short() {
    let detailed = |balance| row_body(&read(balance), AgentUsageDisplay::Detailed);
    let text = |text: &str| RowBody::Balance(text.to_string());

    // A split of one part says nothing the total does not.
    assert_eq!(
        detailed(two_currencies(true)),
        text("$14.50 ($2.50 topped up · $1.00 granted)   CN¥88.80")
    );
    assert_eq!(
        detailed(prepaid(false, vec![entry("USD", -5, 0, 0)])),
        text("-$0.05   Insufficient balance")
    );
    assert_eq!(
        detailed(prepaid(true, Vec::new())),
        text("No balance reported")
    );
    assert_eq!(
        detailed(prepaid(false, Vec::new())),
        text("Insufficient balance for API calls")
    );
}

#[test]
fn the_card_gives_each_currency_its_own_block() {
    let body = |balance| card(&read(balance), false, AgentUsagePercent::Used, fetched()).body;
    let block = |title: &str, total: &str, topped_up: &str, granted: &str| PrepaidBlock {
        title: title.to_string(),
        total: total.to_string(),
        topped_up: topped_up.to_string(),
        granted: granted.to_string(),
    };
    let extra = |body| match body {
        CardBody::Numbers { extra, .. } => extra,
        other => panic!("{other:?}"),
    };

    assert_eq!(
        extra(body(two_currencies(false))),
        Some(Extra::Prepaid {
            blocks: vec![
                block(
                    "Balance (USD)",
                    "$14.50",
                    "Topped up $2.50",
                    "Granted $1.00"
                ),
                block(
                    "Balance (CNY)",
                    "CN¥88.80",
                    "Topped up CN¥88.80",
                    "Granted CN¥0.00"
                ),
            ],
            notice: Some("Insufficient balance for API calls"),
        })
    );
    assert_eq!(
        extra(body(prepaid(true, vec![entry("USD", 100, 0, 100)]))),
        Some(Extra::Prepaid {
            blocks: vec![block(
                "Balance",
                "$1.00",
                "Topped up $1.00",
                "Granted $0.00"
            )],
            notice: None,
        })
    );
    assert_eq!(
        extra(body(prepaid(true, Vec::new()))),
        Some(Extra::Line {
            title: "Balance",
            line: "No balance reported".to_string(),
        })
    );
}

#[test]
fn money_counts_as_left_only_while_the_account_can_pay() {
    assert!(overage_carries_turns(Some(&two_currencies(true))));
    assert!(!overage_carries_turns(Some(&two_currencies(false))));
    assert!(!overage_carries_turns(Some(&prepaid(
        true,
        vec![entry("USD", 0, 0, 0)]
    ))));
}

/// The balance is all such an account shows, so a read that fails keeps it for
/// as long as numbers would be kept.
#[test]
fn a_failed_read_keeps_the_balance_for_a_while() {
    let mut source = read(two_currencies(true));
    let failed = || Outcome::Keep(Failure::new(FailureKind::Network, "x"));

    source.apply(failed(), fetched() + TimeDelta::minutes(29));
    assert_eq!(source.balance, Some(two_currencies(true)));

    source.apply(failed(), fetched() + TimeDelta::minutes(31));
    assert_eq!(source.balance, None);
}
