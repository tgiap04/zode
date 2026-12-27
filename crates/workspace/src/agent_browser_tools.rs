//! The hand-off between an agent tab and the browser tools it drives.
//!
//! `browser_ui` owns the tools and the MCP server that serves them; `agent_ui`
//! starts one per agent and tells the agent how to reach it. The starter lives
//! here so neither crate depends on the other, like `InIdeBrowser`.
//! `devices_ui` serves the tools over simulators and emulators the same way.

use crate::Workspace;
use anyhow::Result;
use gpui::{AnyWindowHandle, App, Global, SharedString, Task, WeakEntity};
use std::{any::Any, path::PathBuf, rc::Rc};

/// The name agents know Zode's MCP server by: its tools show up as
/// `mcp__zode__browser_open` and the like.
pub const AGENT_BROWSER_MCP_SERVER_NAME: &str = "zode";

/// A running MCP server with browser tools for one agent.
pub struct AgentBrowserToolsServer {
    /// The socket `zode --nc` connects the agent to.
    pub socket_path: PathBuf,
    /// A private directory beside the socket, removed with the server, for
    /// the config files some agents read their MCP servers from.
    pub config_dir: PathBuf,
    /// Keeps the server serving; dropping it stops it taking new connections,
    /// while an agent already connected keeps its own until it hangs up.
    pub keep_alive: Box<dyn Any>,
}

type StartTools = dyn Fn(
    AnyWindowHandle,
    WeakEntity<Workspace>,
    &mut App,
) -> Task<Result<AgentBrowserToolsServer>>;

/// Starts browser tools for an agent in a given window. Set by `browser_ui`.
#[derive(Clone)]
pub struct AgentBrowserTools(Rc<StartTools>);

impl Global for AgentBrowserTools {}

impl AgentBrowserTools {
    pub fn new(
        start: impl Fn(
            AnyWindowHandle,
            WeakEntity<Workspace>,
            &mut App,
        ) -> Task<Result<AgentBrowserToolsServer>>
        + 'static,
    ) -> Self {
        Self(Rc::new(start))
    }

    pub fn start(
        &self,
        window: AnyWindowHandle,
        workspace: WeakEntity<Workspace>,
        cx: &mut App,
    ) -> Task<Result<AgentBrowserToolsServer>> {
        (self.0)(window, workspace, cx)
    }
}

/// The name agents know the server of the device tools by.
pub const AGENT_DEVICES_MCP_SERVER_NAME: &str = "zode_devices";

/// The agent tab a server of device tools is started for.
pub struct AgentDeviceTab {
    pub window: AnyWindowHandle,
    pub workspace: WeakEntity<Workspace>,
    /// What the user calls the tab, read when they are told of it. Must not be
    /// called while the tab is being updated.
    pub name: Rc<dyn Fn(&App) -> SharedString>,
}

type StartDeviceTools =
    dyn Fn(AgentDeviceTab, &mut App) -> Option<Task<Result<AgentBrowserToolsServer>>>;

/// Starts tools over this computer's simulators and emulators for an agent.
/// Set by `devices_ui`, which answers `None` while the user has them off.
#[derive(Clone)]
pub struct AgentDeviceTools(Rc<StartDeviceTools>);

impl Global for AgentDeviceTools {}

impl AgentDeviceTools {
    pub fn new(
        start: impl Fn(AgentDeviceTab, &mut App) -> Option<Task<Result<AgentBrowserToolsServer>>>
        + 'static,
    ) -> Self {
        Self(Rc::new(start))
    }

    pub fn start(
        &self,
        tab: AgentDeviceTab,
        cx: &mut App,
    ) -> Option<Task<Result<AgentBrowserToolsServer>>> {
        (self.0)(tab, cx)
    }
}
