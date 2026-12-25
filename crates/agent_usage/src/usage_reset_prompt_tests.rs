use chrono::TimeZone as _;

use super::*;
use crate::usage_cache::UsageCache;

fn offer(kinds: Kinds) -> ResetOffer {
    let directory = tempfile::tempdir().unwrap();
    ResetOffer {
        provider: Provider::Codex,
        sign_in: UsageCache::under(directory.path()).sign_in(Provider::Codex, None),
        home: None,
        read_at: Utc::now(),
        kinds,
        standing: Standing::default(),
    }
}

fn claude(kind: Kind, left: u32) -> Offer {
    Offer {
        kind,
        grant: format!("{kind:?}").to_lowercase(),
        left,
        ends_at: None,
        shown_full: true,
    }
}

#[test]
fn only_an_answer_that_names_a_reset_confirms_one() {
    let codex = || offer(Kinds::Codex(2));
    assert!(confirmed(codex(), 0).is_none(), "Cancel");
    assert!(confirmed(codex(), 1).is_some());
    assert!(confirmed(codex(), 2).is_none(), "no such button");
    assert!(confirmed(codex(), usize::MAX).is_none());

    let two = || {
        offer(Kinds::Claude(vec![
            claude(Kind::Session, 1),
            claude(Kind::Full, 1),
        ]))
    };
    let grant = |index| {
        confirmed(two(), index).and_then(|yes| yes.chosen().map(|offer| offer.grant.clone()))
    };
    assert_eq!(grant(0), None);
    assert_eq!(grant(1).as_deref(), Some("session"));
    assert_eq!(grant(2).as_deref(), Some("full"));
    assert_eq!(grant(3), None);
}

/// The first button is the one Enter presses.
#[test]
fn cancel_is_the_first_answer_of_every_question() {
    for kinds in [
        Kinds::Codex(1),
        Kinds::Claude(vec![claude(Kind::Weekly, 1)]),
        Kinds::Claude(vec![claude(Kind::Weekly, 1), claude(Kind::Fable, 2)]),
    ] {
        let words = words(&offer(kinds), None);
        assert_eq!(words.answers[0], "Cancel");
        assert!(words.answers.len() > 1);
    }
}

#[test]
fn the_question_says_what_is_used_for_whom() {
    let codex = words(&offer(Kinds::Codex(2)), Some("Work"));
    assert_eq!(codex.title, "Reset Codex limit?");
    assert_eq!(codex.answers, ["Cancel", "Use reset"]);
    assert_eq!(
        codex.detail,
        "This uses one Codex rate-limit reset credit for Work and resets its current usage \
         limit immediately."
    );
    let one = words(&offer(Kinds::Claude(vec![claude(Kind::Session, 1)])), None);
    assert_eq!(one.title, "Reset Claude limit?");
    assert_eq!(one.answers, ["Cancel", "Use reset"]);
    assert_eq!(
        one.detail,
        "This uses one 5-hour reset for the active account and refills its 5-hour limit now."
    );
    let more = words(&offer(Kinds::Claude(vec![claude(Kind::Weekly, 3)])), None);
    assert_eq!(
        more.detail,
        "This uses one of 3 weekly resets for the active account and refills its weekly limit now."
    );
}

#[test]
fn several_kinds_of_reset_are_a_choice() {
    let mut dated = claude(Kind::Full, 1);
    dated.ends_at = Local
        .with_ymd_and_hms(2099, 12, 30, 12, 0, 0)
        .single()
        .map(|at| at.with_timezone(&Utc));
    let question = words(
        &offer(Kinds::Claude(vec![
            claude(Kind::Session, 2),
            claude(Kind::Weekly, 1),
            claude(Kind::Fable, 1),
            dated,
        ])),
        None,
    );
    assert_eq!(
        question.answers,
        [
            "Cancel",
            "5-hour reset · 2 left",
            "Weekly reset · 1 left",
            "Fable reset · 1 left",
            "Full reset · 1 left · use by Dec 30",
        ]
    );
}

#[test]
fn the_button_says_how_many_resets_there_are() {
    assert_eq!(uses_one_of(&Kinds::Codex(1)), "Uses 1 of 1 reset");
    assert_eq!(uses_one_of(&Kinds::Codex(4)), "Uses 1 of 4 resets");
    let one = Kinds::Claude(vec![claude(Kind::Weekly, 2)]);
    assert_eq!(uses_one_of(&one), "Uses 1 of 2 weekly resets");
    let two = Kinds::Claude(vec![claude(Kind::Weekly, 2), claude(Kind::Full, 1)]);
    assert_eq!(uses_one_of(&two), "Uses 1 of 3 resets");
}
