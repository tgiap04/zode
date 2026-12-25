//! The accounts page with numbers planted in the usage store. It is never
//! built through `new`, which reads the user's own list and sign-ins.

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use settings::SettingsStore;

use super::*;

fn page(cx: &mut TestAppContext) -> (Entity<AccountsPage>, &mut VisualTestContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
    cx.add_window_view(|window, cx| AccountsPage::unread(WeakEntity::new_invalid(), window, cx))
}

#[gpui::test]
fn a_card_shows_its_account_s_usage_and_offers_a_refresh_once_spent(cx: &mut TestAppContext) {
    let (_page, cx) = page(cx);

    cx.update(|_, cx| agent_usage::plant_account_usage(Provider::Claude, 100, cx));
    cx.run_until_parked();

    assert!(cx.debug_bounds("accounts-usage-own:Claude").is_some());
    assert!(
        cx.debug_bounds("accounts-usage-refresh-own:Claude")
            .is_some()
    );
    assert!(cx.debug_bounds("accounts-usage-own:Codex").is_some());
    assert!(
        cx.debug_bounds("accounts-usage-refresh-own:Codex")
            .is_none(),
        "nothing has been read of it, so nothing to read again"
    );
}

#[gpui::test]
fn a_saved_account_has_its_own_gauge(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);

    page.update(cx, |page, cx| {
        page.accounts.add(Provider::Claude, "work");
        cx.notify();
    });
    cx.run_until_parked();

    let id = page.read_with(cx, |page, _| page.accounts.accounts[0].id.clone());
    let selector: &'static str = format!("accounts-usage-{id}").leak();
    assert!(cx.debug_bounds(selector).is_some());
}

#[gpui::test]
async fn the_switch_turns_claude_s_usage_checks_off(cx: &mut TestAppContext) {
    let fs = fs::FakeFs::new(cx.executor());
    fs.insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
        .await;
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let (_page, cx) = page(cx);
    cx.run_until_parked();

    let switch = cx
        .debug_bounds("accounts-claude-polling")
        .expect("the switch is drawn");
    cx.simulate_click(switch.center(), Modifiers::default());
    cx.run_until_parked();

    let written = fs::Fs::load(fs.as_ref(), paths::settings_file())
        .await
        .expect("the settings are saved");
    assert!(
        written.contains("\"claude_usage_polling\": false"),
        "{written}"
    );
}

#[gpui::test]
fn the_card_in_use_offers_a_reset_and_asks_first(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    let directory = tempfile::tempdir().expect("a temp dir");
    cx.update(|_, cx| agent_usage::plant_reset_offer(directory.path(), cx))
        .expect("a temp file");
    page.update(cx, |page, cx| {
        page.accounts.add(Provider::Codex, "other");
        cx.notify();
    });
    cx.run_until_parked();

    let other = page.read_with(cx, |page, _| page.accounts.accounts[0].id.clone());
    let other: &'static str = format!("accounts-use-reset-{other}").leak();
    assert!(cx.debug_bounds(other).is_none(), "it is not in use");
    assert!(cx.debug_bounds("accounts-use-reset-own:Claude").is_none());
    let button = cx
        .debug_bounds("accounts-use-reset-own:Codex")
        .expect("the button is drawn");
    cx.simulate_click(button.center(), Modifiers::default());
    cx.run_until_parked();

    assert!(cx.has_pending_prompt(), "nothing is used unasked");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(cx.debug_bounds("accounts-use-reset-own:Codex").is_some());
}

/// Zode can move to another account by itself while the page is open, and the
/// page's own list then still has the one before in use.
#[test]
fn the_saved_list_says_whether_the_account_removed_was_in_use() {
    let mut accounts = Accounts::default();
    let first = accounts.add(Provider::Claude, "first");
    let second = accounts.add(Provider::Claude, "second");
    accounts
        .select(Provider::Claude, Some(&first.id))
        .expect("it is listed");
    accounts
        .select(Provider::Claude, Some(&second.id))
        .expect("it is listed");

    for (account, was_in_use) in [(&second, true), (&first, false)] {
        let mut saved = accounts.clone();
        assert_eq!(take_out(&mut saved, account), was_in_use);
        assert!(saved.accounts.iter().all(|kept| kept.id != account.id));
    }
}
