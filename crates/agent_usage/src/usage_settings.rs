//! Where usage is asked about, for the agents whose key or cookie the user
//! saves.

use settings::{GlmPlanSite, MiniMaxEndpoint, RegisterSetting, Settings, SettingsContent};

#[derive(Clone, Debug, PartialEq, Eq, RegisterSetting)]
pub struct AgentUsageSettings {
    pub minimax: MiniMaxOptions,
    pub glm_plan_site: GlmPlanSite,
    /// Empty where the console is to be asked which workspaces there are.
    pub opencode_go_workspace_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MiniMaxOptions {
    pub endpoint: MiniMaxEndpoint,
    pub group_id: String,
    pub models: String,
}

impl Settings for AgentUsageSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        // `unwrap()` is the documented contract of `Settings::from_settings`:
        // `default.json` carries every field.
        let content = content.agent_usage.as_ref().unwrap();
        let minimax = content.minimax.as_ref().unwrap();
        Self {
            minimax: MiniMaxOptions {
                endpoint: minimax.endpoint.unwrap(),
                group_id: minimax.group_id.clone().unwrap(),
                models: minimax.models.clone().unwrap(),
            },
            glm_plan_site: content.glm.as_ref().unwrap().plan_site.unwrap(),
            opencode_go_workspace_id: content
                .opencode_go
                .as_ref()
                .unwrap()
                .workspace_id
                .clone()
                .unwrap(),
        }
    }
}
