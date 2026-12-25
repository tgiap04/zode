//! What holds, ends or restarts the reads of the other accounts: a refusal of
//! the account in use, a change of account or of settings, and the switch made
//! when the account in use runs out. Over the temp homes of the sweep's tests.

use agent_toolkit::accounts::{Accounts, Provider};
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::StatusBarSettingsContent;

use super::inactive_tests::{Fixture, claude_token, fixture, window};
use super::*;
use crate::{FailureKind, codex_auth::tests::token, usage_parts::Part};

fn select(fixture: &Fixture, provider: Provider, id: &str) {
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.select(provider, Some(id))
    })
    .expect("the account is selected");
}

/// The saved account "use", put in use, so that the store's own read is of it.
fn in_use(fixture: &Fixture) -> String {
    let id = fixture.add(Provider::Claude, "use");
    select(fixture, Provider::Claude, &id);
    id
}

fn read_the_account_in_use(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture.store.update(cx, |store, cx| store.refresh_now(cx));
    fixture.settle(cx);
}

fn status_bar(cx: &mut TestAppContext, change: fn(&mut StatusBarSettingsContent)) {
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                change(content.status_bar.get_or_insert_default());
            });
        });
    });
}

#[gpui::test]
fn a_rate_limit_on_the_account_in_use_holds_the_others(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    in_use(&fixture);
    fixture.add(Provider::Claude, "b");
    fixture.refuse(claude_token("use"), 429);
    read_the_account_in_use(&fixture, cx);
    assert_eq!(fixture.tokens(), [claude_token("use")]);

    let watch = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);
    assert_eq!(fixture.tokens(), [claude_token("use")]);

    drop(watch);
    fixture.pass(725, cx);
    let _later = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);
    assert_eq!(
        fixture.tokens(),
        [claude_token("use"), claude_token("b")],
        "the wait is over"
    );
}

#[gpui::test]
fn a_fresh_refusal_of_the_account_in_use_ends_a_sweep_under_way(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    in_use(&fixture);
    fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");
    fixture.refuse(claude_token("use"), 401);

    let _watch = fixture.open(Provider::Claude, cx);
    read_the_account_in_use(&fixture, cx);
    fixture.pass(10, cx);

    assert_eq!(fixture.tokens(), [claude_token("a"), claude_token("use")]);
}

#[gpui::test]
fn another_sign_in_under_a_saved_account_takes_the_numbers_with_it(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    let watch = fixture.open(Provider::Claude, cx);
    assert_eq!(fixture.percent(Provider::Claude, Some(&a), cx), [41]);
    drop(watch);

    // Signed out, then in again as someone else, whose read fails.
    std::fs::remove_file(fixture.home(&a).join(".claude.json")).expect("a temp file");
    drop(fixture.open(Provider::Claude, cx));
    std::fs::write(
        fixture.home(&a).join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"other@made-up.example"}}"#,
    )
    .expect("a temp file");
    std::fs::write(
        fixture.home(&a).join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"made-up-claude-other","subscriptionType":"max"}}"#,
    )
    .expect("a temp file");
    fixture.refuse(claude_token("other"), 503);
    let _again = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);

    assert_eq!(
        fixture.percent(Provider::Claude, Some(&a), cx),
        Vec::<u8>::new()
    );
    assert_eq!(
        fixture.tokens(),
        [claude_token("a"), claude_token("other")],
        "asked at once"
    );
}

