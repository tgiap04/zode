//! Starting an agent's browser tools and handing them to its launch, for an
//! agent on this machine or inside WSL.

use crate::agent_browser_mcp::{McpLaunch, mcp_launch, takes_session_mcp_server};
use gpui::{App, BackgroundExecutor, Task, WeakEntity, Window};
use project::{Project, agent_server_store::AgentId};
use remote::{RemoteConnectionOptions, WslConnectionOptions};
use std::{path::Path, time::Duration};
use workspace::{AgentBrowserToolsServer, Workspace};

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
    async fn agent_path(&self, path: &Path) -> anyhow::Result<String> {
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

/// Waits for the server and writes the config the agent reads it from. A
/// failure leaves the agent without browser tools rather than without a
/// launch.
pub(crate) async fn connect_browser_tools(
    agent: &AgentId,
    start: Task<anyhow::Result<AgentBrowserToolsServer>>,
    host: Option<&BrowserToolsHost>,
    executor: BackgroundExecutor,
) -> Option<(McpLaunch, AgentBrowserToolsServer)> {
    let connect = async {
        let host = host.ok_or_else(|| anyhow::anyhow!("the agent cannot reach this machine"))?;
        let server = start.await?;
        let exe = std::env::current_exe()?;
        let (zode, agent_config_dir) = match host {
            BrowserToolsHost::Local => (host.agent_path(&exe).await?, None),
            BrowserToolsHost::Wsl(_) => {
                let (zode, config_dir) =
                    futures::try_join!(host.agent_path(&exe), host.agent_path(&server.config_dir))?;
                (zode, Some(config_dir))
            }
        };
        let launch = mcp_launch(
            agent,
            &zode,
            &server.socket_path,
            &server.config_dir,
            agent_config_dir.as_deref(),
        )
        .ok_or_else(|| anyhow::anyhow!("{agent} takes no per-session MCP server"))?;
        for (path, contents) in &launch.files {
            std::fs::write(path, contents)?;
        }
        anyhow::Ok((launch, server))
    };
    // Asking WSL for its paths starts `wsl.exe`, which a restarting distro can
    // hold up for good; the agent starts without tools rather than not at all.
    let timeout = async {
        executor.timer(CONNECT_TIMEOUT).await;
        Err(anyhow::anyhow!(
            "gave up after {} seconds",
            CONNECT_TIMEOUT.as_secs()
        ))
    };
    futures::future::select(Box::pin(connect), Box::pin(timeout))
        .await
        .factor_first()
        .0
        .inspect_err(|error| log::warn!("starting browser tools for {agent} failed: {error:#}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::agent_server_store::CLAUDE_CODE_AGENT_ID;

    fn claude() -> AgentId {
        AgentId(CLAUDE_CODE_AGENT_ID.into())
    }

    #[gpui::test]
    async fn an_agent_launches_without_tools_when_they_cannot_start(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let failed = Task::ready(Err(anyhow::anyhow!("no socket")));
        let connected =
            connect_browser_tools(&claude(), failed, Some(&BrowserToolsHost::Local), executor)
                .await;
        assert!(connected.is_none());
    }

    #[gpui::test]
    async fn an_agent_out_of_reach_launches_without_tools(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let never = cx.foreground_executor.spawn(futures::future::pending());
        assert!(
            connect_browser_tools(&claude(), never, None, executor)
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
                connect_browser_tools(&claude(), never, Some(&BrowserToolsHost::Local), executor)
                    .await
                    .is_none()
            }
        });
        cx.run_until_parked();
        executor.advance_clock(CONNECT_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();
        assert!(launch.await, "the agent starts, without tools");
    }
}
