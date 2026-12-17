//! Opening, reading, waiting on and closing the agent's tabs.

use super::{MAX_ANSWER_BYTES, MAX_WAIT, POLL_INTERVAL, annotations, run, text};
use crate::agent_tools::{agent_tabs::AgentTabs, page_scripts};
use anyhow::{Context as _, Result};
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use gpui::AsyncApp;
use schemars::JsonSchema;
use serde::Deserialize;
use std::time::Duration;

/// Open a web page in a browser tab inside Zode, beside your agent tab, and wait for it to load. Later calls reuse your tab unless new_tab is set. Only http and https addresses; a bare host such as localhost:3000 works too. Call browser_snapshot next to read the page.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct OpenInput {
    /// The address to open.
    url: String,
    /// Open a new tab instead of reusing your current one.
    #[serde(default)]
    new_tab: bool,
}

#[derive(Clone)]
pub(crate) struct Open(pub(crate) AgentTabs);

impl McpServerTool for Open {
    type Input = OpenInput;
    type Output = ();
    const NAME: &'static str = "browser_open";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Open a page", false)
    }

    async fn run(&self, input: OpenInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let page = self.0.open(&input.url, input.new_tab, cx).await?;
        Ok(text(page.describe()))
    }
}

/// Read your current browser tab: its address, title, headings, text, and every link, button and field with a ref such as [ref=e12] that browser_click and browser_type take. Refs last until the page changes; take a new snapshot after it does.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct SnapshotInput {}

#[derive(Clone)]
pub(crate) struct Snapshot(pub(crate) AgentTabs);

impl McpServerTool for Snapshot {
    type Input = SnapshotInput;
    type Output = ();
    const NAME: &'static str = "browser_snapshot";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read the page", true)
    }

    async fn run(&self, _: SnapshotInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.shown(cx).await?;
        let answer = run(&tab, page_scripts::SNAPSHOT, cx)
            .await?
            .context("The page did not answer; it may still be loading")?;
        let field = |name: &str| {
            answer
                .get(name)
                .and_then(|value| value.as_str())
                .unwrap_or_default()
        };
        let mut snapshot = format!(
            "URL: {}\nTitle: {}\n\n{}",
            field("url"),
            field("title"),
            field("text")
        );
        if answer.get("truncated").and_then(|value| value.as_bool()) == Some(true) {
            snapshot.push_str("\n… The page is longer; this is its first part.");
        }
        Ok(text(snapshot))
    }
}

/// Wait until text appears in your current browser tab, up to 30 seconds.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct WaitForInput {
    /// The text to wait for.
    text: String,
}

#[derive(Clone)]
pub(crate) struct WaitFor(pub(crate) AgentTabs);

impl McpServerTool for WaitFor {
    type Input = WaitForInput;
    type Output = ();
    const NAME: &'static str = "browser_wait_for";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Wait for text", true)
    }

    async fn run(&self, input: WaitForInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.shown(cx).await?;
        let script = page_scripts::has_text(&input.text);
        let mut waited = Duration::ZERO;
        loop {
            let found = tab
                .read_with(cx, |tab, cx| {
                    tab.run_page_script(&script, MAX_ANSWER_BYTES, cx)
                })
                .await
                .ok()
                .flatten();
            if found.as_deref() == Some("yes") {
                return Ok(text(format!("{:?} is on the page.", input.text)));
            }
            anyhow::ensure!(
                waited < MAX_WAIT,
                "{:?} did not appear within 30 seconds",
                input.text
            );
            cx.background_executor().timer(POLL_INTERVAL).await;
            waited += POLL_INTERVAL;
        }
    }
}

/// Close your current browser tab. The one you opened before it, if still open, becomes current.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct CloseInput {}

#[derive(Clone)]
pub(crate) struct Close(pub(crate) AgentTabs);

impl McpServerTool for Close {
    type Input = CloseInput;
    type Output = ();
    const NAME: &'static str = "browser_close";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Close the tab", false)
    }

    async fn run(&self, _: CloseInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        self.0.close_current(cx)?;
        Ok(text("Closed your browser tab."))
    }
}
