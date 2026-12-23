//! Starting an agent's MCP servers and handing them to its launch, for an
//! agent on this machine or inside WSL.

use crate::agent_browser_mcp::{
    CommandLine, McpLaunch, mcp_launch, takes_session_mcp_server, zode_server,
};
use agent_toolkit::mcp_servers::McpServer;
use gpui::{App, BackgroundExecutor, Task, WeakEntity, Window};
use project::{Project, agent_server_store::AgentId};
use remote::{RemoteConnectionOptions, WslConnectionOptions};
use std::{path::Path, time::Duration};
use workspace::{AgentBrowserToolsServer, Workspace};

/// The first word that parses as a version decides: the CLI may print its
/// name before it, or an update notice after it.
pub(crate) fn opencode_version_has_service(output: &str) -> anyhow::Result<bool> {
    output
        .split_whitespace()
        .find_map(|word| semver::Version::parse(word.strip_prefix('v').unwrap_or(word)).ok())
        .map(|version| version.major >= 2)
        .ok_or_else(|| anyhow::anyhow!("no version in OpenCode --version output"))
}

/// A probe that fails keeps the launch the CLI had before v2 rather than
/// failing the tab: the probe only picks how the server is wired.
pub(crate) fn opencode_standalone_from_probe(probe: anyhow::Result<String>) -> bool {
    match probe.and_then(|output| opencode_version_has_service(&output)) {
        Ok(standalone) => standalone,
        Err(error) => {
            log::warn!("assuming OpenCode before v2: {error:#}");
            false
        }
    }
}

/// How long an agent's launch waits for its browser tools.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Where an agent runs, as far as reaching the tools goes.
pub(crate) enum BrowserToolsHost {
    /// On this machine, beside the server.
    Local,
    /// Inside WSL, which runs this machine's `zode.exe` for it: the bridge is
    /// a Windows process, so it reaches the Windows socket, and only the paths
    /// the agent itself reads are turned into WSL ones.
    Wsl(WslConnectionOptions),
}

impl BrowserToolsHost {
    /// `None` where an agent cannot reach a socket on this machine: over SSH,
    /// in a container, or in WSL without Windows interop.
    pub(crate) fn of(project: &Project, cx: &App) -> Option<Self> {
        if project.is_local() {
            return Some(Self::Local);
        }
        if !project.is_via_wsl_with_host_interop(cx) {
            return None;
        }
        match project.remote_connection_options(cx)? {
            RemoteConnectionOptions::Wsl(options) => Some(Self::Wsl(options)),
            _ => None,
        }
    }

    /// `path` on this machine as the agent names it.
    pub(crate) async fn agent_path(&self, path: &Path) -> anyhow::Result<String> {
        match self {
            Self::Local => Ok(path.to_string_lossy().into_owned()),
            Self::Wsl(options) => options.abs_windows_path_to_wsl_path(path).await,
        }
    }
}