#[gpui::test]
fn an_automatic_codex_switch_moves_the_tick_of_an_open_list(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "moved-a");
    let b = fixture.add(Provider::Codex, "moved-b");
    select(&fixture, Provider::Codex, &a);
    let home = fixture.home(&a);
    fixture.store.update(cx, |store, cx| {
        let now = store.now(cx);
        store.apply(
            Outcome::Absent,
            Outcome::Windows(vec![window(9)].into()),
            now,
        );
        store.read_homes[1] = Some(home);
    });
    let _watch = fixture.open(Provider::Codex, cx);

    select(&fixture, Provider::Codex, &b);
    fixture.store.update(cx, |store, cx| {
        store.read_switched_account(Provider::Codex, cx)
    });
    fixture.settle(cx);

    let selected = fixture.store.read_with(cx, |store, _| {
        store
            .account_listing(Provider::Codex)
            .and_then(|listing| listing.selected.clone())
    });
    assert_eq!(selected, Some(b));
    assert_eq!(fixture.percent(Provider::Codex, Some(&a), cx), [9]);
}

#[gpui::test]
fn a_refused_codex_token_of_another_account_waits_for_codex(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "waits-a");
    fixture.refuse(token("waits-a", None), 401);

    let _watch = fixture.open(Provider::Codex, cx);
    fixture.pass(5, cx);

    let kind = fixture.store.read_with(cx, |store, _| {
        store
            .account_usage(Provider::Codex, Some(&a))
            .source
            .failure
            .map(|failure| failure.kind)
    });
    assert_eq!(kind, Some(FailureKind::DelegatedRefresh));
}

#[gpui::test]
fn a_person_s_refresh_asks_codex_again_within_the_minute(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "pressed-a");
    let _watch = fixture.open(Provider::Codex, cx);

    fixture.pass(15, cx);
    fixture.store.update(cx, |store, cx| {
        store.refresh_account(Provider::Codex, Some(&a), cx)
    });
    fixture.settle(cx);

    assert_eq!(fixture.tokens().len(), 2);
}

#[gpui::test]
fn a_press_that_a_wait_stops_is_not_kept_for_a_later_read(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "held-a");
    fixture.refuse(token("held-a", None), 429);
    let _watch = fixture.open(Provider::Codex, cx);

    fixture.pass(15, cx);
    fixture.store.update(cx, |store, cx| {
        store.refresh_account(Provider::Codex, Some(&a), cx)
    });
    fixture.settle(cx);

    assert_eq!(fixture.tokens().len(), 1, "the server named ten minutes");
    let pressed = fixture.store.read_with(cx, |store, _| {
        store.others[1]
            .held
            .get(&Some(a.clone()))
            .is_some_and(|held| held.pressed)
    });
    assert!(!pressed);
}

#[gpui::test]
fn turning_claude_s_checks_on_reads_the_accounts_of_an_open_list(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    status_bar(cx, |status_bar| {
        status_bar.claude_usage_polling = Some(false)
    });
    fixture
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let _watch = fixture.open(Provider::Claude, cx);
    assert!(fixture.tokens().is_empty());

    status_bar(cx, |status_bar| {
        status_bar.claude_usage_polling = Some(true)
    });
    fixture.pass(5, cx);

    assert_eq!(fixture.tokens(), [claude_token("a")]);
}

#[gpui::test]
fn turning_a_usage_button_on_reads_the_accounts_of_an_open_list(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Codex, "button-a");
    status_bar(cx, |status_bar| status_bar.codex_usage_button = Some(false));
    fixture
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let _watch = fixture.open(Provider::Codex, cx);
    assert!(fixture.tokens().is_empty());

    status_bar(cx, |status_bar| status_bar.codex_usage_button = Some(true));
    fixture.pass(5, cx);

    assert_eq!(fixture.tokens(), [token("button-a", None)]);
}

#[gpui::test]
fn an_account_added_while_a_list_is_open_is_asked(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(fixture.store.clone())));
    let _watch = fixture.open(Provider::Claude, cx);

    fixture.add(Provider::Claude, "b");
    cx.update(crate::usage_store::inactive::list_accounts_again);
    fixture.pass(5, cx);

    assert_eq!(fixture.tokens(), [claude_token("a"), claude_token("b")]);
}

