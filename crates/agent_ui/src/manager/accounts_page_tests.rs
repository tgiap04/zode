//! The accounts page with numbers planted in the usage store. It is never
//! built through `new`, which reads the user's own list and sign-ins.

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use settings::SettingsStore;
use std::path::{Path, PathBuf};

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

const KEPT: &str = "Its sign-in and settings kept by Zode are deleted. Your sessions, and the \
                    account itself, are not.";

/// A Claude account under `directory` with its home set up as a launch sets it.
fn account_with_home(directory: &Path) -> (Account, PathBuf) {
    let account = Accounts::default().add(Provider::Claude, "work");
    let home = accounts::home(directory, &account).expect("an id of ours");
    accounts::prepare_home(Provider::Claude, &directory.join("own"), &home)
        .expect("the home is set up");
    (account, home)
}

/// What the question asked before `account` is removed says, which is then
/// answered with no.
fn asked_before_removing(
    page: &Entity<AccountsPage>,
    root: &Path,
    account: &Account,
    cx: &mut VisualTestContext,
) -> String {
    cx.update(|window, cx| {
        page.update(cx, |page, cx| {
            page.ask_to_remove(root.to_path_buf(), account.clone(), window, cx)
        })
    });
    cx.run_until_parked();
    let (_, detail) = cx.pending_prompt().expect("it asks first");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    detail
}

#[gpui::test]
fn removing_an_account_names_what_only_it_has(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    let directory = tempfile::tempdir().expect("a temp dir");
    let (account, home) = account_with_home(directory.path());
    assert_eq!(
        asked_before_removing(&page, directory.path(), &account, cx),
        KEPT
    );

    for file in ["plans/plan.md", "history.jsonl", "file-history/a/1"] {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().expect("in the home")).expect("a folder");
        std::fs::write(path, "x").expect("a file");
    }
    assert_eq!(
        asked_before_removing(&page, directory.path(), &account, cx),
        "Its sign-in and settings kept by Zode are deleted, and so is what only this account \
         has, for good: file-history, history.jsonl, plans. What it shares with your own setup, \
         and the account itself, are not."
    );
    assert!(home.exists(), "nothing goes until the answer is yes");
}

#[test]
fn only_eight_of_what_goes_are_named() {
    let own: Vec<String> = (0..10).map(|number| format!("entry-{number}")).collect();
    let eight = "entry-0, entry-1, entry-2, entry-3, entry-4, entry-5, entry-6, entry-7";
    let detail = removal_detail(&own[..8]);
    assert!(
        detail.contains(&format!("for good: {eight}. What")),
        "{detail}"
    );
    let detail = removal_detail(&own);
    assert!(
        detail.contains(&format!("for good: {eight} and 2 more. What")),
        "{detail}"
    );
    let detail = removal_detail(&own[..9]);
    assert!(detail.contains("entry-7 and 1 more. What"), "{detail}");
    assert_eq!(removal_detail(&[]), KEPT);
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
