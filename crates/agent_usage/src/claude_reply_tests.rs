use serde_json::{Value, json};

use super::*;
use crate::{Money, claude::parse_reading, claude_credits::balance, usage_balance::Balance};

fn money(minor: i64, currency: &str) -> Money {
    Money {
        minor,
        exponent: 2,
        currency: currency.to_string().into(),
    }
}

fn spend(value: Value) -> Option<Balance> {
    balance(&json!({ "spend": value }))
}

fn extra_usage(value: Value) -> Option<Balance> {
    balance(&json!({ "extra_usage": value }))
}

fn amount(minor: Value) -> Value {
    json!({"amount_minor": minor, "currency": "USD", "exponent": 2})
}

#[test]
fn a_spend_with_a_limit_gives_what_was_spent_of_it() {
    let reply = json!({
        "enabled": true,
        "used": {"amount_minor": 1250, "currency": "EUR", "exponent": 2},
        "limit": {"amount_minor": 5000, "currency": "EUR", "exponent": 2},
    });
    assert_eq!(
        spend(reply),
        Some(Balance::Spend {
            spent: Some(money(1250, "EUR")),
            limit: money(5000, "EUR"),
            percent: Some(25),
            balance: None,
        })
    );
}

#[test]
fn a_spend_takes_its_stated_percentage_its_cap_and_its_prepaid_balance() {
    let reply = json!({
        "enabled": true,
        "used": amount(json!(100)),
        "limit": null,
        "cap": {"money": amount(json!(20000))},
        "percent": 140,
        "balance": 12.5,
    });
    assert_eq!(
        spend(reply),
        Some(Balance::Spend {
            spent: Some(money(100, "USD")),
            limit: money(20000, "USD"),
            percent: Some(100),
            balance: Some(money(1250, "USD")),
        })
    );
}

#[test]
fn a_spend_with_only_a_balance_is_money_left() {
    assert_eq!(
        spend(json!({"enabled": true, "balance": amount(json!(420))})),
        Some(Balance::Money(money(420, "USD")))
    );
}

#[test]
fn a_switched_off_spend_gives_nothing_and_does_not_fall_back() {
    let reply = json!({
        "spend": {"enabled": false, "limit": amount(json!(5000))},
        "extra_usage": {"is_enabled": true, "monthly_limit": 5000, "used_credits": 1},
    });
    assert_eq!(balance(&reply), None);
    assert_eq!(spend(json!({"limit": amount(json!(5000))})), None);
}

#[test]
fn a_spend_that_states_no_money_leaves_it_to_extra_usage() {
    let reply = json!({
        "spend": {"percent": 4, "enabled": true},
        "extra_usage": {
            "is_enabled": true, "monthly_limit": 5000, "used_credits": 4000,
            "utilization": 0.8, "currency": "GBP",
        },
    });
    assert_eq!(
        balance(&reply),
        Some(Balance::Spend {
            spent: Some(money(4000, "GBP")),
            limit: money(5000, "GBP"),
            // From the amounts: `utilization` has been seen as a fraction.
            percent: Some(80),
            balance: None,
        })
    );
}

#[test]
fn extra_usage_follows_its_decimal_places_and_needs_a_limit_and_to_be_on() {
    assert_eq!(
        extra_usage(json!({
            "is_enabled": true, "monthly_limit": 50, "decimal_places": 0,
            "utilization": 12.4, "currency": "  ",
        })),
        Some(Balance::Spend {
            spent: None,
            limit: Money {
                minor: 50,
                exponent: 0,
                currency: "USD".into()
            },
            percent: Some(12),
            balance: None,
        })
    );
    for off in [
        json!({"is_enabled": false, "monthly_limit": 50}),
        json!({"monthly_limit": 50}),
        json!({"is_enabled": true, "monthly_limit": null, "used_credits": 5}),
        json!({"is_enabled": true, "monthly_limit": 50, "decimal_places": 7}),
    ] {
        assert_eq!(extra_usage(off.clone()), None, "{off}");
    }
}

#[test]
fn a_limit_of_nothing_has_no_percentage_of_its_own() {
    let reply = json!({"enabled": true, "used": amount(json!(1)), "limit": amount(json!(0))});
    let Some(Balance::Spend { percent, limit, .. }) = spend(reply) else {
        panic!("a limit of nothing is still a limit");
    };
    assert_eq!((percent, limit.minor), (None, 0));
}

