use collections::HashMap;
use gpui::WindowId;
use std::path::{Path, PathBuf};
use workspace::{AGENT_WINDOW_ENV_VAR, InIdeBrowser};

/// The variables an agent tab adds to its agent's environment so the links
/// its tools open (a dev server's `--open`, a test report) land in a browser
/// tab inside the IDE: `BROWSER` names the `zode` CLI, which hands the link to
/// this app, and the window id keeps the tab next to the agent.
///
/// Empty when the IDE cannot hold the link: no webview, the setting is off, a
/// remote project whose tools run where this app's CLI does not exist, or no
/// CLI to point at.
pub(crate) fn agent_browser_env(
    browser: Option<&InIdeBrowser>,
    project_is_local: bool,
    cli: Option<&Path>,
    window: WindowId,
) -> HashMap<String, String> {
    let mut env = HashMap::default();
    let Some(browser) = browser else {
        return env;
    };
    if !browser.available || !browser.agent_urls_open_in_ide || !project_is_local {
        return env;
    }
    let Some(cli) = cli else {
        return env;
    };
    env.insert("BROWSER".to_string(), cli.to_string_lossy().into_owned());
    env.insert(
        AGENT_WINDOW_ENV_VAR.to_string(),
        window.as_u64().to_string(),
    );
    env
}

/// The `zode` CLI that ships with this app. It sits beside the app binary: in
/// `Contents/MacOS` of a macOS bundle and in a development build. A Windows
/// install keeps it in `bin\`.
pub(crate) fn bundled_cli() -> Option<PathBuf> {
    let app_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let candidates = if cfg!(windows) {
        vec![
            app_dir.join("bin").join("zode.exe"),
            app_dir.join("cli.exe"),
        ]
    } else {
        vec![app_dir.join("cli")]
    };
    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> InIdeBrowser {
        InIdeBrowser {
            available: true,
            opens_links_by_default: true,
            forward_remote_localhost: true,
            agent_urls_open_in_ide: true,
            agent_browser_tools: true,
        }
    }

    fn cli() -> PathBuf {
        PathBuf::from("/Applications/Zode.app/Contents/MacOS/cli")
    }

    #[test]
    fn a_local_agent_points_browser_at_the_cli_and_names_its_window() {
        let env = agent_browser_env(Some(&ready()), true, Some(&cli()), WindowId::from(7));
        assert_eq!(
            env.get("BROWSER").map(String::as_str),
            Some("/Applications/Zode.app/Contents/MacOS/cli")
        );
        let named = env
            .get(AGENT_WINDOW_ENV_VAR)
            .and_then(|id| id.parse::<u64>().ok())
            .map(WindowId::from);
        assert_eq!(
            named,
            Some(WindowId::from(7)),
            "it reads back as the same window"
        );
        assert_eq!(env.len(), 2);
    }

    #[test]
    fn nothing_is_added_when_the_ide_cannot_take_the_link() {
        let window = WindowId::from(7);
        let unavailable = InIdeBrowser {
            available: false,
            ..ready()
        };
        let turned_off = InIdeBrowser {
            agent_urls_open_in_ide: false,
            ..ready()
        };
        assert!(agent_browser_env(None, true, Some(&cli()), window).is_empty());
        assert!(agent_browser_env(Some(&unavailable), true, Some(&cli()), window).is_empty());
        assert!(agent_browser_env(Some(&turned_off), true, Some(&cli()), window).is_empty());
        assert!(
            agent_browser_env(Some(&ready()), false, Some(&cli()), window).is_empty(),
            "a remote project's tools run where this CLI does not exist"
        );
        assert!(agent_browser_env(Some(&ready()), true, None, window).is_empty());
    }

    #[test]
    fn opening_links_in_the_system_browser_does_not_turn_agent_links_off() {
        let system_by_default = InIdeBrowser {
            opens_links_by_default: false,
            ..ready()
        };
        let env = agent_browser_env(
            Some(&system_by_default),
            true,
            Some(&cli()),
            WindowId::from(1),
        );
        assert!(env.contains_key("BROWSER"));
    }
}
