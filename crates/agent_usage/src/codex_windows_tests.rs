use serde_json::json;

use super::*;

fn raw(used_percent: f64, minutes: Option<u64>) -> Option<Raw> {
    Some(Raw {
        used_percent,
        minutes,
        resets_at: Some(1_800_000_000),
    })
}

fn slots(primary: Option<Raw>, secondary: Option<Raw>) -> [Option<(u8, WindowKind)>; 2] {
    let (session, weekly) = windows(primary, secondary, None);
    [session, weekly].map(|window| window.map(|window| (window.percent, window.kind)))
}

fn span(minutes: u64) -> WindowKind {
    WindowKind::Span(Duration::from_secs(minutes * 60))
}

#[test]
fn a_window_is_named_by_its_length_give_or_take_a_minute() {
    for (minutes, kind) in [
        (299, WindowKind::Session),
        (300, WindowKind::Session),
        (301, WindowKind::Session),
        (10_079, WindowKind::Weekly),
        (10_080, WindowKind::Weekly),
        (10_081, WindowKind::Weekly),
    ] {
        let expected = match kind {
            WindowKind::Session => [Some((10, kind)), None],
            _ => [None, Some((10, kind))],
        };
        assert_eq!(slots(raw(10.0, Some(minutes)), None), expected, "{minutes}");
    }
    for minutes in [298, 302, 10_078, 10_082, 43_200] {
        assert_eq!(
            slots(raw(10.0, Some(minutes)), None),
            [Some((10, span(minutes))), None],
            "{minutes} is neither, so it keeps its own length"
        );
    }
}

#[test]
fn the_length_outranks_the_position() {
    assert_eq!(
        slots(raw(8.0, Some(10_080)), raw(42.0, Some(300))),
        [
            Some((42, WindowKind::Session)),
            Some((8, WindowKind::Weekly))
        ]
    );
}

#[test]
fn a_window_of_no_known_length_takes_its_position() {
    assert_eq!(
        slots(raw(42.0, None), raw(8.0, None)),
        [
            Some((42, WindowKind::Session)),
            Some((8, WindowKind::Weekly))
        ]
    );
    assert_eq!(
        slots(None, raw(8.0, Some(0))),
        [None, Some((8, WindowKind::Weekly))]
    );
    // The first is the week, so a second of no known length has no place.
    assert_eq!(
        slots(raw(8.0, Some(10_080)), raw(42.0, None)),
        [None, Some((8, WindowKind::Weekly))]
    );
}

#[test]
fn a_percentage_is_rounded_clamped_and_must_be_a_number() {
    let percent = |used: f64| slots(raw(used, None), None)[0].map(|(percent, _)| percent);
    assert_eq!(percent(7.5), Some(8));
    assert_eq!(percent(250.0), Some(100));
    assert_eq!(percent(-4.0), Some(0));
    assert_eq!(percent(f64::NAN), None);
    assert_eq!(percent(f64::INFINITY), None);
}

#[test]
fn a_reset_of_zero_is_no_reset() {
    let (session, _) = windows(
        Some(Raw {
            used_percent: 1.0,
            minutes: None,
            resets_at: Some(0),
        }),
        None,
        None,
    );
    assert_eq!(session.map(|window| window.resets_at), Some(None));
}

#[test]
fn a_spend_cap_is_a_month_of_what_has_been_used() {
    let window = monthly(Some(30.0), Some(1_800_000_000), None).expect("a window");
    assert_eq!(window.percent, 70);
    assert_eq!(window.kind, span(43_200));
    assert_eq!(
        window.resets_at.map(|at| at.timestamp()),
        Some(1_800_000_000)
    );
    assert_eq!(monthly(None, Some(1_800_000_000), None), None);
}

#[test]
fn a_plan_the_server_does_not_know_is_no_plan() {
    assert_eq!(plan(Some(&json!("pro"))), Some("pro".into()));
    for name in [json!("unknown"), json!("Unknown"), json!(" "), json!(3)] {
        assert_eq!(plan(Some(&name)), None, "{name}");
    }
    assert_eq!(plan(None), None);
}

#[test]
fn credits_are_kept_in_the_digits_the_server_sent() {
    let kept = |has, unlimited, balance: serde_json::Value| {
        credits(has, unlimited, Some(&balance)).map(|credits| {
            (
                credits.balance.map(|balance| balance.to_string()),
                credits.unlimited,
            )
        })
    };
    let balance = |text: &str| Some((Some(text.to_string()), false));
    assert_eq!(kept(true, false, json!("12.50")), balance("12.50"));
    assert_eq!(kept(true, false, json!(7)), balance("7"));
    assert_eq!(kept(true, false, json!("-3")), balance("0"));
    assert_eq!(kept(true, false, json!("1e3")), balance("1000"));
    assert_eq!(kept(true, false, json!("2.5E-1")), balance("0.25"));
    assert_eq!(kept(true, false, json!("-1e3")), balance("0"));
    assert_eq!(kept(true, false, json!("1e3000")), None);
    assert_eq!(kept(true, false, json!("lots")), None);
    assert_eq!(kept(true, false, json!("")), None);
    assert_eq!(kept(true, false, json!(null)), None);
    assert_eq!(kept(false, false, json!("12")), None, "never bought any");
    assert_eq!(kept(false, true, json!(null)), Some((None, true)));
}

