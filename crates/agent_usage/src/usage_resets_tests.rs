use chrono::{TimeDelta, Utc};

use super::*;

#[test]
fn the_reset_lines_say_how_many_and_when_the_first_lapses() {
    let now = Utc::now();
    let said = |count, ahead: Option<TimeDelta>| {
        lines(
            ResetCredits {
                count,
                next_expires_at: ahead.map(|ahead| now + ahead),
            },
            now,
        )
    };
    let day = TimeDelta::days(1);
    assert_eq!(
        said(1, Some(day)),
        ("1 reset available".into(), Some("Expires in 1d".into()))
    );
    assert_eq!(
        said(3, Some(day)),
        (
            "3 resets available".into(),
            Some("Next expires in 1d".into())
        )
    );
    assert_eq!(said(2, None), ("2 resets available".into(), None));
    assert_eq!(
        said(1, Some(-day)),
        ("1 reset available".into(), Some("Expires now".into()))
    );
}

#[test]
fn no_reset_left_is_nothing_to_say() {
    let none = ResetCredits {
        count: 0,
        next_expires_at: None,
    };
    assert_eq!(Resets::Codex(none).left(), None);
}
