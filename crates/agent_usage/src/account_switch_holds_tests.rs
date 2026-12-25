//! How long an account a session ran out under is passed over, and what else is
//! still asked of it meanwhile.

use chrono::TimeDelta;

use super::{tests::*, *};
use crate::{account_switch_seen::Seen, usage_resets_out::ResetsOut};

const FIVE_HOURS: TimeDelta = TimeDelta::hours(5);

fn spent_until(resets_at: Option<DateTime<Utc>>) -> Read {
    Read::Quota(Some(Quota {
        percent: 100,
        resets_at,
    }))
}

/// Numbers with room, their fullest window resetting days away.
fn weekly(percent: u8) -> Read {
    Read::Quota(Some(Quota {
        percent,
        resets_at: Some(now() + TimeDelta::days(5)),
    }))
}

fn card(resets_at: Option<DateTime<Utc>>, model: Option<&'static str>) -> UsageLimit {
    UsageLimit { resets_at, model }
}

fn held(
    sources: &Sources,
    account: &str,
    percent: u8,
    resets_at: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
) -> Sources {
    let mut held = sources.held.clone();
    held.insert(
        (PROVIDER, Some(account.to_string())),
        Seen {
            quota: Quota { percent, resets_at },
            at,
            failed: false,
        },
    );
    sources.clone().knowing(held)
}

/// A session under "a" was turned away with `limit`, and moved on to "b".
async fn left_a(setup: &Setup, sources: &Sources, limit: UsageLimit) {
    let (_, moved) = find_account_with_room(sources, PROVIDER, Some(setup.home(0)), limit, now())
        .await
        .unwrap();
    assert_eq!(moved, switched(Some("b")));
}

/// Whether "a" is passed over at `at`.
fn a_is_held(
    setup: &Setup,
    sources: &Sources,
    model: Option<&'static str>,
    at: DateTime<Utc>,
) -> bool {
    let account = (PROVIDER, Some(setup.ids[0].clone()));
    let seen = sources.held.get(&account).copied();
    sources
        .left_spent
        .holds(PROVIDER, &account.1, model, at, seen)
}

#[gpui::test]
async fn a_left_account_is_held_until_the_reset_its_card_named(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(100), weekly(80), used(10)], |_| (), cx);
    let soon = now() + TimeDelta::minutes(20);

    left_a(&setup, &sources, card(Some(soon), None)).await;

    assert!(a_is_held(
        &setup,
        &sources,
        None,
        soon - TimeDelta::minutes(1)
    ));
    assert!(!a_is_held(&setup, &sources, None, soon));
}

#[gpui::test]
async fn a_window_with_room_does_not_name_how_long_it_is_held(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(100), weekly(80), used(10)], |_| (), cx);

    left_a(&setup, &sources, card(None, None)).await;

    assert!(a_is_held(
        &setup,
        &sources,
        None,
        now() + FIVE_HOURS - TimeDelta::minutes(1)
    ));
    assert!(!a_is_held(&setup, &sources, None, now() + FIVE_HOURS));
}

#[gpui::test]
async fn a_spent_window_read_or_held_names_it_where_the_card_does_not(
    cx: &mut gpui::TestAppContext,
) {
    let soon = now() + TimeDelta::minutes(20);
    for held_alone in [false, true] {
        let setup = Setup::new(Some(0), true);
        let a = if held_alone {
            Read::Unavailable
        } else {
            spent_until(Some(soon))
        };
        let mut sources = setup.sources([used(100), a, used(10)], |_| (), cx);
        if held_alone {
            sources = held(&sources, &setup.ids[0], 100, Some(soon), Utc::now());
        }

        left_a(&setup, &sources, card(None, None)).await;

        assert!(a_is_held(&setup, &sources, None, now()), "{held_alone}");
        assert!(!a_is_held(&setup, &sources, None, soon), "{held_alone}");
    }
}

