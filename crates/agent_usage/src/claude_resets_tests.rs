use serde_json::json;

use super::*;

fn window(kind: WindowKind, label: Option<&str>, percent: u8, ahead: i64) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: Some(Utc::now() + TimeDelta::minutes(ahead)),
        label: label.map(|label| label.to_string().into()),
        kind,
        short_of_full: false,
    }
}

fn session(percent: u8) -> UsageWindow {
    window(WindowKind::Session, None, percent, 90)
}

fn weekly(percent: u8) -> UsageWindow {
    window(WindowKind::Weekly, None, percent, 4000)
}

fn fable(percent: u8) -> UsageWindow {
    window(WindowKind::Weekly, Some("Fable"), percent, 4000)
}

/// A grant as the server writes one, with `more` laid over it.
pub(crate) fn raw_grant(id: &str, clears: &[&str], more: Value) -> Value {
    let mut grant = json!({
        "id": id, "resets_left": 1, "usable_now": true, "clears": clears,
        "ends_at": "2099-12-30T00:00:00Z",
    });
    for (name, value) in more.as_object().into_iter().flatten() {
        grant[name] = value.clone();
    }
    grant
}

fn reply(grants: &[Value], more: Value) -> Value {
    let mut block = json!({ "eligible": true, "grants": grants });
    for (name, value) in more.as_object().into_iter().flatten() {
        block[name] = value.clone();
    }
    json!({ "cedar_ember": block })
}

pub(crate) fn resets(grants: &[Value], more: Value) -> ClaudeResets {
    parse(&reply(grants, more), Utc::now()).expect("grants to use")
}

/// Grants an account holds for the session, for the tests of what uses them.
pub(crate) fn session_resets(id: &str) -> ClaudeResets {
    ClaudeResets {
        grants: vec![Grant {
            id: id.to_string(),
            kind: Kind::Session,
            left: 2,
            ends_at: None,
            clears: vec![Limit::FiveHour],
        }],
        waiting: Vec::new(),
        exhausted: Vec::new(),
        at_limit: false,
        next: None,
    }
}

impl ClaudeResets {
    pub(crate) fn set_left(&mut self, id: &str, left: u32) {
        for grant in self.grants.iter_mut().filter(|grant| grant.id == id) {
            grant.left = left;
        }
    }
}

/// [`session_resets`] with a full reset beside it.
pub(crate) fn two_kinds(session: &str, full: &str) -> ClaudeResets {
    let mut resets = session_resets(session);
    resets.grants.push(Grant {
        id: full.to_string(),
        kind: Kind::Full,
        left: 1,
        ends_at: None,
        clears: vec![Limit::FiveHour, Limit::SevenDay],
    });
    resets
}

#[test]
fn the_reset_grants_of_a_reply_are_read_and_what_cannot_be_used_is_left_out() {
    let grants = [
        raw_grant("good_1", &["five_hour"], json!({"resets_left": 2})),
        raw_grant("none-left", &["five_hour"], json!({"resets_left": 0})),
        raw_grant("half", &["five_hour"], json!({"resets_left": 1.5})),
        raw_grant("later", &["five_hour"], json!({"usable_now": false})),
        raw_grant("paused", &["five_hour"], json!({"paused": true})),
        raw_grant(
            "old",
            &["five_hour"],
            json!({"ends_at": "2020-01-01T00:00:00Z"}),
        ),
        raw_grant("Bad/../Id", &["five_hour"], json!({})),
        raw_grant(
            "endless",
            &["seven_day", "made_up"],
            json!({"ends_at": null}),
        ),
    ];
    let read = resets(
        &grants,
        json!({"next_grant_id": "old", "exhausted": ["five_hour", 3]}),
    );
    let ids: Vec<_> = read.grants.iter().map(|grant| grant.id.as_str()).collect();
    assert_eq!(ids, ["good_1", "endless"]);
    assert_eq!(read.next, None, "it names one that is not there");
    assert_eq!(read.exhausted, [Limit::FiveHour]);
    let left = read.left();
    assert_eq!(left.count, 3);
    assert_eq!(
        left.next_expires_at.map(|at| at.to_rfc3339()),
        Some("2099-12-30T00:00:00+00:00".into())
    );
}

#[test]
fn a_reply_with_no_usable_reset_gives_none() {
    let now = Utc::now();
    let good = raw_grant("good", &["five_hour"], json!({}));
    assert!(parse(&reply(std::slice::from_ref(&good), json!({})), now).is_some());
    for (case, raw) in [
        ("no block", json!({"five_hour": {}})),
        ("null block", json!({"cedar_ember": null})),
        (
            "not eligible",
            reply(std::slice::from_ref(&good), json!({"eligible": false})),
        ),
        (
            "eligible in words",
            reply(&[good], json!({"eligible": "true"})),
        ),
        ("no grants", reply(&[], json!({}))),
        ("a list", json!([])),
    ] {
        assert_eq!(parse(&raw, now), None, "{case}");
    }
}

#[test]
fn a_reset_s_kind_is_its_type_or_what_it_clears() {
    let kind = |clears: &[&str], more: Value| {
        resets(&[raw_grant("g", clears, more)], json!({})).grants[0].kind
    };
    assert_eq!(kind(&["five_hour"], json!({})), Kind::Session);
    assert_eq!(kind(&["seven_day"], json!({})), Kind::Weekly);
    assert_eq!(kind(&["five_hour", "seven_day"], json!({})), Kind::Full);
    assert_eq!(kind(&[], json!({})), Kind::Full);
    assert_eq!(
        kind(&["five_hour"], json!({"type": "weekly"})),
        Kind::Weekly
    );
    assert_eq!(kind(&["five_hour"], json!({"type": "new"})), Kind::Session);
    assert_eq!(
        kind(
            &["five_hour"],
            json!({"type": "full", "gives_back_weekly": true})
        ),
        Kind::Fable
    );
}