fn window(percent: u8, kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: None,
        label: None,
        kind,
        short_of_full: false,
    }
}

fn complete() -> Answer {
    Answer {
        session: Some(window(10, WindowKind::Session)),
        weekly: None,
        monthly: None,
        plan: Some("plus".into()),
        credits: Some(None),
        resets: None,
    }
}

#[test]
fn only_a_reply_with_no_session_and_no_month_lacks_something() {
    assert!(!complete().lacks_something());
    for answer in [
        Answer {
            plan: None,
            ..complete()
        },
        Answer {
            credits: None,
            ..complete()
        },
        Answer {
            session: None,
            monthly: Some(window(10, span(43_200))),
            plan: None,
            ..complete()
        },
    ] {
        assert!(!answer.lacks_something(), "{answer:?}");
    }
    for answer in [
        Answer {
            session: None,
            weekly: Some(window(10, WindowKind::Weekly)),
            ..complete()
        },
        Answer::default(),
    ] {
        assert!(answer.lacks_something(), "{answer:?}");
    }
}

fn endpoint() -> Answer {
    Answer {
        session: Some(window(90, WindowKind::Session)),
        weekly: Some(window(80, WindowKind::Weekly)),
        monthly: Some(window(70, span(43_200))),
        plan: Some("pro".into()),
        credits: Some(Some(Credits {
            balance: Some("5".into()),
            unlimited: false,
        })),
        resets: None,
    }
}

#[test]
fn a_supplement_fills_only_what_is_missing() {
    let mut answer = Answer {
        plan: None,
        credits: None,
        ..complete()
    };
    answer.supplement(endpoint());
    assert_eq!(
        answer,
        Answer {
            plan: Some("pro".into()),
            credits: endpoint().credits,
            ..complete()
        },
        "there is a session, so no window is taken"
    );

    let mut answer = complete();
    answer.supplement(endpoint());
    assert_eq!(
        answer,
        Answer {
            plan: endpoint().plan,
            ..complete()
        },
        "of what is stated, only the plan gives way to the endpoint's"
    );

    let mut answer = complete();
    answer.supplement(Answer {
        plan: None,
        ..endpoint()
    });
    assert_eq!(answer, complete(), "nothing stated is lost to what is not");
}

#[test]
fn windows_are_taken_only_without_a_session_and_a_month() {
    let mut answer = Answer {
        session: None,
        weekly: Some(window(20, WindowKind::Weekly)),
        ..complete()
    };
    answer.supplement(endpoint());
    assert_eq!(answer.session, endpoint().session);
    assert_eq!(answer.weekly, endpoint().weekly);
    assert_eq!(answer.monthly, None);

    let spend_capped = || Answer {
        session: None,
        weekly: None,
        monthly: None,
        ..complete()
    };
    let mut answer = spend_capped();
    answer.supplement(Answer {
        session: None,
        weekly: None,
        ..endpoint()
    });
    assert_eq!(answer.monthly, endpoint().monthly);

    let mut answer = Answer {
        weekly: Some(window(20, WindowKind::Weekly)),
        ..spend_capped()
    };
    answer.supplement(Answer {
        session: None,
        weekly: None,
        ..endpoint()
    });
    assert_eq!(
        answer.monthly, None,
        "a week is there, so no month is added"
    );
}

#[test]
fn a_reading_lists_the_session_first() {
    let reading = endpoint().into_reading();
    assert_eq!(
        reading
            .windows
            .iter()
            .map(|window| window.percent)
            .collect::<Vec<_>>(),
        [90, 80, 70]
    );
    assert_eq!(reading.plan, Some("pro".into()));
    assert_eq!(
        reading.balance,
        Some(crate::Balance::Credits(Credits {
            balance: Some("5".into()),
            unlimited: false
        }))
    );
}

#[test]
fn a_share_that_only_rounds_to_all_of_it_is_not_spent() {
    for (stated, spent) in [(99.5, false), (100.0, true)] {
        let (session, _) = windows(raw(stated, Some(300)), None, None);
        let session = session.expect("a window");
        assert_eq!(session.percent, 100, "{stated} is shown rounded");
        let quota = crate::account_switch::quota(&[session]).expect("a quota");
        let before = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        assert_eq!(quota.exhausted(before), spent, "{stated}");
    }
}
