//! The plan ZCode's app is signed in to, from its `v2` folder. Ported from
//! Orca's `zcode-v2-plan-credentials.ts` and `zcode-v2-personal-overlay.ts`
//! (MIT).

use std::{collections::HashMap, io, path::Path};

use serde::{Deserialize, Deserializer, de::IgnoredAny};

use crate::{
    usage_machine::Machine,
    usage_secrets::Secret,
    zcode_cipher::{self, Refusal},
    zcode_credentials::{
        BIGMODEL_ORIGIN, Found, MAX_FILE_BYTES, Plan, ZAI_ORIGIN, plan_for, read_capped, user_path,
    },
};

const PLAN_PROVIDERS: [(&str, &str); 2] = [
    ("account:zai-individual-coding-plan", ZAI_ORIGIN),
    ("account:bigmodel-individual-coding-plan", BIGMODEL_ORIGIN),
];

/// `None` where the app has written no config, which leaves the terminal
/// program's to be asked.
pub(crate) fn from_app(machine: &Machine) -> Option<Found> {
    let data = machine
        .variable("ZCODE_DATA_BASE_DIR")
        .and_then(|named| user_path(&named, &machine.home))
        .unwrap_or_else(|| machine.home.clone());
    let folder = data.join(".zcode").join("v2");
    let config_path = machine
        .variable("ZCODE_PERSONAL_PROVIDER_CONFIG_FILE")
        .and_then(|named| user_path(named.trim(), &machine.home))
        .unwrap_or_else(|| folder.join("provider_config.json"));
    let config = match read_capped(&config_path, MAX_FILE_BYTES) {
        Ok(config) => config,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => return Some(Found::Unreadable),
    };
    Some(match chosen_plan(machine, &folder, &config) {
        Ok(Some(plan)) => Found::Plan(plan),
        Ok(None) => Found::Nothing,
        Err(Refusal::OsKeychain) => Found::OsKeychain,
        Err(Refusal::Unreadable) => Found::Unreadable,
    })
}

fn chosen_plan(machine: &Machine, folder: &Path, config: &[u8]) -> Result<Option<Plan>, Refusal> {
    let Some(provider) = selected_provider(config).ok_or(Refusal::Unreadable)? else {
        return Ok(None);
    };
    let Some((_, origin)) = PLAN_PROVIDERS.iter().find(|(known, _)| *known == provider) else {
        return Ok(None);
    };
    let store = read_capped(&folder.join("credentials.json"), MAX_FILE_BYTES)
        .map_err(|_| Refusal::Unreadable)?;
    let store: HashMap<String, Secret> =
        serde_json::from_slice(&store).map_err(|_| Refusal::Unreadable)?;
    let open = |name: String| match store.get(&name).filter(|sealed| !sealed.is_empty()) {
        Some(sealed) => zcode_cipher::open(sealed, machine, folder).map(Some),
        None => Ok(None),
    };

    let Some(account) = open(format!("account-provider:{provider}:identity"))? else {
        return Ok(None);
    };
    let account = account.trim();
    if account.is_empty() {
        return Ok(None);
    }
    let Some(key) = open(format!(
        "account-provider:coding-plan:{provider}:account:{}:api-key",
        uri_component(account)
    ))?
    else {
        return Ok(None);
    };
    plan_for(&key, origin, &format!("{provider}\n{account}"))
        .map(Some)
        .ok_or(Refusal::Unreadable)
}

/// JavaScript's `encodeURIComponent`, which names the key in ZCode's store.
fn uri_component(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                char::from(byte).to_string()
            }
            _ if byte.is_ascii_alphanumeric() => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A field ZCode's schema lets be left out and never be `null`.
fn never_null<'de, D: Deserializer<'de>, Value: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

// The whole of ZCode's schema is held to, as ZCode does before it believes the
// account chosen in it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Overlay {
    schema_version: u64,
    config: OverlayConfig,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OverlayConfig {
    #[serde(default, deserialize_with = "never_null")]
    provider_order: Option<Vec<String>>,
    provider_config_rules: ProviderRules,
    model_config_rules: ModelRules,
    #[serde(default, deserialize_with = "never_null")]
    default_model_selection: Option<Selection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProviderRules {
    provider_rules: Vec<ProviderRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProviderRule {
    provider_id: String,
    template_id: Option<String>,
    provider_name: Option<String>,
    #[serde(default, rename = "enabled", deserialize_with = "never_null")]
    _enabled: Option<bool>,
    config: HashMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ModelRules {
    provider_model_rules: Vec<ModelRule>,
    manual_provider_model_rules: Vec<ModelRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ModelRule {
    provider_id: String,
    model_id: String,
    config: HashMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Selection {
    provider_id: String,
    model_id: String,
    #[serde(default, deserialize_with = "never_null")]
    options: Option<SelectionOptions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SelectionOptions {
    #[serde(default, deserialize_with = "never_null")]
    reasoning_level: Option<String>,
}

/// The chosen provider. `None` for a config that is not ZCode's, `Some(None)`
/// for one with no choice Zode can follow.
fn selected_provider(config: &[u8]) -> Option<Option<String>> {
    let Overlay {
        schema_version,
        config,
    } = serde_json::from_slice(config).ok()?;
    let providers = &config.provider_config_rules.provider_rules;
    let models = &config.model_config_rules;
    let all_models = || {
        models
            .provider_model_rules
            .iter()
            .chain(&models.manual_provider_model_rules)
    };
    let present = |value: &Option<String>| value.as_deref() != Some("");
    let well_formed = schema_version == 1
        && config
            .provider_order
            .iter()
            .flatten()
            .all(|id| !id.is_empty())
        && providers.iter().all(|rule| {
            !rule.provider_id.is_empty()
                && present(&rule.template_id)
                && present(&rule.provider_name)
        })
        && all_models().all(|rule| !rule.provider_id.is_empty() && !rule.model_id.is_empty())
        && config.default_model_selection.iter().all(|selection| {
            let level = selection
                .options
                .as_ref()
                .and_then(|options| options.reasoning_level.as_deref());
            !selection.provider_id.trim().is_empty()
                && !selection.model_id.trim().is_empty()
                && level.is_none_or(|level| !level.trim().is_empty())
        });
    let repeated = providers.iter().enumerate().any(|(index, rule)| {
        providers
            .iter()
            .skip(index + 1)
            .any(|other| other.provider_id == rule.provider_id)
    });
    if !well_formed || repeated {
        return None;
    }
    // Rules that change a provider or add models are not followed here.
    let customised = providers.iter().any(|rule| !rule.config.is_empty())
        || models
            .provider_model_rules
            .iter()
            .any(|rule| !rule.config.is_empty())
        || !models.manual_provider_model_rules.is_empty();
    Some(
        config
            .default_model_selection
            .filter(|_| !customised)
            .map(|selection| selection.provider_id.trim().to_string()),
    )
}
