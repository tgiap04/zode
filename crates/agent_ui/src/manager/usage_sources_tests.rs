//! The cards over a memory credential store. Nothing here opens the system's:
//! a test build reaches no store it was not given.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use agent_usage::SecretState;
use anyhow::{Result, anyhow};
use credentials_provider::CredentialsProvider;
use gpui::{
    AsyncApp, ClipboardItem, Entity, Focusable as _, KeyBinding, KeyUpEvent, Keystroke, Modifiers,
    TestAppContext, VisualTestContext,
};
use serde_json::json;
use settings::SettingsStore;
use zode_credentials_provider::ZodeCredentialsProvider;

use super::*;

const TYPED: &str = "sk-made-up-typed";

#[derive(Default)]
struct Keychain {
    items: Mutex<BTreeMap<String, (String, Vec<u8>)>>,
    refuse_writes: AtomicBool,
    refuse_deletes: AtomicBool,
}

impl Keychain {
    fn holds(&self, text: &str) -> bool {
        self.items
            .lock()
            .unwrap()
            .values()
            .any(|(_, secret)| secret.as_slice() == text.as_bytes())
    }

    fn len(&self) -> usize {
        self.items.lock().unwrap().len()
    }
}

impl CredentialsProvider for Keychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        Box::pin(async move { Ok(self.items.lock().unwrap().get(url).cloned()) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            if self.refuse_writes.load(Ordering::SeqCst) {
                return Err(anyhow!("refused"));
            }
            self.items
                .lock()
                .unwrap()
                .insert(url.to_string(), (username.to_string(), password.to_vec()));
            Ok(())
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            if self.refuse_deletes.load(Ordering::SeqCst) {
                return Err(anyhow!("refused"));
            }
            self.items.lock().unwrap().remove(url);
            Ok(())
        })
    }
}

fn cards(
    facts: Facts,
    cx: &mut TestAppContext,
) -> (Entity<UsageSources>, Arc<Keychain>, &mut VisualTestContext) {
    let keychain = Arc::new(Keychain::default());
    let provider = keychain.clone();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        cx.set_global(ZodeCredentialsProvider(provider));
        cx.set_global(db::AppDatabase::test_new());
    });
    let (view, cx) = cx.add_window_view(|window, cx| UsageSources::new(facts, window, cx));
    // A window nobody looks at reports no focus to leave.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (view, keychain, cx)
}

fn field(view: &Entity<UsageSources>, cx: &mut VisualTestContext) -> Entity<SecretField> {
    view.read_with(cx, |view, _| view.deepseek_key.clone())
}

fn type_in(field: &Entity<SecretField>, text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let input = field.read(cx).input.clone();
        window.focus(&input.focus_handle(cx), cx);
        input.update(cx, |input, cx| input.set_text(text, window, cx));
    });
    cx.run_until_parked();
}

fn save(field: &Entity<SecretField>, text: &str, cx: &mut VisualTestContext) {
    type_in(field, text, cx);
    cx.update(|window, cx| field.update(cx, |field, cx| field.save(window, cx)));
    cx.run_until_parked();
}

fn forget(field: &Entity<SecretField>, cx: &mut VisualTestContext) {
    field.update(cx, |field, cx| field.forget(cx));
    cx.run_until_parked();
}

fn typed(field: &Entity<SecretField>, cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| field.read(cx).input.read(cx).text(cx))
}

fn shown(
    field: &Entity<SecretField>,
    cx: &mut VisualTestContext,
) -> (Option<SecretState>, Option<String>) {
    field.read_with(cx, |field, _| {
        (field.state, field.problem.as_ref().map(ToString::to_string))
    })
}

