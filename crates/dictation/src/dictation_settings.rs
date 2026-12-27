use settings::{DictationEngineContent, RegisterSetting, Settings, SettingsContent};

#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct DictationSettings {
    pub engine: DictationEngineContent,
    pub language: Option<String>,
    pub microphone: Option<String>,
    pub service_address: String,
    pub service_model: String,
}

impl Settings for DictationSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        // `unwrap()` is the documented contract of `Settings::from_settings`:
        // `default.json` carries every field.
        let dictation = content.dictation.clone().unwrap();
        Self {
            engine: dictation.engine.unwrap(),
            language: non_empty(dictation.language),
            microphone: non_empty(dictation.microphone),
            service_address: dictation.service_address.unwrap().trim().to_string(),
            service_model: dictation.service_model.unwrap().trim().to_string(),
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}