#[test]
fn amounts_that_are_missing_negative_huge_or_malformed_are_never_guessed() {
    let limit_of = |minor: Value| match spend(json!({"enabled": true, "limit": amount(minor)})) {
        Some(Balance::Spend { limit, .. }) => Some(limit.minor),
        _ => None,
    };
    assert_eq!(limit_of(json!(0)), Some(0));
    assert_eq!(limit_of(json!(-500)), Some(-500));
    assert_eq!(limit_of(json!(i64::MAX)), Some(i64::MAX));
    for unreadable in [
        json!(u64::MAX),
        json!(1e300),
        json!("5000"),
        json!(null),
        json!([5000]),
    ] {
        assert_eq!(limit_of(unreadable.clone()), None, "{unreadable}");
    }
    for shape in [
        json!(null),
        json!("on"),
        json!([]),
        json!({"enabled": true}),
        json!({"enabled": true, "limit": 5000}),
        json!({"enabled": true, "limit": {"amount_minor": 5, "exponent": 9}}),
    ] {
        assert_eq!(spend(shape.clone()), None, "{shape}");
    }
}

#[test]
fn money_nobody_expected_does_not_cost_the_windows() {
    let reading = parse_reading(
        r#"{"spend": "soon", "extra_usage": 7, "five_hour": [], "fable_weekly": "x",
            "limits": [{"kind": "session", "percent": 3}]}"#,
    )
    .expect("a reply whose windows can be read");
    assert_eq!(reading.windows.len(), 1);
    assert_eq!(reading.balance, None);
}

#[test]
fn a_reply_carries_its_money_beside_its_windows() {
    let reading = parse_reading(
        r#"{"limits": [{"kind": "session", "percent": 3}],
            "extra_usage": {"is_enabled": true, "monthly_limit": 5000, "used_credits": 5000}}"#,
    )
    .expect("a reply");
    assert!(matches!(
        reading.balance,
        Some(Balance::Spend {
            percent: Some(100),
            ..
        })
    ));
}

/// Each window as its kind, label and percentage.
fn windows(reply: Value) -> Vec<(WindowKind, Option<String>, u8)> {
    parse_reading(&reply.to_string())
        .expect("a reply")
        .windows
        .into_iter()
        .map(|window| {
            (
                window.kind,
                window.label.map(|label| label.to_string()),
                window.percent,
            )
        })
        .collect()
}

const MONTH: WindowKind = WindowKind::Span(std::time::Duration::from_secs(43_200 * 60));

fn fable(percent: u8) -> (WindowKind, Option<String>, u8) {
    (WindowKind::Weekly, Some("Fable".to_string()), percent)
}

#[test]
fn the_fable_week_is_found_by_each_of_its_names() {
    for name in ["fable_weekly", "fable_seven_day", "seven_day_fable"] {
        assert_eq!(
            windows(json!({ name: {"utilization": 41.6} })),
            [fable(42)],
            "{name}"
        );
        assert_eq!(
            windows(json!({ name: {"used_percentage": 250} })),
            [fable(100)],
            "{name}"
        );
    }
    assert_eq!(
        windows(json!({
            "fable_weekly": {"utilization": 1}, "fable_seven_day": {"utilization": 2},
        })),
        [fable(1)],
        "the first name wins"
    );
}

#[test]
fn the_fable_week_of_the_limits_is_not_said_twice() {
    let reply = json!({
        "limits": [{"kind": "weekly_scoped", "percent": 7,
                    "scope": {"model": {"display_name": " FABLE "}}}],
        "fable_weekly": {"utilization": 90},
    });
    assert_eq!(
        windows(reply),
        [(WindowKind::Weekly, Some(" FABLE ".to_string()), 7)]
    );
}

#[test]
fn the_older_shape_fills_only_what_the_limits_leave_out() {
    let reply = json!({
        "five_hour": {"utilization": 53.0, "resets_at": "2026-12-25T12:00:00Z"},
        "seven_day": {"used_percentage": 10.0, "resets_at": 1_798_000_000},
    });
    let reading = parse_reading(&reply.to_string()).expect("a reply");
    assert_eq!(
        reading
            .windows
            .iter()
            .map(|window| (
                window.kind,
                window.percent,
                window.resets_at.map(|at| at.timestamp())
            ))
            .collect::<Vec<_>>(),
        [
            (WindowKind::Session, 53, Some(1_798_200_000)),
            (WindowKind::Weekly, 10, Some(1_798_000_000)),
        ]
    );

    let reply = json!({
        "limits": [
            {"kind": "weekly_all", "percent": 11},
            {"kind": "weekly_scoped", "percent": 2, "scope": {"model": {"display_name": "Opus"}}},
        ],
        "five_hour": {"utilization": 5, "resets_at": 1_798_000_000_000_i64},
        "seven_day": {"utilization": 99},
    });
    assert_eq!(
        windows(reply),
        [
            (WindowKind::Session, None, 5),
            (WindowKind::Weekly, None, 11),
            (WindowKind::Weekly, Some("Opus".to_string()), 2),
        ]
    );
}

