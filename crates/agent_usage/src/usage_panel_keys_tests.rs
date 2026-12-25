//! The keys inside a row's detail: into it from the row, up and down it, and
//! out again, as in Orca's menu, whose rows are items.

use agent_toolkit::accounts::{Accounts, Provider};
use gpui::{TestAppContext, VisualTestContext};
use http_client::{FakeHttpClient, Response};

use super::{Shown, shown_over};
use crate::{
    AgentUsageStore,
    codex_auth::tests::{signed_in, token},
    tests::init_detailed,
    usage_cache::UsageCache,
    usage_store::tests::switch_local_usage_off,
};

struct Fixture {
    _directory: tempfile::TempDir,
    accounts_file: std::path::PathBuf,
    ids: Vec<String>,
}

/// The panel over temp accounts: each a name and whether it is signed in.
fn with_accounts<'a>(
    provider: Provider,
    accounts: &[(&str, bool)],
    cx: &'a mut TestAppContext,
) -> (Fixture, Shown<'a>) {
    let directory = tempfile::tempdir().expect("a temp dir");
    let cache = UsageCache::under(directory.path());
    let mut ids = Vec::new();
    for (name, is_signed_in) in accounts {
        let saved = agent_toolkit::store::update(&cache.accounts_file, |known: &mut Accounts| {
            known.add(provider, name);
            Ok(())
        })
        .expect("the list is saved");
        let added = saved.accounts.last().expect("just added").clone();
        let home = agent_toolkit::accounts::home(&cache.accounts_root, &added).expect("a home");
        std::fs::create_dir_all(&home).expect("a temp dir");
        if *is_signed_in {
            let files = match provider {
                Provider::Claude => vec![
                    (
                        ".claude.json",
                        format!(
                            r#"{{"oauthAccount":{{"emailAddress":"{name}@made-up.example"}}}}"#
                        ),
                    ),
                    (
                        ".credentials.json",
                        r#"{"claudeAiOauth":{"accessToken":"made-up-token","subscriptionType":"max"}}"#
                            .to_string(),
                    ),
                ],
                Provider::Codex => vec![("auth.json", signed_in(&token(name, None)))],
            };
            for (file, contents) in files {
                std::fs::write(home.join(file), contents).expect("a temp file");
            }
        }
        ids.push(added.id);
    }
    cx.update(|cx| {
        cx.set_http_client(FakeHttpClient::create(|_| async {
            Ok(Response::builder().status(500).body("".into())?)
        }))
    });
    let fixture = Fixture {
        accounts_file: cache.accounts_file.clone(),
        _directory: directory,
        ids,
    };
    // The sign-in files are read on real threads.
    cx.executor().allow_parking();
    init_detailed(cx);
    switch_local_usage_off(cx);
    let panel = shown_over(cx, AgentUsageStore::test_with_cache(cache));
    (fixture, panel)
}

impl Fixture {
    fn selected(&self, provider: Provider) -> Option<String> {
        let known: Accounts =
            agent_toolkit::store::load(&self.accounts_file).expect("the saved list");
        known.selected.get(&provider).cloned()
    }
}

/// Selects the row of `agent` with the arrows.
fn walk_to_row(panel: &mut Shown<'_>, agent: &'static str) {
    let selector: &'static str = format!("usage-row-selected-{agent}").leak();
    for _ in 0..12 {
        if panel.drawn(selector) {
            return;
        }
        panel.press(menu::SelectNext);
    }
    panel.press(menu::SelectPrevious);
    assert!(panel.drawn(selector), "{agent} is not reached");
}

/// Presses down until the keys are on `item` of the detail.
fn walk_to(panel: &mut Shown<'_>, item: &'static str) -> Vec<bool> {
    let mut passed_unit = Vec::new();
    for _ in 0..12 {
        if panel.drawn(item) {
            return passed_unit;
        }
        panel.press(menu::SelectNext);
        passed_unit.push(panel.drawn("usage-detail-at-unit"));
    }
    panic!("{item} is not reached");
}

fn in_detail(cx: &mut VisualTestContext) -> bool {
    [
        "usage-detail-at-refresh",
        "usage-detail-at-unit",
        "usage-detail-at-accounts",
    ]
    .into_iter()
    .any(|selector| cx.debug_bounds(selector).is_some())
}

