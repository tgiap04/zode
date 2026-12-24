pub use settings::OpenLinksIn;
use settings::{RegisterSetting, Settings};
use std::path::PathBuf;

/// The settings for the in-IDE browser.
#[derive(Clone, Debug, RegisterSetting)]
pub struct BrowserSettings {
    pub open_links_in: OpenLinksIn,
    pub unload_hidden_tabs_after_minutes: u64,
    pub search_url: String,
    pub forward_remote_localhost: bool,
    pub agent_urls_open_in_ide: bool,
    pub agent_browser_tools: bool,
    pub devtools_capture: bool,
    pub password_manager: bool,
    pub chromium_path: Option<String>,
}

impl BrowserSettings {
    /// The `chromium_path` setting, with `~` spelled out.
    pub(crate) fn chromium_program(&self) -> Option<PathBuf> {
        let program = self.chromium_path.as_ref()?;
        Some(PathBuf::from(shellexpand::tilde(program).as_ref()))
    }
}

impl Settings for BrowserSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let browser = content.browser.clone().unwrap_or_default();
        Self {
            open_links_in: browser.open_links_in.unwrap_or_default(),
            unload_hidden_tabs_after_minutes: browser
                .unload_hidden_tabs_after_minutes
                .unwrap_or(10),
            search_url: browser
                .search_url
                .unwrap_or_else(|| crate::browser_url::DEFAULT_SEARCH_URL.to_string()),
            forward_remote_localhost: browser.forward_remote_localhost.unwrap_or(true),
            agent_urls_open_in_ide: browser.agent_urls_open_in_ide.unwrap_or(true),
            agent_browser_tools: browser.agent_browser_tools.unwrap_or(true),
            devtools_capture: browser.devtools_capture.unwrap_or(true),
            password_manager: browser.password_manager.unwrap_or(false),
            chromium_path: browser.chromium_path.filter(|path| !path.trim().is_empty()),
        }
    }
}