/// Starts the MCP server with browser tools for an agent about to launch, when
/// the agent takes a per-session server and the browser and the setting are
/// both on. The caller has already checked the agent can reach it.
pub(crate) fn start_browser_tools(
    agent: &AgentId,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Task<anyhow::Result<AgentBrowserToolsServer>>> {
    let browser = cx.try_global::<workspace::InIdeBrowser>()?;
    if !(browser.available && browser.agent_browser_tools && takes_session_mcp_server(agent)) {
        return None;
    }
    let tools = cx.try_global::<workspace::AgentBrowserTools>()?.clone();
    Some(tools.start(window.window_handle(), workspace, cx))
}

/// The MCP servers an agent about to launch gets.
#[derive(Default)]
pub(crate) struct McpServers {
    pub(crate) browser: Option<Task<anyhow::Result<AgentBrowserToolsServer>>>,
    /// The tools an agent starts and talks to other agents with.
    pub(crate) agents: Option<Task<anyhow::Result<AgentBrowserToolsServer>>>,
    /// The user's own list.
    pub(crate) user: Vec<McpServer>,
}

/// What has to live as long as the agent: Zode's servers, and the directory
/// its config was written to.
pub(crate) struct McpKeepAlive {
    _servers: Vec<AgentBrowserToolsServer>,
    _config_dir: tempfile::TempDir,
}

/// Waits for Zode's servers and writes the config the agent reads them and the
/// user's from. A failure leaves the agent without the server that failed
/// rather than without a launch.
pub(crate) async fn connect_mcp_servers(
    agent: &AgentId,
    servers: McpServers,
    host: Option<&BrowserToolsHost>,
    executor: BackgroundExecutor,
    opencode_standalone: bool,
    through_cmd: bool,
) -> Option<(McpLaunch, McpKeepAlive)> {
    let host = host?;
    let start = async |name: &'static str, task: Option<Task<_>>| {
        within(CONNECT_TIMEOUT, &executor, task?)
            .await
            .inspect_err(|error| log::warn!("starting {name} for {agent} failed: {error:#}"))
            .ok()
            .map(|server: AgentBrowserToolsServer| (name, server))
    };
    let (browser, agents) = futures::join!(
        start(workspace::AGENT_BROWSER_MCP_SERVER_NAME, servers.browser),
        start(crate::orchestration::SERVER_NAME, servers.agents),
    );
    let own: Vec<_> = browser.into_iter().chain(agents).collect();
    if own.is_empty() && servers.user.is_empty() {
        return None;
    }

    let write = async {
        let config_dir = private_directory()?;
        let agent_config_dir = match host {
            BrowserToolsHost::Local => None,
            BrowserToolsHost::Wsl(_) => Some(host.agent_path(config_dir.path()).await?),
        };
        let mut all = Vec::new();
        let zode = host.agent_path(&std::env::current_exe()?).await?;
        all.extend(
            own.iter()
                .map(|(name, server)| zode_server(name, &zode, &server.socket_path)),
        );
        all.extend(servers.user);
        let launch = mcp_launch(
            agent,
            &all,
            config_dir.path(),
            agent_config_dir.as_deref(),
            opencode_standalone,
            CommandLine {
                zode: matches!(host, BrowserToolsHost::Local).then_some(zode.as_str()),
                through_cmd,
            },
        )
        .ok_or_else(|| anyhow::anyhow!("{agent} takes none of them"))?;
        for (path, contents) in &launch.files {
            write_private(path, contents)?;
        }
        anyhow::Ok((launch, config_dir))
    };
    // Asking WSL for its paths starts `wsl.exe`, which a restarting distro can
    // hold up for good; the agent starts without servers rather than not at all.
    let (launch, config_dir) = within(CONNECT_TIMEOUT, &executor, write)
        .await
        .inspect_err(|error| log::warn!("handing MCP servers to {agent} failed: {error:#}"))
        .ok()?;
    Some((
        launch,
        McpKeepAlive {
            _servers: own.into_iter().map(|(_, server)| server).collect(),
            _config_dir: config_dir,
        },
    ))
}

/// A temporary directory of this user's only: their servers come with keys.
/// Windows and macOS keep each user's temporary files apart. Linux has one
/// `/tmp` for all, and `tempfile` leaves the mode to the umask unless told.
fn private_directory() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("zode-mcp-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, contents.as_bytes())
}