fn kinds(resets: &ClaudeResets, windows: &[UsageWindow]) -> Vec<Kind> {
    resets
        .offers(windows, None, Utc::now())
        .iter()
        .map(|offer| offer.kind)
        .collect()
}

#[test]
fn a_reset_is_offered_only_where_it_lifts_a_limit_that_is_spent() {
    let five = raw_grant("five", &["five_hour"], json!({}));
    let week = raw_grant("week", &["seven_day"], json!({}));
    let full = raw_grant("full", &["five_hour", "seven_day"], json!({}));
    let fable_grant = raw_grant(
        "fable",
        &["seven_day_overage_included"],
        json!({"gives_back_weekly": true}),
    );
    let all = resets(&[full, fable_grant, week, five.clone()], json!({}));

    assert_eq!(kinds(&all, &[session(99), weekly(99)]), []);
    assert_eq!(
        kinds(&all, &[session(100), weekly(20)]),
        [Kind::Session, Kind::Full]
    );
    assert_eq!(
        kinds(&all, &[session(20), weekly(100)]),
        [Kind::Weekly, Kind::Full, Kind::Fable],
        "Fable's last: it frees only what Fable spent"
    );
    assert_eq!(
        kinds(&all, &[session(1), weekly(1), fable(100)]),
        [Kind::Fable]
    );
    let only_five = resets(&[five], json!({}));
    assert_eq!(
        kinds(&only_five, &[session(20), weekly(100)]),
        [],
        "of another window"
    );
    let over = window(WindowKind::Session, None, 100, -1);
    assert_eq!(kinds(&only_five, &[over]), [], "its window has begun again");
}

#[test]
fn a_reset_that_expired_since_it_was_read_is_not_offered() {
    let soon = Utc::now() + TimeDelta::minutes(5);
    let read = resets(
        &[raw_grant(
            "five",
            &["five_hour"],
            json!({"ends_at": soon.to_rfc3339()}),
        )],
        json!({}),
    );
    assert_eq!(read.offers(&[session(100)], None, Utc::now()).len(), 1);
    assert_eq!(read.offers(&[session(100)], None, soon), []);
}

#[test]
fn the_server_s_word_for_what_is_spent_stands_until_its_window_begins_again() {
    let week = raw_grant("week", &["seven_day"], json!({}));
    let said = resets(
        std::slice::from_ref(&week),
        json!({"exhausted": ["seven_day"]}),
    );
    assert_eq!(kinds(&said, &[weekly(94)]), [Kind::Weekly]);
    assert_eq!(kinds(&said, &[]), [Kind::Weekly]);
    assert_eq!(kinds(&said, &[weekly(0)]), []);
    let at_limit = resets(&[week], json!({"at_limit": true}));
    assert_eq!(kinds(&at_limit, &[weekly(50)]), [Kind::Weekly]);
}

#[test]
fn resets_of_one_kind_are_one_offer_of_the_one_the_server_wants_next() {
    let read = resets(
        &[
            raw_grant("first", &["five_hour"], json!({"resets_left": 2})),
            raw_grant("second", &["five_hour"], json!({"ends_at": null})),
        ],
        json!({"next_grant_id": "second"}),
    );
    assert_eq!(
        read.offers(&[session(100)], None, Utc::now()),
        [Offer {
            kind: Kind::Session,
            grant: "second".into(),
            left: 3,
            ends_at: None,
            shown_full: true,
        }]
    );
}

#[test]
fn the_grants_are_asked_for_near_a_limit_or_when_a_person_asks() {
    let now = Utc::now();
    let ask = |windows: &[UsageWindow], explicit| worth_asking(windows, None, explicit, now);
    assert!(!ask(&[session(89), weekly(89), fable(89)], false));
    assert!(ask(&[session(90)], false));
    assert!(ask(&[weekly(90)], false));
    assert!(ask(&[fable(90)], false));
    assert!(ask(&[session(0)], true));
    assert!(!ask(
        &[window(WindowKind::Weekly, Some("Opus"), 100, 4000)],
        false
    ));
    assert!(
        !ask(&[window(WindowKind::Session, None, 95, -1)], false),
        "over"
    );
}

#[test]
fn a_spent_window_that_has_not_moved_is_asked_about_again() {
    let now = Utc::now();
    let week = raw_grant("week", &["seven_day"], json!({}));
    let before = |more: Value, windows: Vec<UsageWindow>| Reading {
        resets: Some(Resets::Claude(resets(std::slice::from_ref(&week), more))),
        ..windows.into()
    };
    let spent = before(json!({"exhausted": ["seven_day"]}), vec![weekly(50)]);
    let ask =
        |windows: &[UsageWindow], before: &Reading| worth_asking(windows, Some(before), false, now);
    assert!(ask(&[weekly(50)], &spent));
    assert!(ask(&[weekly(60)], &spent));
    assert!(!ask(&[weekly(40)], &spent), "less is used than was");
    let next_week = window(WindowKind::Weekly, None, 60, 9000);
    assert!(!ask(&[next_week], &spent), "another week");
    assert!(
        !ask(&[weekly(50)], &vec![weekly(50)].into()),
        "no grants were read"
    );
    let at_limit = before(json!({"at_limit": true}), vec![session(0), weekly(50)]);
    assert!(ask(&[session(0), weekly(50)], &at_limit));
    assert!(!ask(&[session(0), weekly(10)], &at_limit), "one has moved");
}