#[gpui::test]
fn an_automatic_switch_goes_by_the_store_s_own_list_of_accounts(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "spent-a");
    fixture.add(Provider::Codex, "spent-b");
    fixture.add(Provider::Codex, "spent-c");
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.auto_switch = true;
        known.select(Provider::Codex, Some(&a))
    })
    .expect("the list is saved");
    let home = fixture.home(&a);
    fixture.store.update(cx, |store, cx| {
        let spent = crate::UsageWindow {
            kind: crate::WindowKind::Weekly,
            ..window(100)
        };
        let read = Part::Codex {
            outcome: Outcome::Windows(vec![spent].into()),
            home: Some(Some(home)),
            sign_in: None,
        };
        store.apply_part(read, chrono::Utc::now());
        store.switch_spent_accounts(cx);
    });
    if let Some(switch) = fixture.store.update(cx, |store, _| {
        store._switch.iter_mut().find_map(Option::take)
    }) {
        cx.foreground_executor().block_test(switch);
    }
    fixture.settle(cx);

    for name in ["spent-b", "spent-c"] {
        assert!(
            fixture.tokens().contains(&token(name, None)),
            "{name}: {:?}",
            fixture.tokens()
        );
    }
    let known: Accounts =
        agent_toolkit::store::load(&fixture.cache.accounts_file).expect("the saved list");
    assert_ne!(known.selected.get(&Provider::Codex), Some(&a));
}

/// Orca says of a switched-off Claude that it is unavailable, not that a read
/// of it failed.
#[gpui::test]
fn claude_s_checks_switched_off_read_as_unavailable(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let failure = fixture.store.update(cx, |store, cx| {
        let now = store.now(cx);
        store.show_live_only(now);
        store.sources[0].failure.clone()
    });
    assert_eq!(failure.map(|failure| failure.unavailable), Some(true));
}

/// What was read while nobody was signed in says nothing of who signs in.
#[gpui::test]
fn an_account_signed_in_while_a_list_is_open_is_asked_at_once(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    let home = fixture.home(&a);
    let files = [".claude.json", ".credentials.json"].map(|name| {
        let path = home.join(name);
        let contents = std::fs::read(&path).expect("a temp file");
        std::fs::remove_file(&path).expect("a temp file");
        (path, contents)
    });
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(fixture.store.clone())));
    let _watch = fixture.open(Provider::Claude, cx);
    assert!(fixture.tokens().is_empty());

    for (path, contents) in files {
        std::fs::write(path, contents).expect("a temp file");
    }
    cx.update(crate::usage_store::inactive::list_accounts_again);
    fixture.pass(5, cx);

    assert_eq!(fixture.tokens(), [claude_token("a")]);
}

/// Signs the saved Claude account `id` in again as `email` of `organization`,
/// under a token the server will not answer for.
fn sign_in_again(fixture: &Fixture, id: &str, email: &str, organization: &str, name: &str) {
    std::fs::write(
        fixture.home(id).join(".claude.json"),
        format!(
            r#"{{"oauthAccount":{{"emailAddress":"{email}","organizationUuid":"{organization}"}}}}"#
        ),
    )
    .expect("a temp file");
    std::fs::write(
        fixture.home(id).join(".credentials.json"),
        format!(
            r#"{{"claudeAiOauth":{{"accessToken":"{}","subscriptionType":"max"}}}}"#,
            claude_token(name)
        ),
    )
    .expect("a temp file");
    fixture.refuse(claude_token(name), 503);
}

#[gpui::test]
fn the_same_address_in_another_organization_takes_the_numbers_with_it(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    drop(fixture.open(Provider::Claude, cx));

    // The token renewed for the same sign-in, and a file caught half written.
    sign_in_again(&fixture, &a, "a@made-up.example", "", "renewed");
    drop(fixture.open(Provider::Claude, cx));
    assert_eq!(fixture.percent(Provider::Claude, Some(&a), cx), [41]);
    std::fs::write(fixture.home(&a).join(".claude.json"), "{\"oauthAcc").expect("a temp file");
    drop(fixture.open(Provider::Claude, cx));
    assert_eq!(fixture.percent(Provider::Claude, Some(&a), cx), [41]);

    sign_in_again(&fixture, &a, "a@made-up.example", "another", "seat");
    drop(fixture.open(Provider::Claude, cx));

    assert_eq!(
        fixture.percent(Provider::Claude, Some(&a), cx),
        Vec::<u8>::new()
    );
}

