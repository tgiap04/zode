use anyhow::Result;
use serde_json::{Map, Value};

use crate::migrations::migrate_settings;

/// The usage buttons Zode first shipped with. "Agent Usage" in the status bar's
/// menu switched all of them off to take the item away.
const FIRST_BUTTONS: [&str; 7] = [
    "claude_usage_button",
    "codex_usage_button",
    "copilot_usage_button",
    "antigravity_usage_button",
    "opencode_go_usage_button",
    "gemini_usage_button",
    "cursor_usage_button",
];

const LATER_BUTTONS: [&str; 7] = [
    "minimax_usage_button",
    "zcode_usage_button",
    "deepseek_usage_button",
    "grok_usage_button",
    "kimi_usage_button",
    "mistral_vibe_usage_button",
    "muse_usage_button",
];

/// Usage that was taken off the bar as a whole stays off: the later buttons
/// default to on, so a file from before them would bring the item back, and
/// with it reads of sign-ins that were never agreed to. A later button the file
/// names keeps its value, and a file with only some of the first ones off is
/// left alone.
pub fn keep_hidden_usage_hidden(value: &mut Value) -> Result<()> {
    migrate_settings(value, &mut migrate_one)
}

fn migrate_one(settings: &mut Map<String, Value>) -> Result<()> {
    let Some(Value::Object(status_bar)) = settings.get_mut("status_bar") else {
        return Ok(());
    };
    let hidden = FIRST_BUTTONS
        .iter()
        .all(|button| status_bar.get(*button) == Some(&Value::Bool(false)));
    if hidden {
        for button in LATER_BUTTONS {
            status_bar
                .entry(button)
                .or_insert_with(|| Value::Bool(false));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn migrate(mut value: Value) -> Value {
        keep_hidden_usage_hidden(&mut value).unwrap();
        value
    }

    fn all_first_off() -> Value {
        FIRST_BUTTONS
            .iter()
            .map(|button| (button.to_string(), Value::Bool(false)))
            .collect::<Map<_, _>>()
            .into()
    }

    #[test]
    fn a_later_button_the_file_names_keeps_its_value() {
        let mut status_bar = all_first_off();
        status_bar["grok_usage_button"] = json!(true);
        let migrated = migrate(json!({ "status_bar": status_bar }));
        for button in LATER_BUTTONS {
            assert_eq!(
                migrated["status_bar"][button],
                json!(button == "grok_usage_button"),
                "{button}"
            );
        }
        assert_eq!(migrate(migrated.clone()), migrated, "once is enough");
    }

    #[test]
    fn a_file_that_hid_only_some_agents_is_left_alone() {
        for shown in FIRST_BUTTONS {
            let mut named = all_first_off();
            named[shown] = json!(true);
            let mut unnamed = all_first_off();
            unnamed.as_object_mut().unwrap().remove(shown);
            for status_bar in [named, unnamed] {
                let before = json!({ "status_bar": status_bar, "vim_mode": true });
                assert_eq!(migrate(before.clone()), before, "{shown}");
            }
        }
    }

    #[test]
    fn each_block_of_settings_is_looked_at_by_itself() {
        let migrated = migrate(json!({
            "status_bar": { "claude_usage_button": false },
            "windows": { "status_bar": all_first_off() },
        }));
        assert_eq!(
            migrated["status_bar"],
            json!({ "claude_usage_button": false })
        );
        assert_eq!(
            migrated["windows"]["status_bar"]["muse_usage_button"],
            json!(false)
        );
    }
}