#[test]
fn a_monthly_spend_window_stands_only_where_there_is_no_session_and_no_week() {
    let spend = json!({"enabled": false, "percent": 37, "limit": amount(json!(5000))});
    assert_eq!(windows(json!({ "spend": spend })), [(MONTH, None, 37)]);
    assert_eq!(
        windows(json!({ "spend": spend, "fable_weekly": {"utilization": 1} })),
        [fable(1), (MONTH, None, 37)],
        "a model's week is not the plan's"
    );
    for plan_window in ["five_hour", "seven_day"] {
        let reply = json!({ "spend": spend, plan_window: {"utilization": 1} });
        assert!(
            windows(reply).iter().all(|(kind, ..)| *kind != MONTH),
            "{plan_window}"
        );
    }
}

#[test]
fn a_monthly_spend_window_needs_a_limit_above_nothing() {
    for spend in [
        json!({"percent": 37, "limit": amount(json!(0))}),
        json!({"percent": 37, "balance": 5}),
        json!({"limit": amount(json!(5000))}),
    ] {
        assert_eq!(windows(json!({ "spend": spend })), [], "{spend}");
    }
    // The newer shape states only a balance, so the older one gives the cap.
    assert_eq!(
        windows(json!({
            "spend": {"balance": 5},
            "extra_usage": {"monthly_limit": 200, "used_credits": 50},
        })),
        [(MONTH, None, 25)]
    );
}

/// H1: an odd `limits`, or an odd row in it, costs that and nothing else.
#[test]
fn an_odd_row_costs_itself_and_never_the_reply() {
    let percents = |limits: Value| {
        let body = json!({ "limits": limits }).to_string();
        parse_reading(&body)
            .expect("a reply")
            .windows
            .iter()
            .map(|window| window.percent)
            .collect::<Vec<_>>()
    };
    for limits in [json!(null), json!({}), json!("none"), json!(7)] {
        assert_eq!(percents(limits.clone()), Vec::<u8>::new(), "{limits}");
    }
    let good = json!({"kind": "session", "percent": 12});
    for (row, expected) in [
        (json!({"kind": "weekly_all", "percent": 41.5}), vec![42, 12]),
        (json!({"kind": "weekly_all", "percent": 300}), vec![100, 12]),
        (json!({"kind": "weekly_all", "percent": "41"}), vec![12]),
        (json!({"kind": 3, "percent": 5}), vec![5, 12]),
        (
            json!({"kind": "weekly_all", "percent": 5, "scope": "all"}),
            vec![5, 12],
        ),
        (json!(null), vec![12]),
        (json!("row"), vec![12]),
    ] {
        assert_eq!(percents(json!([row, good])), expected, "{row}");
    }

    let body = json!({"limits": [
        {"kind": "session", "percent": 12, "resets_at": 1_800_000_000},
        {"kind": "weekly_all", "percent": 13, "resets_at": "2027-01-15T08:00:00Z"},
        {"kind": "weekly_scoped", "percent": 14, "resets_at": {}},
    ]})
    .to_string();
    let resets: Vec<_> = parse_reading(&body)
        .expect("a reply")
        .windows
        .iter()
        .map(|window| window.resets_at.map(|at| at.timestamp()))
        .collect();
    assert_eq!(resets, [Some(1_800_000_000), Some(1_800_000_000), None]);
}

/// H1: the seat with no plan windows, which the spend cap is for.
#[test]
fn a_reply_with_null_limits_still_gives_its_spend_cap_and_credits() {
    let body =
        r#"{"limits":null,"spend":{"enabled":true,"percent":37,"limit":{"amount_minor":5000}}}"#;
    let reading = parse_reading(body).expect("a reply");
    let percents: Vec<_> = reading
        .windows
        .iter()
        .map(|window| window.percent)
        .collect();
    assert_eq!(percents, [37]);
    assert!(
        matches!(reading.balance, Some(Balance::Spend { .. })),
        "{:?}",
        reading.balance
    );
}