#[gpui::test]
fn the_same_address_under_another_codex_account_takes_the_numbers_with_it(cx: &mut TestAppContext) {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "a");
    let write = |account: &str, access: &str| {
        let claims = URL_SAFE_NO_PAD.encode(r#"{"email":"a@made-up.example"}"#);
        std::fs::write(
            fixture.home(&a).join("auth.json"),
            format!(
                r#"{{"tokens":{{"id_token":"made.{claims}.up","access_token":"{}","account_id":"{account}"}}}}"#,
                token(access, None)
            ),
        )
        .expect("a temp file");
    };
    write("first", "a");
    drop(fixture.open(Provider::Codex, cx));
    let read = fixture.percent(Provider::Codex, Some(&a), cx);
    assert!(!read.is_empty());

    write("first", "renewed");
    fixture.refuse(token("renewed", None), 503);
    drop(fixture.open(Provider::Codex, cx));
    assert_eq!(fixture.percent(Provider::Codex, Some(&a), cx), read);

    write("second", "other");
    fixture.refuse(token("other", None), 503);
    drop(fixture.open(Provider::Codex, cx));

    assert_eq!(
        fixture.percent(Provider::Codex, Some(&a), cx),
        Vec::<u8>::new()
    );
}

#[gpui::test]
fn a_clock_set_back_does_not_lengthen_the_stop_after_a_refusal(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");
    fixture.refuse(claude_token("a"), 401);
    drop(fixture.open(Provider::Claude, cx));
    fixture.pass(5, cx);
    assert_eq!(fixture.tokens(), [claude_token("a")]);

    fixture.store.update(cx, |store, _| {
        if let Some((at, _)) = &mut store.clock {
            *at -= chrono::Duration::hours(1);
        }
    });
    // Looked at once after the clock moved, the stop is counted from there.
    drop(fixture.open(Provider::Claude, cx));
    fixture.pass(61, cx);
    let _later = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);

    assert!(
        fixture.tokens().contains(&claude_token("b")),
        "{:?}",
        fixture.tokens()
    );
}

#[gpui::test]
fn a_switch_during_a_rate_limit_goes_by_the_numbers_on_the_accounts_list(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let spent = in_use(&fixture);
    // "b" comes first in the list and has less room than "a".
    fixture.add(Provider::Claude, "b");
    let a = fixture.add(Provider::Claude, "a");
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.auto_switch = true;
        Ok(())
    })
    .expect("the list is saved");
    let watch = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);
    drop(watch);
    // The account in use is limited, and its session reports that it ran out.
    fixture.refuse(claude_token("use"), 429);
    read_the_account_in_use(&fixture, cx);
    let asked = fixture.tokens().len();
    let home = fixture.home(&spent);
    fixture.store.update(cx, |store, cx| {
        let now = chrono::Utc::now();
        store.sources[0].apply(Outcome::Windows(vec![window(100)].into()), now);
        store.read_homes[0] = Some(home);
        store.switch_spent_accounts(cx);
    });
    if let Some(switch) = fixture.store.update(cx, |store, _| {
        store._switch.iter_mut().find_map(Option::take)
    }) {
        cx.foreground_executor().block_test(switch);
    }

    let known: Accounts =
        agent_toolkit::store::load(&fixture.cache.accounts_file).expect("the saved list");
    assert_eq!(known.selected.get(&Provider::Claude), Some(&a));
    assert_eq!(fixture.tokens().len(), asked, "nothing is sent");
}

