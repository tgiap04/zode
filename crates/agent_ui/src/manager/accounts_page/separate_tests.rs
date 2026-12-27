//! The page is never built through `new`, which reads the user's own list.

use gpui::{TestAppContext, VisualTestContext};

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
fn a_cli_is_listed_once_it_has_an_account(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("accounts-separate-own:OpenCode").is_none(),
        "one sign-in is nothing to choose from"
    );

    let account = page.update(cx, |page, cx| {
        cx.notify();
        page.separate.add(Cli::OpenCode, "Work")
    });
    cx.run_until_parked();
    let row: &'static str = format!("accounts-separate-{}", account.id).leak();
    assert!(cx.debug_bounds(row).is_some());
    assert!(cx.debug_bounds("accounts-separate-own:OpenCode").is_some());
    assert!(cx.debug_bounds("accounts-separate-own:Kimi").is_none());
}

#[gpui::test]
fn an_account_goes_only_after_asking_and_with_its_sessions_named(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    let account = page.update(cx, |page, _| page.separate.add(Cli::OpenCode, "Work"));
    page.update_in(cx, |page, window, cx| {
        page.remove_separate(account.clone(), window, cx)
    });
    let (title, detail) = cx.pending_prompt().expect("it asks first");
    assert!(title.contains("Work"), "{title}");
    assert!(
        detail.contains("session") && detail.contains("cannot be undone"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        assert_eq!(page.separate.accounts, [account]);
        assert!(page.problem.is_none());
    });
}

#[gpui::test]
fn an_account_being_signed_in_to_is_not_removed(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    let account = page.update(cx, |page, _| page.separate.add(Cli::Kimi, "Work"));
    let signing_in = cx.update(|_, cx| account_launch::signing_in(&account.id, cx));
    page.update_in(cx, |page, window, cx| {
        page.remove_separate(account.clone(), window, cx)
    });
    assert!(!cx.has_pending_prompt());
    page.read_with(cx, |page, _| assert!(page.problem.is_some()));
    drop(signing_in);
}

/// An id that is no UUID is not one Zode wrote, whatever folder it would name.
#[gpui::test]
fn a_folder_zode_did_not_make_is_not_offered_for_removal(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    let mut account = page.update(cx, |page, _| page.separate.add(Cli::OpenCode, "Work"));
    account.id = "../elsewhere".into();
    page.update_in(cx, |page, window, cx| {
        page.remove_separate(account, window, cx)
    });
    assert!(!cx.has_pending_prompt());
    page.read_with(cx, |page, _| assert!(page.problem.is_some()));
}

#[gpui::test]
fn an_account_needs_a_name(cx: &mut TestAppContext) {
    let (page, cx) = page(cx);
    page.update_in(cx, |page, window, cx| {
        page.add_separate(Cli::OpenCode, window, cx)
    });
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        assert!(page.problem.is_some());
        assert!(page.separate.accounts.is_empty());
    });
}

#[test]
fn only_opencode_s_newer_cli_is_kept_off_the_user_s_server() {
    let mut accounts = Accounts::default();
    let args = |account: &Account, private| SignIn::Separate(account.clone()).args(private);
    let opencode = accounts.add(Cli::OpenCode, "Work");
    assert_eq!(args(&opencode, false), ["auth", "login"]);
    assert_eq!(args(&opencode, true), ["auth", "login", "--standalone"]);
    assert_eq!(
        args(&accounts.add(Cli::Devin, "Work"), false),
        ["auth", "login"]
    );
    assert_eq!(args(&accounts.add(Cli::Kimi, "Work"), false), ["login"]);
}