/// L1, L2: an amount is read from its own digits, fraction or exponent and all.
#[test]
fn an_amount_with_a_fraction_or_an_exponent_is_read_as_written() {
    let written = |amount: Value, exponent: u8| {
        let reply = json!({"spend": {"enabled": true, "limit": {
            "amount_minor": amount, "exponent": exponent, "currency": "USD"
        }}});
        match balance(&reply) {
            Some(Balance::Spend { limit, .. }) => Some(crate::format_money(&limit)),
            _ => None,
        }
    };
    assert_eq!(written(json!(4.2), 0).as_deref(), Some("$4.20"));
    assert_eq!(written(json!(4.2), 2).as_deref(), Some("$0.04"));
    assert_eq!(written(json!(1e3), 0).as_deref(), Some("$1,000.00"));

    let left = |number: &str| {
        let body = format!(r#"{{"spend":{{"enabled":true,"balance":{number}}}}}"#);
        let reply: Value = serde_json::from_str(&body).expect("json");
        balance(&reply).and_then(|balance| crate::format_balance(&balance))
    };
    assert_eq!(left("0.000001").as_deref(), Some("$0.00 bal"));
    assert_eq!(
        left("1e16").as_deref(),
        Some("$10,000,000,000,000,000.00 bal")
    );
    assert_eq!(left("1.25e1").as_deref(), Some("$12.50 bal"));
    assert_eq!(left("1e30"), None, "out of range");
}

/// L7: only the scoped week of that name stands for the older field.
#[test]
fn only_a_scoped_week_named_fable_hides_the_older_field() {
    let fables = |kind: &str| {
        let body = json!({
            "limits": [{"kind": kind, "percent": 7,
                        "scope": {"model": {"display_name": "Fable"}}}],
            "fable_weekly": {"utilization": 9},
        })
        .to_string();
        parse_reading(&body)
            .expect("a reply")
            .windows
            .iter()
            .map(|window| window.percent)
            .collect::<Vec<_>>()
    };
    assert_eq!(fables("weekly_scoped"), [7]);
    assert_eq!(fables("weekly_all"), [7, 9]);
    assert_eq!(fables("session"), [7, 9]);
}

/// L8: a spend cap that is used up is the account used up.
#[test]
fn a_spend_cap_at_the_limit_is_a_spent_account() {
    let body = json!({"spend": {"enabled": true, "percent": 100,
                                "limit": {"amount_minor": 5000}}})
    .to_string();
    let reading = parse_reading(&body).expect("a reply");
    let quota = crate::account_switch::quota(&reading.windows).expect("a quota");
    assert!(quota.exhausted(chrono::Utc::now()), "{quota:?}");
}

/// It is shown as 100 and is not the end of the account.
#[test]
fn a_share_that_only_rounds_to_all_of_it_is_not_spent() {
    for (stated, spent) in [(99.4, false), (99.5, false), (99.99, false), (100.0, true)] {
        for reply in [
            json!({"limits": [{"kind": "weekly_all", "percent": stated}]}),
            json!({"seven_day": {"utilization": stated}}),
        ] {
            let windows = parse_reading(&reply.to_string()).expect("a reply").windows;
            let quota = crate::account_switch::quota(&windows).expect("a window");
            assert_eq!(
                quota.exhausted(chrono::Utc::now()),
                spent,
                "{stated}: {reply}"
            );
        }
    }
    assert_eq!(
        windows(json!({"limits": [{"kind": "weekly_all", "percent": 99.5}]})),
        [(WindowKind::Weekly, None, 100)]
    );
}

/// The same of the monthly spend cap, whether its share is worked out or stated.
#[test]
fn a_spend_cap_not_quite_reached_is_not_spent() {
    for (spent, exhausted) in [(4_980, false), (4_999, false), (5_000, true), (5_100, true)] {
        for reply in [
            json!({"spend": {"enabled": true, "used": {"amount_minor": spent},
                             "limit": {"amount_minor": 5_000}}}),
            json!({"extra_usage": {"is_enabled": true, "monthly_limit": 5_000,
                                   "used_credits": spent}}),
            json!({"spend": {"enabled": true, "percent": f64::from(spent) / 50.,
                             "limit": {"amount_minor": 5_000}}}),
        ] {
            let windows = parse_reading(&reply.to_string()).expect("a reply").windows;
            let quota = crate::account_switch::quota(&windows).expect("a window");
            assert_eq!(
                quota.exhausted(chrono::Utc::now()),
                exhausted,
                "{spent}: {reply}"
            );
        }
    }
}