#[gpui::test]
fn numbers_held_past_a_refusal_are_marked_so(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    let watch = fixture.open(Provider::Claude, cx);
    let failed = |cx: &mut TestAppContext| {
        fixture.store.read_with(cx, |store, _| {
            store
                .seen_accounts(None)
                .get(&(Provider::Claude, Some(a.clone())))
                .map(|seen| seen.failed)
        })
    };
    assert_eq!(failed(cx), Some(false));
    drop(watch);

    fixture.refuse(claude_token("a"), 503);
    fixture.pass(1000, cx);
    fixture.age_the_holds(cx);
    let _again = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);

    assert_eq!(failed(cx), Some(true));
}

/// The one above with a reset confirmed while the switch is under way.
#[gpui::test]
fn a_reset_confirmed_calls_off_the_automatic_switch_under_way(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "used-a");
    fixture.add(Provider::Codex, "used-b");
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.auto_switch = true;
        known.select(Provider::Codex, Some(&a))
    })
    .expect("the list is saved");
    let home = fixture.home(&a);
    let out = fixture.store.update(cx, |store, cx| {
        let spent = crate::UsageWindow {
            kind: crate::WindowKind::Weekly,
            ..window(100)
        };
        let read = Part::Codex {
            outcome: Outcome::Windows(vec![spent].into()),
            home: Some(Some(home)),
            sign_in: None,
        };
        store.apply_part(read, chrono::Utc::now());
        store.switch_spent_accounts(cx);
        store.resetting.out.begin(Provider::Codex)
    });
    if let Some(switch) = fixture.store.update(cx, |store, _| {
        store._switch.iter_mut().find_map(Option::take)
    }) {
        cx.foreground_executor().block_test(switch);
    }
    fixture.settle(cx);
    drop(out);

    let known: Accounts =
        agent_toolkit::store::load(&fixture.cache.accounts_file).expect("the saved list");
    assert_eq!(known.selected.get(&Provider::Codex), Some(&a));
}

/// Once the accounts file names another account, what goes with that follows,
/// whatever reads end meanwhile.
#[gpui::test]
fn a_switch_that_was_saved_is_finished_whatever_read_ends_meanwhile(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "spent-a");
    fixture.add(Provider::Codex, "spent-b");
    fixture.add(Provider::Claude, "c");
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.auto_switch = true;
        known.select(Provider::Codex, Some(&a))
    })
    .expect("the list is saved");
    let home = fixture.home(&a);
    let spent = || {
        Outcome::Windows(
            vec![crate::UsageWindow {
                kind: crate::WindowKind::Weekly,
                ..window(100)
            }]
            .into(),
        )
    };
    fixture.store.update(cx, |store, cx| {
        let read = Part::Codex {
            outcome: spent(),
            home: Some(Some(home)),
            sign_in: None,
        };
        store.apply_part(read, chrono::Utc::now());
        store.switch_spent_accounts(cx);
    });
    let moved = |fixture: &Fixture| {
        let known: Accounts =
            agent_toolkit::store::load(&fixture.cache.accounts_file).expect("the saved list");
        known.selected.get(&Provider::Codex) != Some(&a)
    };
    let mut steps = 0;
    while !moved(&fixture) {
        assert!(cx.executor().tick(), "the switch is still under way");
        steps += 1;
        assert!(steps < 100_000);
    }

    // Claude's read ends just then, and it is spent too.
    fixture.store.update(cx, |store, cx| {
        let read = Part::Claude {
            outcome: spent(),
            answer: None,
            home: None,
            sign_in: None,
        };
        store.apply_part(read, chrono::Utc::now());
        store.switch_spent_accounts(cx);
    });
    fixture.settle(cx);

    fixture.store.read_with(cx, |store, _| {
        assert!(
            store
                .reads
                .iter()
                .flatten()
                .any(|agent| *agent == Agent::Codex),
            "the account now in use is read"
        );
        assert!(
            store.left_spent.holds(
                Provider::Codex,
                &Some(a.clone()),
                None,
                chrono::Utc::now(),
                None
            ),
            "the account left is noted as spent"
        );
    });
}