#[gpui::test]
fn a_saved_key_leaves_nothing_in_its_field(cx: &mut TestAppContext) {
    let (view, keychain, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    assert_eq!(shown(&field, cx), (Some(SecretState::NotSaved), None));
    assert!(
        cx.debug_bounds("usage-forget-DeepSeekApiKey").is_none(),
        "there is nothing to forget"
    );

    type_in(&field, TYPED, cx);
    let button = cx
        .debug_bounds("usage-save-DeepSeekApiKey")
        .expect("the button is drawn");
    cx.simulate_click(button.center(), Modifiers::default());
    cx.run_until_parked();

    assert!(keychain.holds(TYPED));
    assert_eq!(typed(&field, cx), "");
    assert_eq!(shown(&field, cx), (Some(SecretState::Saved), None));
    assert!(
        cx.debug_bounds("usage-state-DeepSeekApiKey-Some(Saved)")
            .is_some()
    );

    // Undoing in the field gives nothing back.
    cx.dispatch_action(editor::actions::Undo);
    cx.run_until_parked();
    assert_eq!(typed(&field, cx), "");
}

#[gpui::test]
fn what_is_typed_cannot_be_copied_out(cx: &mut TestAppContext) {
    let (view, _, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    cx.write_to_clipboard(ClipboardItem::new_string("untouched".into()));
    type_in(&field, TYPED, cx);

    cx.dispatch_action(editor::actions::SelectAll);
    cx.dispatch_action(editor::actions::Copy);
    cx.dispatch_action(editor::actions::CopyAndTrim);
    cx.dispatch_action(editor::actions::Cut);
    cx.dispatch_action(editor::actions::KillRingCut);
    cx.dispatch_action(editor::actions::CutToEndOfLine::default());
    // This one reads the text behind the mask.
    cx.dispatch_action(editor::actions::CopyHighlightJson);
    cx.run_until_parked();

    let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(clipboard.as_deref(), Some("untouched"));
    assert_eq!(typed(&field, cx), TYPED, "nor cut away");
}

#[gpui::test]
fn a_save_that_fails_is_told_on_the_card_and_keeps_no_copy(cx: &mut TestAppContext) {
    let (view, keychain, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    keychain.refuse_writes.store(true, Ordering::SeqCst);

    save(&field, TYPED, cx);

    let (state, problem) = shown(&field, cx);
    assert_eq!(state, Some(SecretState::NotSaved));
    let problem = problem.expect("the failure is shown");
    assert_eq!(
        problem,
        "The value could not be saved to the system's credential store. Paste it again to retry."
    );
    assert_eq!(typed(&field, cx), "");
    assert!(cx.debug_bounds("usage-problem-DeepSeekApiKey").is_some());

    save(&field, "  ", cx);
    assert_eq!(
        shown(&field, cx).1.as_deref(),
        Some("DeepSeek API key is required. Paste it again to retry.")
    );
}

#[gpui::test]
fn forgetting_deletes_and_a_refusal_leaves_the_button_to_press_again(cx: &mut TestAppContext) {
    let (view, keychain, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    save(&field, TYPED, cx);

    keychain.refuse_deletes.store(true, Ordering::SeqCst);
    forget(&field, cx);

    let (state, problem) = shown(&field, cx);
    assert_eq!(state, Some(SecretState::NotRemoved));
    assert!(
        problem.is_some_and(|problem| problem.contains("could not be deleted")),
        "told why"
    );
    assert!(cx.debug_bounds("usage-forget-DeepSeekApiKey").is_some());

    keychain.refuse_deletes.store(false, Ordering::SeqCst);
    forget(&field, cx);

    assert_eq!(shown(&field, cx), (Some(SecretState::NotSaved), None));
    assert_eq!(keychain.len(), 0);
    assert!(cx.debug_bounds("usage-forget-DeepSeekApiKey").is_none());
}

#[gpui::test]
fn what_is_saved_is_told_as_the_cards_are_opened(cx: &mut TestAppContext) {
    let (view, _, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    save(&field, TYPED, cx);

    let again =
        cx.update(|window, cx| cx.new(|cx| UsageSources::new(Facts::default(), window, cx)));
    let opened = self::field(&again, cx);

    assert_eq!(shown(&opened, cx), (Some(SecretState::Saved), None));
    assert_eq!(typed(&opened, cx), "", "never refilled");
    opened.read_with(cx, |field, _| assert!(field.is_saved()));
}

#[gpui::test]
fn only_a_build_that_keeps_secrets_in_a_file_says_so(cx: &mut TestAppContext) {
    let (_view, _, cx) = cards(Facts::default(), cx);
    assert!(cx.debug_bounds("usage-plain-file").is_none());
}

#[gpui::test]
fn a_dev_build_says_where_it_keeps_them(cx: &mut TestAppContext) {
    let facts = Facts {
        plain_file: true,
        ..Facts::default()
    };
    let (_view, _, cx) = cards(facts, cx);
    assert!(cx.debug_bounds("usage-plain-file").is_some());
}

#[gpui::test]
async fn a_setting_is_written_once_its_field_is_left(cx: &mut TestAppContext) {
    let fs = fs::FakeFs::new(cx.executor());
    fs.insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
        .await;
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let (view, _, cx) = cards(Facts::default(), cx);
    let workspace = view.read_with(cx, |view, _| view.workspace.clone());
    let written = async || {
        fs::Fs::load(fs.as_ref(), paths::settings_file())
            .await
            .expect("the settings are there")
    };

    cx.update(|window, cx| {
        let input = workspace.read(cx).input.clone();
        window.focus(&input.focus_handle(cx), cx);
        input.update(cx, |input, cx| input.set_text(" wrk_made1 ", window, cx));
    });
    cx.run_until_parked();
    assert_eq!(written().await, "{}", "not as it is typed");

    cx.update(|window, _| window.blur());
    cx.run_until_parked();

    let written = written().await;
    assert!(
        written.contains("\"workspace_id\": \"wrk_made1\""),
        "{written}"
    );
}

/// Closing the window leaves no field, so what was typed is written then.
#[gpui::test]
async fn a_setting_typed_as_the_cards_close_is_still_written(cx: &mut TestAppContext) {
    let fs = fs::FakeFs::new(cx.executor());
    fs.insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
        .await;
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let (view, _, cx) = cards(Facts::default(), cx);
    let group = view.read_with(cx, |view, _| view.group_id.clone());

    cx.update(|window, cx| {
        let input = group.read(cx).input.clone();
        input.update(cx, |input, cx| input.set_text("made-up-group", window, cx));
    });
    drop((view, group));
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();

    let written = fs::Fs::load(fs.as_ref(), paths::settings_file())
        .await
        .expect("the settings are there");
    assert!(
        written.contains("\"group_id\": \"made-up-group\""),
        "{written}"
    );
}

/// The keys the app binds, as the window would get them.
fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    let released = keys.rsplit(' ').next().unwrap_or_default();
    // A focused button is pressed as the key comes up.
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(released).unwrap(),
    });
    cx.run_until_parked();
}

fn bind_keys(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.bind_keys([
            KeyBinding::new("enter", menu::Confirm, None),
            KeyBinding::new("tab", menu::SelectNext, None),
            KeyBinding::new("shift-tab", menu::SelectPrevious, None),
            KeyBinding::new("tab", editor::actions::Tab, Some("Editor")),
            KeyBinding::new("shift-tab", editor::actions::Backtab, Some("Editor")),
        ]);
    });
}

