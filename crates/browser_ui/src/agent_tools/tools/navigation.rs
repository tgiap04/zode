//! Opening, reading, waiting on and closing the agent's tabs.

use super::{
    MAX_ANSWER_BYTES, MAX_WAIT, POLL_INTERVAL, annotations, checked, checked_ref, fenced, notice,
    run, text,
};
use crate::{
    agent_tools::{agent_tabs::AgentTabs, page_scripts},
    page_screenshot::{self, MAX_PAGE_HEIGHT},
    page_view::ScreenshotArea,
};
use anyhow::{Context as _, Result};
use base64::Engine as _;
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use gpui::{AppContext as _, AsyncApp};
use schemars::JsonSchema;
use serde::Deserialize;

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
        // The script ran among the page's own, so the address is asked of the tab.
        let url = tab.read_with(cx, |tab, _| tab.url().to_string());
        let contents = format!("Title: {}\n\n{}", field("title"), field("text"));
        let mut snapshot = format!(
            "{}\nURL: {url}\n{}",
            notice("Title and contents of the page"),
            fenced(&contents)
        );
        if answer.get("truncated").and_then(|value| value.as_bool()) == Some(true) {
            snapshot.push_str("\n… The page is longer; this is its first part.");
        }
        Ok(text(snapshot))
    }
}

/// Take a picture of your current browser tab, to see how the page looks: layout, colours, images. To read text or find something to click, browser_snapshot is quicker and gives refs. Brings your tab to the front of its pane if another tab covers it.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ScreenshotInput {
    /// Picture the whole page from its top, in several pictures when it is long, instead of the part on screen.
    #[serde(default)]
    full_page: bool,
    /// Picture only the element with this ref from browser_snapshot, such as e12.
    #[serde(rename = "ref", default)]
    reference: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Screenshot(pub(crate) AgentTabs);

impl McpServerTool for Screenshot {
    type Input = ScreenshotInput;
    type Output = ();
    const NAME: &'static str = "browser_screenshot";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Take a picture", true)
    }

    async fn run(&self, input: ScreenshotInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let reference = input.reference.as_deref().map(checked_ref).transpose()?;
        let tab = self.0.on_screen(cx).await?;
        let mut note = String::new();
        let area = if let Some(reference) = reference {
            let place = checked(
                run(&tab, &page_scripts::place(reference), cx).await?,
                reference,
            )?;
            let field = |name: &str| place.get(name).and_then(|value| value.as_f64());
            let (Some(x), Some(y), Some(width), Some(height)) =
                (field("x"), field("y"), field("width"), field("height"))
            else {
                anyhow::bail!("The page did not say where {reference} is");
            };
            anyhow::ensure!(
                width >= 1. && height >= 1.,
                "Element {reference} takes up no space on the page"
            );
            ScreenshotArea::Rectangle {
                x,
                y,
                width,
                height,
            }
        } else if input.full_page {
            let height = run(&tab, page_scripts::PAGE_HEIGHT, cx)
                .await?
                .and_then(|height| height.as_f64())
                .unwrap_or_default();
            if cfg!(target_os = "macos") {
                note = "\nOnly the part on screen can be pictured on macOS.".to_string();
            } else if height > MAX_PAGE_HEIGHT {
                note = format!(
                    "\nThe page is {height:.0} pixels tall; this is its first {MAX_PAGE_HEIGHT:.0}."
                );
            }
            ScreenshotArea::WholePage {
                max_height: MAX_PAGE_HEIGHT,
            }
        } else {
            ScreenshotArea::Visible
        };

        let picture = tab.read_with(cx, |tab, cx| tab.screenshot(area, cx));
        let late = cx.background_executor().timer(MAX_WAIT);
        let picture = match futures::future::select(picture, late).await {
            futures::future::Either::Left((picture, _)) => picture?,
            futures::future::Either::Right(_) => anyhow::bail!(
                "The page was not pictured within {} seconds. It is drawn only while its tab is \
                 on screen: the user may have switched to another tab or minimized the window.",
                MAX_WAIT.as_secs()
            ),
        };
        let pictures = cx
            .background_spawn(async move {
                anyhow::Ok(
                    page_screenshot::for_agent(&picture)?
                        .into_iter()
                        .map(|png| ToolResponseContent::Image {
                            data: base64::engine::general_purpose::STANDARD.encode(png),
                            mime_type: "image/png".to_string(),
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .await?;
        let mut content = vec![ToolResponseContent::Text {
            text: tab.read_with(cx, |tab, _| format!("URL: {}{note}", tab.url())),
        }];
        content.extend(pictures);
        Ok(ToolResponse {
            content,
            structured_content: (),
        })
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
        // One limit for the whole call: a page in a loop or held by a dialog
        // never answers the script it was asked to run.
        let deadline = cx.background_executor().timer(MAX_WAIT);
        let tab = self.0.shown(cx).await?;
        let script = page_scripts::has_text(&input.text);
        let appeared = std::pin::pin!(async {
            loop {
                let found = tab
                    .read_with(cx, |tab, cx| {
                        tab.run_page_script(&script, MAX_ANSWER_BYTES, cx)
                    })
                    .await
                    .ok()
                    .flatten();
                if found.as_deref() == Some("yes") {
                    return;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        });
        match futures::future::select(appeared, deadline).await {
            futures::future::Either::Left(_) => {
                Ok(text(format!("{:?} is on the page.", input.text)))
            }
            futures::future::Either::Right(_) => Err(anyhow::anyhow!(
                "{:?} did not appear within 30 seconds",
                input.text
            )),
        }
    }
}

/// Close your current browser tab. The one you used before it, if still open, becomes current.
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