/// The account a reset is being spent on is not to be left: by the numbers, or
/// by a session that ran out.
#[gpui::test]
async fn a_reset_confirmed_while_the_others_are_asked_calls_the_switch_off(
    cx: &mut gpui::TestAppContext,
) {
    let setup = Setup::new(Some(0), true);
    let resets = ResetsOut::default();
    let out = std::rc::Rc::new(std::cell::RefCell::new(None));
    let confirm = {
        let (resets, out) = (resets.clone(), out.clone());
        move |_: Option<PathBuf>| {
            *out.borrow_mut() = Some(resets.begin(PROVIDER));
        }
    };
    let sources = setup
        .sources([used(10), used(100), used(20)], confirm, cx)
        .not_during(resets.since());

    let (found, moved) =
        find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
            .await
            .unwrap();

    assert_eq!(moved, None);
    assert_eq!(found, None);
    assert_eq!(setup.selected().as_deref(), Some("a"));
}

/// Nor is a session moved to the account in use while its reset is out, and it
/// is again once that has ended.
#[gpui::test]
async fn a_session_is_not_moved_while_a_reset_is_out(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(1), true);
    let resets = ResetsOut::default();
    let out = resets.begin(PROVIDER);
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    let sources = |since| {
        let asked = asked.clone();
        setup
            .sources(
                [used(10), used(10), used(20)],
                move |_| asked.set(asked.get() + 1),
                cx,
            )
            .not_during(since)
    };
    let find = async |sources: Sources| {
        find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
            .await
            .unwrap()
            .0
    };

    assert_eq!(find(sources(resets.since())).await, None);
    assert_eq!(asked.get(), 0, "nothing is asked for it");

    drop(out);
    let found = find(sources(resets.since())).await;
    assert_eq!(found.map(|found| found.home), Some(Some(setup.home(1))));
}

/// One provider's reset says nothing of the other's accounts.
#[test]
fn a_reset_calls_off_the_switches_of_its_own_provider_alone() {
    let resets = ResetsOut::default();
    let before = resets.since();
    let out = resets.begin(Provider::Codex);
    assert!(before.is_clear(Provider::Claude));
    assert!(!before.is_clear(Provider::Codex));
    drop(out);
    assert!(!before.is_clear(Provider::Codex), "its numbers are old");
    assert!(resets.since().is_clear(Provider::Codex));
}

/// Orca keeps such a limit in a bucket of its own.
#[gpui::test]
async fn a_limit_of_one_model_holds_the_account_for_that_model_alone(
    cx: &mut gpui::TestAppContext,
) {
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(100), weekly(80), used(10)], |_| (), cx);

    left_a(&setup, &sources, card(None, Some("opus"))).await;

    assert!(!a_is_held(&setup, &sources, None, now()));
    assert!(!a_is_held(&setup, &sources, Some("sonnet"), now()));
    assert!(a_is_held(&setup, &sources, Some("opus"), now()));

    // Run out of Opus under "b" too: nothing else to go to, and no going back.
    let (found, moved) = find_account_with_room(
        &sources,
        PROVIDER,
        Some(setup.home(1)),
        card(None, Some("opus")),
        now(),
    )
    .await
    .unwrap();
    assert_eq!((found, moved), (None, None));

    // The whole of "b" spent: "a" still serves every other model.
    let (_, moved) = find_account_with_room(
        &sources,
        PROVIDER,
        Some(setup.home(1)),
        card(None, None),
        now(),
    )
    .await
    .unwrap();
    assert_eq!(moved, switched(Some("a")));
}

#[gpui::test]
async fn a_later_reading_with_room_lifts_the_hold(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(100), weekly(80), used(10)], |_| (), cx);
    left_a(&setup, &sources, card(None, None)).await;

    let id = &setup.ids[0];
    let later = now() + TimeDelta::minutes(1);
    let earlier = now() - TimeDelta::minutes(1);
    let is_held = |sources: &Sources| a_is_held(&setup, sources, None, later);
    assert!(
        is_held(&held(&sources, id, 40, None, earlier)),
        "read before"
    );
    assert!(
        is_held(&held(&sources, id, 100, None, later)),
        "still spent"
    );
    assert!(!is_held(&held(&sources, id, 40, None, later)));
}

/// Another session moved to "b", which cannot be read just now.
#[gpui::test]
async fn held_numbers_with_room_are_taken_for_the_account_in_use(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(1), true);
    let sources = setup.sources([used(10), used(10), Read::Unavailable], |_| (), cx);
    let sources = held(&sources, &setup.ids[1], 10, None, Utc::now());

    let (found, moved) =
        find_account_with_room(&sources, PROVIDER, Some(setup.home(0)), NO_LIMIT, now())
            .await
            .unwrap();

    assert_eq!(found.map(|found| found.home), Some(Some(setup.home(1))));
    assert_eq!(moved, None);
}