#[gpui::test]
fn the_keys_go_into_a_row_s_detail_choose_an_account_and_come_back(cx: &mut TestAppContext) {
    let (fixture, mut panel) = with_accounts(Provider::Claude, &[("work", true)], cx);
    walk_to_row(&mut panel, "claude-acp");
    assert!(!panel.drawn("usage-detail"));

    panel.press(menu::SelectChild);
    assert!(panel.drawn("usage-detail"), "right opens the detail");
    assert!(in_detail(panel.cx), "and goes into it");

    let passed = walk_to(&mut panel, "usage-detail-at-account-work");
    assert!(
        passed.contains(&true),
        "the side of the figures is passed on the way"
    );
    panel.press(menu::Confirm);
    assert_eq!(
        fixture.selected(Provider::Claude).as_ref(),
        Some(&fixture.ids[0])
    );

    panel.press(menu::SelectParent);
    assert!(panel.drawn("usage-row-selected-claude-acp"));
    assert!(!in_detail(panel.cx), "left comes back to the row");
    assert_eq!(panel.reached(), (0, 0, 0));
}

#[gpui::test]
fn enter_on_a_row_goes_into_its_detail_and_escape_closes(cx: &mut TestAppContext) {
    let (_fixture, mut panel) = with_accounts(Provider::Claude, &[("work", true)], cx);
    walk_to_row(&mut panel, "claude-acp");

    panel.press(menu::Confirm);
    assert!(panel.drawn("usage-detail"));
    assert!(in_detail(panel.cx));

    panel.press(menu::Cancel);
    assert_eq!(panel.reached(), (0, 0, 1));
}

#[gpui::test]
fn enter_on_a_signed_out_account_and_on_the_footer_opens_the_manager(cx: &mut TestAppContext) {
    let (_fixture, mut panel) =
        with_accounts(Provider::Claude, &[("work", true), ("spare", false)], cx);
    walk_to_row(&mut panel, "claude-acp");
    panel.press(menu::SelectChild);

    walk_to(&mut panel, "usage-detail-at-account-spare");
    panel.press(menu::Confirm);
    assert_eq!(panel.reached(), (1, 0, 1));

    walk_to(&mut panel, "usage-detail-at-accounts");
    panel.press(menu::SelectNext);
    assert!(
        panel.drawn("usage-detail-at-accounts"),
        "the last one stays"
    );
    panel.press(menu::Confirm);
    assert_eq!(panel.reached(), (2, 0, 2));
}

/// Codex's unavailable row is chosen like any other, and its Sign in is a
/// thing of its own.
#[gpui::test]
fn the_sign_in_of_a_codex_account_is_reached_by_key(cx: &mut TestAppContext) {
    let (_fixture, mut panel) = with_accounts(Provider::Codex, &[("broken", true)], cx);
    panel.cx.run_until_parked();
    walk_to_row(&mut panel, "codex-acp");
    panel.press(menu::SelectChild);

    walk_to(&mut panel, "usage-detail-at-sign-in-broken");
    panel.press(menu::Confirm);
    assert_eq!(panel.reached(), (1, 0, 1));
}

/// A card being read again pulses, as Orca's panel does.
#[gpui::test]
fn a_card_being_read_again_pulses(cx: &mut TestAppContext) {
    let mut panel = super::shown(cx);
    panel.click("usage-row-claude-acp");
    assert!(panel.drawn("usage-detail"));
    assert!(!panel.drawn("usage-detail-pulsing"));

    crate::tests::change(&panel.store, panel.cx, |store| {
        store.begin_test_read(vec![crate::usage_schedule::Agent::Claude])
    });

    assert!(panel.drawn("usage-detail-pulsing"));
}

/// In a short window the item the keys are on is scrolled to.
#[gpui::test]
fn the_keys_bring_what_they_are_on_into_view(cx: &mut TestAppContext) {
    let accounts = [
        ("one", true),
        ("two", true),
        ("three", true),
        ("four", true),
    ];
    let (_fixture, mut panel) = with_accounts(Provider::Claude, &accounts, cx);
    panel
        .cx
        .simulate_resize(gpui::size(gpui::px(900.), gpui::px(300.)));
    panel.cx.run_until_parked();
    walk_to_row(&mut panel, "claude-acp");
    panel.press(menu::SelectChild);

    walk_to(&mut panel, "usage-detail-at-accounts");

    let within = panel
        .cx
        .debug_bounds("usage-detail")
        .expect("the detail is drawn");
    let footer = panel
        .cx
        .debug_bounds("usage-detail-at-accounts")
        .expect("the footer is drawn");
    assert!(
        footer.top() >= within.top() - gpui::px(1.)
            && footer.bottom() <= within.bottom() + gpui::px(1.),
        "{footer:?} within {within:?}"
    );
}