#[gpui::test]
fn save_is_reached_with_tab_from_its_field(cx: &mut TestAppContext) {
    let (view, keychain, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    bind_keys(cx);
    type_in(&field, TYPED, cx);

    press("tab", cx);
    let still_in_field = cx.update(|window, cx| {
        field
            .read(cx)
            .input
            .focus_handle(cx)
            .contains_focused(window, cx)
    });
    assert!(!still_in_field, "tab goes on to the button");
    press("enter", cx);

    assert!(keychain.holds(TYPED));
    assert_eq!(shown(&field, cx), (Some(SecretState::Saved), None));
}

#[gpui::test]
fn enter_on_forget_forgets_and_saves_nothing(cx: &mut TestAppContext) {
    let (view, keychain, cx) = cards(Facts::default(), cx);
    let field = field(&view, cx);
    bind_keys(cx);
    save(&field, TYPED, cx);
    type_in(&field, "sk-made-up-other", cx);

    press("tab tab", cx);
    press("enter", cx);

    assert_eq!(keychain.len(), 0);
    assert_eq!(shown(&field, cx), (Some(SecretState::NotSaved), None));
    assert_eq!(
        typed(&field, cx),
        "sk-made-up-other",
        "not taken as a new one"
    );
}

/// The accounts page can be open in two windows.
#[gpui::test]
fn what_is_saved_in_one_window_is_seen_in_the_other(cx: &mut TestAppContext) {
    let (view, _, cx) = cards(Facts::default(), cx);
    let here = field(&view, cx);
    let there = cx.update(|window, cx| {
        let words = Words {
            title: "API key",
            placeholder: "",
            forget: "Forget key",
        };
        cx.new(|cx| SecretField::new(SavedSecret::DeepSeekApiKey, words, window, cx))
    });
    cx.run_until_parked();

    save(&here, TYPED, cx);
    assert_eq!(shown(&there, cx).0, Some(SecretState::Saved));

    forget(&here, cx);
    assert_eq!(shown(&there, cx).0, Some(SecretState::NotSaved));
}

/// One each for the agents that sign in for themselves, as in Orca.
#[gpui::test]
fn every_agent_read_through_its_own_sign_in_has_a_card(cx: &mut TestAppContext) {
    let (_view, _, cx) = cards(Facts::default(), cx);
    for agent in [
        "usage-card-gemini",
        "usage-card-antigravity-acp",
        "usage-card-grok",
        "usage-card-cursor",
        "usage-card-github-copilot-cli",
        "usage-card-mistral-vibe",
    ] {
        assert!(cx.debug_bounds(agent).is_some(), "{agent}");
    }
}

/// The store has a word for its watchers many times a read, and what is saved is
/// kept in the database.
#[gpui::test]
fn what_is_saved_is_looked_up_only_once_a_secret_changed(cx: &mut TestAppContext) {
    let (view, _, cx) = cards(Facts::default(), cx);
    let here = field(&view, cx);
    let there =
        cx.update(|window, cx| cx.new(|cx| UsageSources::new(Facts::default(), window, cx)));
    let there = field(&there, cx);
    save(&here, TYPED, cx);
    assert_eq!(shown(&there, cx).0, Some(SecretState::Saved), "it is told");

    // What a look at the database would put right.
    there.update(cx, |field, _| field.state = None);
    cx.update(|_, cx| {
        agent_usage::plant_account_usage(agent_toolkit::accounts::Provider::Claude, 9, cx)
    });
    cx.run_until_parked();
    assert_eq!(shown(&there, cx).0, None);

    forget(&here, cx);
    assert_eq!(shown(&there, cx).0, Some(SecretState::NotSaved));
}

/// The cards in the page that scrolls them, as they stand in the manager.
struct InAPage(Entity<UsageSources>);

impl Render for InAPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::manager::parts::page("Accounts", "About them.", None).child(self.0.clone())
    }
}

#[gpui::test]
fn a_field_is_as_wide_as_its_card_where_the_words_beside_it_wrap(cx: &mut TestAppContext) {
    let (view, _, cx) = cards(Facts::default(), cx);
    cx.update(|window, cx| {
        window.replace_root(cx, |_, _| InAPage(view));
    });
    for width in [560., 700., 820., 1000.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(3000.)));
        cx.run_until_parked();
        let mut right = |selector: &'static str| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is not drawn"))
                .right()
        };
        // Inside the page's padding, the card's and its line.
        let edge = gpui::px(width - 24. - 16. - 1.);
        for save in [
            "usage-save-DeepSeekApiKey",
            "usage-save-MiniMaxCookie",
            "usage-save-MiniMaxApiKey",
            "usage-save-OpenCodeGoApiKey",
            "usage-save-OpenCodeGoCookie",
        ] {
            assert_eq!(right(save), edge, "{save} in {width}");
        }
    }
}