/// M-A: three accounts, one of which this tab will not go back to.
#[gpui::test]
async fn an_account_the_tab_refuses_is_passed_over_for_one_with_less_room(
    cx: &mut gpui::TestAppContext,
) {
    // The CLI's own sign-in at 60, "a" at 20 and "b" at 50.
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(60), used(20), used(50)], |_| (), cx);
    left_a(&setup, &sources, card(None, Some("opus"))).await;

    // "b" runs out for every model, and the tab still refuses "a".
    let sources = sources.refusing(vec![Some(setup.home(0)), Some(setup.home(1))]);
    let (found, moved) =
        find_account_with_room(&sources, PROVIDER, Some(setup.home(1)), NO_LIMIT, now())
            .await
            .unwrap();
    assert_eq!(moved, switched(None));
    assert_eq!(found, Some(AccountWithRoom { home: None }));
    assert_eq!(setup.selected(), None, "\"a\" was not put in use");
}

/// Another session has gone back to an account this tab refuses.
#[gpui::test]
async fn an_account_in_use_that_the_tab_refuses_is_not_offered(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(0), true);
    let sources = setup.sources([used(60), used(20), used(100)], |_| (), cx);
    let refusing = vec![Some(setup.home(0)), Some(setup.home(1))];
    let sources = sources.refusing(refusing);
    let look = || find_account_with_room(&sources, PROVIDER, Some(setup.home(1)), NO_LIMIT, now());

    let (found, moved) = look().await.unwrap();
    assert_eq!(found, Some(AccountWithRoom { home: None }));
    assert_eq!(moved, switched(None));
    let ids = &setup.ids;
    assert!(
        !sources
            .left_spent
            .holds(PROVIDER, &Some(ids[0].clone()), None, now(), None),
        "it has room for the others"
    );

    let none = setup.sources([used(100), used(20), used(100)], |_| (), cx);
    let none = none.refusing(vec![None, Some(setup.home(0)), Some(setup.home(1))]);
    let nothing = find_account_with_room(&none, PROVIDER, Some(setup.home(1)), NO_LIMIT, now())
        .await
        .unwrap();
    assert_eq!(nothing, (None, None));
}

/// L-1: the account in use was left for the very model this session needs.
#[gpui::test]
async fn an_account_in_use_with_no_room_for_the_model_is_not_offered(
    cx: &mut gpui::TestAppContext,
) {
    for model in [Some("opus"), None] {
        let setup = Setup::new(Some(0), true);
        let sources = setup.sources([used(60), used(20), used(100)], |_| (), cx);
        let a = Some(setup.ids[0].clone());
        sources
            .left_spent
            .note(PROVIDER, a, Some("opus"), None, now());

        let (found, _) = find_account_with_room(
            &sources,
            PROVIDER,
            Some(setup.home(1)),
            card(None, model),
            now(),
        )
        .await
        .unwrap();
        let expected = model.is_none().then(|| setup.home(0));
        assert_eq!(found, Some(AccountWithRoom { home: expected }), "{model:?}");
    }
}

/// L-1: the window of the model that stopped the session is asked for.
#[gpui::test]
async fn the_model_that_stopped_the_session_is_asked_about(cx: &mut gpui::TestAppContext) {
    let setup = Setup::new(Some(0), true);
    let mut sources = setup.sources([used(60), used(20), used(50)], |_| (), cx);
    let b = setup.home(1);
    let read = sources.read.clone();
    // "b" is spent for Opus alone.
    sources.read = Rc::new(move |provider, home, in_use, model| {
        if model == Some("opus") && home.as_ref() == Some(&b) {
            return futures::future::ready(used(100)).boxed_local();
        }
        read(provider, home, in_use, model)
    });
    let (_, moved) = find_account_with_room(
        &sources,
        PROVIDER,
        Some(setup.home(0)),
        card(None, Some("opus")),
        now(),
    )
    .await
    .unwrap();
    assert_eq!(moved, switched(None));
}