async fn within<T>(
    limit: Duration,
    executor: &BackgroundExecutor,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let timeout = async {
        executor.timer(limit).await;
        Err(anyhow::anyhow!("gave up after {} seconds", limit.as_secs()))
    };
    futures::future::select(Box::pin(work), Box::pin(timeout))
        .await
        .factor_first()
        .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::agent_server_store::CLAUDE_CODE_AGENT_ID;

    fn browser(start: Task<anyhow::Result<AgentBrowserToolsServer>>) -> McpServers {
        McpServers {
            browser: Some(start),
            ..McpServers::default()
        }
    }

    #[gpui::test]
    async fn the_users_servers_are_attached_though_the_browser_tools_failed(
        cx: &mut gpui::TestAppContext,
    ) {
        let executor = cx.background_executor.clone();
        let servers = McpServers {
            browser: Some(Task::ready(Err(anyhow::anyhow!("no socket")))),
            user: agent_toolkit::mcp_servers::parse("https://mcp.example.com").unwrap(),
            ..McpServers::default()
        };
        let (launch, keep_alive) = connect_mcp_servers(
            &claude(),
            servers,
            Some(&BrowserToolsHost::Local),
            executor,
            false,
            false,
        )
        .await
        .unwrap();
        let path = launch.files[0].0.clone();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("mcp.example.com")
        );
        drop(keep_alive);
        assert!(!path.exists(), "the keys in it go with the tab");
    }

    fn claude() -> AgentId {
        AgentId(CLAUDE_CODE_AGENT_ID.into())
    }

    #[test]
    fn only_opencode_v2_and_newer_need_a_private_server() {
        assert!(!opencode_version_has_service("1.14.20\n").unwrap());
        assert!(opencode_version_has_service("v2.6.4\n").unwrap());
        assert!(opencode_version_has_service("opencode v2.6.4\n").unwrap());
        assert!(opencode_version_has_service("2.0.0-beta.1").unwrap());
        assert!(opencode_version_has_service("unexpected output").is_err());
        assert!(!opencode_version_has_service("opencode version 1.2.3\n").unwrap());
        assert!(
            opencode_version_has_service("2.6.4\nUpdate available: 3.0.0\n").unwrap(),
            "the version comes before any notice the CLI prints after it"
        );
        assert!(!opencode_version_has_service("\n  1.14.20  \n").unwrap());
    }

    #[test]
    fn a_failed_opencode_version_probe_launches_the_shared_server_mode() {
        assert!(!opencode_standalone_from_probe(Err(anyhow::anyhow!(
            "timed out"
        ))));
        assert!(!opencode_standalone_from_probe(Ok("garbled".to_string())));
        assert!(!opencode_standalone_from_probe(Ok("1.14.20".to_string())));
        assert!(opencode_standalone_from_probe(Ok("2.6.4".to_string())));
    }

    #[gpui::test]
    async fn an_agent_launches_without_tools_when_they_cannot_start(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let failed = Task::ready(Err(anyhow::anyhow!("no socket")));
        let connected = connect_mcp_servers(
            &claude(),
            browser(failed),
            Some(&BrowserToolsHost::Local),
            executor,
            false,
            false,
        )
        .await;
        assert!(connected.is_none());
    }

    #[gpui::test]
    async fn an_agent_out_of_reach_launches_without_tools(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let never = cx.foreground_executor.spawn(futures::future::pending());
        assert!(
            connect_mcp_servers(&claude(), browser(never), None, executor, false, false)
                .await
                .is_none()
        );
    }

    #[gpui::test]
    async fn a_server_that_never_starts_holds_the_launch_up_for_ten_seconds_at_most(
        cx: &mut gpui::TestAppContext,
    ) {
        let executor = cx.background_executor.clone();
        let never = cx.foreground_executor.spawn(futures::future::pending());
        let launch = cx.foreground_executor.spawn({
            let executor = executor.clone();
            async move {
                connect_mcp_servers(
                    &claude(),
                    browser(never),
                    Some(&BrowserToolsHost::Local),
                    executor,
                    false,
                    false,
                )
                .await
                .is_none()
            }
        });
        cx.run_until_parked();
        executor.advance_clock(CONNECT_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();
        assert!(launch.await, "the agent starts, without tools");
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_the_config() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let directory = private_directory().unwrap();
        assert_eq!(mode(directory.path()), 0o700);
        let file = directory.path().join("claude-mcp.json");
        write_private(&file, "{}").unwrap();
        assert_eq!(mode(&file), 0o600);
    }
}
