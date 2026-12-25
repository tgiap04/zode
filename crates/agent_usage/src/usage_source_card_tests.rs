use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};

use super::*;
use crate::{
    Balance, DEEPSEEK_AGENT_ID, Failure, FailureKind, Money, Outcome, Reading, UsageWindow,
    WindowKind,
    usage_agents::LocalAgent,
    usage_store::{AgentUsageStore, GlobalAgentUsageStore, tests::init_settings},
};

fn store(cx: &mut TestAppContext) -> Entity<AgentUsageStore> {
    init_settings(cx);
    cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));
    let store = cx.new(|_| AgentUsageStore::test_new());
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(store.clone())));
    store
}

fn apply(store: &Entity<AgentUsageStore>, outcome: Outcome, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| {
        store.apply_local(LocalAgent::DeepSeek, outcome, chrono::Utc::now());
        cx.notify();
    });
}

fn source(cx: &mut TestAppContext) -> UsageSource {
    cx.update(|cx| usage_source(DEEPSEEK_AGENT_ID, cx))
        .expect("there is a store")
}

fn has_block(cx: &mut TestAppContext) -> bool {
    let source = source(cx);
    cx.update(|cx| usage_source_block(&source, cx).is_some())
}

fn balance() -> Outcome {
    Outcome::Windows(Reading {
        windows: vec![UsageWindow {
            percent: 10,
            resets_at: None,
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
        }],
        plan: Some("pro".into()),
        balance: Some(Balance::Money(Money {
            minor: 100,
            exponent: 2,
            currency: "USD".into(),
        })),
        ..Default::default()
    })
}

#[gpui::test]
fn an_agent_with_nothing_to_show_has_no_block(cx: &mut TestAppContext) {
    let store = store(cx);
    apply(&store, Outcome::Absent, cx);

    assert!(!source(cx).has_numbers());
    assert_eq!(source(cx).refreshed(), None);
    assert_eq!(source(cx).switched_off(), None);
    assert!(!has_block(cx));
}

#[gpui::test]
fn numbers_and_failures_each_make_a_block(cx: &mut TestAppContext) {
    let store = store(cx);
    apply(&store, balance(), cx);

    assert!(source(cx).has_numbers());
    assert!(source(cx).refreshed().is_some());
    assert!(has_block(cx));

    apply(
        &store,
        Outcome::Clear(Failure::new(FailureKind::StaleToken, "refused")),
        cx,
    );
    assert!(!source(cx).has_numbers());
    assert!(has_block(cx), "why there are none is said");
}

#[gpui::test]
fn an_agent_switched_off_in_the_status_bar_is_named_as_such(cx: &mut TestAppContext) {
    store(cx);
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content
                    .status_bar
                    .get_or_insert_default()
                    .deepseek_usage_button = Some(false);
            });
        });
    });

    assert_eq!(source(cx).switched_off(), Some("DeepSeek Balance"));
    assert!(!has_block(cx));
}

#[gpui::test]
fn who_is_signed_in_is_said_only_where_a_read_told(cx: &mut TestAppContext) {
    let store = store(cx);
    assert_eq!(source(cx).standing(), SourceStanding::Unknown, "not read");

    let failed = |kind| Outcome::Keep(Failure::new(kind, "x"));
    for (outcome, standing) in [
        (Outcome::Absent, SourceStanding::SignedOut),
        (balance(), SourceStanding::SignedIn),
        (failed(FailureKind::Network), SourceStanding::Unknown),
        (
            failed(FailureKind::MissingCredentials),
            SourceStanding::SignedOut,
        ),
    ] {
        let said = format!("{outcome:?}");
        apply(&store, outcome, cx);
        assert_eq!(source(cx).standing(), standing, "{said}");
    }
}
