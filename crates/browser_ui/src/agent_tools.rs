//! Browser tools an agent drives over MCP: one server per agent tab, serving
//! tools that reach only the browser tabs that agent opened.
//!
//! `agent_ui` starts a server through `workspace::AgentBrowserTools` and
//! points the agent at it with `zode --nc <socket>`.

mod agent_tabs;
#[cfg(test)]
mod agent_tools_tests;
mod page_scripts;
mod tools;

use agent_tabs::AgentTabs;
use anyhow::{Context as _, Result};
use context_server::{
    listener::McpServer,
    types::{
        Implementation, InitializeParams, InitializeResponse, ServerCapabilities,
        ToolsCapabilities, requests::Initialize, requests::Ping,
    },
};
use gpui::{AnyWindowHandle, App, Task, WeakEntity};
use std::rc::Rc;
use workspace::{AgentBrowserTools, AgentBrowserToolsServer, Workspace};

pub(crate) fn init(cx: &mut App) {
    cx.set_global(AgentBrowserTools::new(start));
}

fn start(
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
) -> Task<Result<AgentBrowserToolsServer>> {
    cx.spawn(async move |cx| {
        let mut server = McpServer::new(cx).await?;
        server.handle_request::<Initialize>(|params, _| Task::ready(Ok(initialize(params))));
        server.handle_request::<Ping>(|_, _| Task::ready(Ok(())));
        let tabs = AgentTabs::new(window, workspace);
        server.add_tool(tools::Open(tabs.clone()));
        server.add_tool(tools::Snapshot(tabs.clone()));
        server.add_tool(tools::Screenshot(tabs.clone()));
        server.add_tool(tools::Click(tabs.clone()));
        server.add_tool(tools::Type(tabs.clone()));
        server.add_tool(tools::PressKey(tabs.clone()));
        server.add_tool(tools::Eval {
            tabs: tabs.clone(),
            next_id: Rc::default(),
        });
        server.add_tool(tools::WaitFor(tabs.clone()));
        server.add_tool(tools::ConsoleMessages(tabs.clone()));
        server.add_tool(tools::NetworkRequests(tabs.clone()));
        server.add_tool(tools::Tabs(tabs.clone()));
        server.add_tool(tools::SwitchTab(tabs.clone()));
        server.add_tool(tools::SetViewport(tabs.clone()));
        server.add_tool(tools::Close(tabs));
        let socket_path = server.socket_path().to_path_buf();
        let config_dir = socket_path
            .parent()
            .context("The MCP socket has no directory")?
            .to_path_buf();
        Ok(AgentBrowserToolsServer {
            socket_path,
            config_dir,
            keep_alive: Box::new(server),
        })
    })
}

/// Agrees to the version the agent asked for: the server offers only tools,
/// which every version has served the same way.
fn initialize(params: InitializeParams) -> InitializeResponse {
    InitializeResponse {
        protocol_version: params.protocol_version,
        capabilities: ServerCapabilities {
            experimental: None,
            logging: None,
            completions: None,
            prompts: None,
            resources: None,
            tools: Some(ToolsCapabilities {
                list_changed: Some(false),
            }),
        },
        server_info: Implementation {
            name: workspace::AGENT_BROWSER_MCP_SERVER_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        meta: None,
    }
}
