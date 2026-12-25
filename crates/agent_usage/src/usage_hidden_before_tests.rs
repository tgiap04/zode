//! Settings files from before the later agents: "Agent Usage" was hidden by
//! switching off the seven buttons there were.

use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};
use workspace::StatusBarSettings;

use crate::{
    any_usage_shown, set_all_usage_shown, status_bar_items::TOGGLEABLE_ITEMS, tests::init_detailed,
    usage_agents::LocalAgent, usage_store::AgentUsageStore,
};

const ALL_SEVEN_OFF: &str = r#"{
    // Written by the released version.
    "status_bar": {
        "claude_usage_button": false,
        "codex_usage_button": false,
        "copilot_usage_button": false,
        "antigravity_usage_button": false,
        "opencode_go_usage_button": false,
        "gemini_usage_button": false,
        "cursor_usage_button": false
    }
}"#;

fn load(text: &str, cx: &mut TestAppContext) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store
            .set_user_settings(text, cx)
            .result()
            .expect("the file is read");
    });
}

/// `text` as the settings file stands after a switch of the menu.
fn after(
    text: &str,
    change: impl FnOnce(&mut settings::StatusBarSettingsContent),
    cx: &mut TestAppContext,
) -> String {
    cx.read_global::<SettingsStore, _>(|store, _| {
        store
            .new_text_for_update(text.to_string(), |content| {
                change(content.status_bar.get_or_insert_default())
            })
            .expect("the file is changed")
    })
}

fn shown(cx: &mut TestAppContext) -> Vec<&'static str> {
    cx.update(|cx| {
        let settings = StatusBarSettings::get_global(cx);
        TOGGLEABLE_ITEMS
            .iter()
            .filter(|item| (item.read)(settings))
            .map(|item| item.label)
            .collect()
    })
}

#[gpui::test]
fn usage_hidden_before_the_update_stays_hidden_and_unread(cx: &mut TestAppContext) {
    init_detailed(cx);
    load(ALL_SEVEN_OFF, cx);

    assert_eq!(shown(cx), Vec::<&str>::new());
    cx.update(|cx| {
        let settings = StatusBarSettings::get_global(cx);
        assert!(!any_usage_shown(settings), "the item is off the bar");
        assert_eq!(AgentUsageStore::agents_to_fetch(settings), (false, false));
        assert_eq!(LocalAgent::shown(settings), Vec::new());
    });
}

#[gpui::test]
fn one_agent_can_be_switched_on_again_alone(cx: &mut TestAppContext) {
    init_detailed(cx);
    for item in TOGGLEABLE_ITEMS {
        let text = after(ALL_SEVEN_OFF, |content| (item.write)(content, true), cx);
        load(&text, cx);
        assert_eq!(shown(cx), [item.label]);
    }
}

#[gpui::test]
fn someone_who_hid_only_some_agents_keeps_exactly_those_off(cx: &mut TestAppContext) {
    init_detailed(cx);
    load(
        &ALL_SEVEN_OFF.replace(
            r#""codex_usage_button": false"#,
            r#""codex_usage_button": true"#,
        ),
        cx,
    );
    assert_eq!(
        shown(cx),
        [
            "Codex Usage",
            "Kimi Usage",
            "MiniMax Usage",
            "Grok Usage",
            "ZCode Usage",
            "Muse Usage",
            "Mistral Vibe Usage",
            "DeepSeek Balance"
        ]
    );
}

/// The first seven switched off today, one by one, say nothing of the others.
#[gpui::test]
fn switching_off_the_last_of_the_first_agents_leaves_the_later_ones_on(cx: &mut TestAppContext) {
    init_detailed(cx);
    let first = [
        "Claude Usage",
        "Codex Usage",
        "Gemini Usage",
        "Antigravity Usage",
        "OpenCode Go Usage",
        "Cursor Usage",
        "Copilot Usage",
    ];
    let mut text = "{}".to_string();
    for item in TOGGLEABLE_ITEMS
        .iter()
        .filter(|item| first.contains(&item.label))
    {
        text = after(&text, |content| (item.write)(content, false), cx);
    }
    load(&text, cx);
    let later: Vec<_> = TOGGLEABLE_ITEMS
        .iter()
        .map(|item| item.label)
        .filter(|label| !first.contains(label))
        .collect();
    assert_eq!(shown(cx), later);
}

/// Ties the status bar's "Agent Usage" row to the table of agents.
#[gpui::test]
fn switching_the_item_off_or_on_reaches_every_agent(cx: &mut TestAppContext) {
    init_detailed(cx);
    let hidden = after("{}", |content| set_all_usage_shown(content, false), cx);
    load(&hidden, cx);
    assert_eq!(shown(cx), Vec::<&str>::new());

    let back = after(&hidden, |content| set_all_usage_shown(content, true), cx);
    load(&back, cx);
    assert_eq!(shown(cx).len(), TOGGLEABLE_ITEMS.len());
}
