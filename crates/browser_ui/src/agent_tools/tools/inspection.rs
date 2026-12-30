//! What an agent reads about its page's work, moves between its tabs with,
//! and sizes its page with.

use super::{annotations, fenced, from_the_page, notice, text};
use crate::{
    BrowserView,
    address_masking::masked_address,
    agent_tools::agent_tabs::{AgentTabs, PageState},
    browser_viewport::ViewportPreset,
    devtools::{
        devtools_copy::source_url,
        devtools_store::{ConsoleEntry, DevtoolsStore, RequestEntry},
    },
};
use agent_ui::prompt_to_agent::one_line;
use anyhow::Result;
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use gpui::{AsyncApp, Entity};
use schemars::JsonSchema;
use serde::Deserialize;

/// The most entries, and the most bytes of them, one listing answers with.
const MAX_LISTED: usize = 200;
const MAX_LISTED_BYTES: usize = 32 * 1024;
const MAX_MESSAGE_CHARACTERS: usize = 1_000;
const MAX_ADDRESS_CHARACTERS: usize = 500;

#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Read what your current browser tab's page wrote to its console since it last loaded: errors, warnings and logs, oldest first. The newest are kept when there are too many."
)]
pub(crate) struct ConsoleMessagesInput {}

#[derive(Clone)]
pub(crate) struct ConsoleMessages(pub(crate) AgentTabs);

impl McpServerTool for ConsoleMessages {
    type Input = ConsoleMessagesInput;
    type Output = ();
    const NAME: &'static str = "browser_console_messages";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read the console", true)
    }

    async fn run(&self, _: ConsoleMessagesInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.current()?;
        let listing = recorded(&tab, cx, |store| {
            (
                Listing::of(
                    store.console().iter().rev(),
                    store.console().len(),
                    console_line,
                ),
                store.dropped(),
            )
        })?;
        Ok(text(answer(&tab, "Console messages", listing, cx)))
    }
}

#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "List the network requests of your current browser tab's page since it last loaded, oldest first: method, status, type, time taken and address. No headers or bodies. The newest are kept when there are too many."
)]
pub(crate) struct NetworkRequestsInput {}

#[derive(Clone)]
pub(crate) struct NetworkRequests(pub(crate) AgentTabs);

impl McpServerTool for NetworkRequests {
    type Input = NetworkRequestsInput;
    type Output = ();
    const NAME: &'static str = "browser_network_requests";

    fn annotations(&self) -> ToolAnnotations {
        annotations("List the requests", true)
    }

    async fn run(&self, _: NetworkRequestsInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.current()?;
        let listing = recorded(&tab, cx, |store| {
            (
                Listing::of(store.requests().rev(), store.request_count(), request_line),
                store.dropped(),
            )
        })?;
        Ok(text(answer(&tab, "Network requests", listing, cx)))
    }
}

#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "List the browser tabs you opened and are still open, each with the number browser_switch_tab takes. The other tools act on the one marked current."
)]
pub(crate) struct TabsInput {}

#[derive(Clone)]
pub(crate) struct Tabs(pub(crate) AgentTabs);

impl McpServerTool for Tabs {
    type Input = TabsInput;
    type Output = ();
    const NAME: &'static str = "browser_tabs";

    fn annotations(&self) -> ToolAnnotations {
        annotations("List your tabs", true)
    }

    async fn run(&self, _: TabsInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let lines = self
            .0
            .list()
            .into_iter()
            .map(|tab| {
                tab.view.read_with(cx, |view, _| {
                    let current = if tab.current { "(current) " } else { "" };
                    let mut line = format!(
                        "{}. {current}{}",
                        tab.number,
                        one_line(view.url(), MAX_ADDRESS_CHARACTERS)
                    );
                    if let Some(title) = view.title.as_deref().filter(|title| !title.is_empty()) {
                        line.push_str(" — ");
                        line.push_str(&one_line(title, MAX_ADDRESS_CHARACTERS));
                    }
                    line
                })
            })
            .collect::<Vec<_>>();
        if lines.is_empty() {
            return Ok(text(
                "No browser tab of yours is open. Open one with browser_open.",
            ));
        }
        Ok(text(from_the_page(
            "Addresses and titles of your tabs",
            &lines.join("\n"),
        )))
    }
}

#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Make another of your open browser tabs the current one, which the other tools act on."
)]
pub(crate) struct SwitchTabInput {
    /// The tab's number from browser_tabs.
    tab: usize,
}

#[derive(Clone)]
pub(crate) struct SwitchTab(pub(crate) AgentTabs);

impl McpServerTool for SwitchTab {
    type Input = SwitchTabInput;
    type Output = ();
    const NAME: &'static str = "browser_switch_tab";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Switch tabs", true)
    }

    async fn run(&self, input: SwitchTabInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.switch_to(input.tab)?;
        let page = tab.read_with(cx, |tab, _| PageState {
            url: tab.url().to_string(),
            title: tab.title.clone(),
            loaded: !tab.loading,
        });
        Ok(text(page.describe()))
    }
}

#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Show your current browser tab's page at a device's screen size, or responsive to fill the pane again. A size larger than the pane is shrunk to fit it. Phone and iPad sizes reload the page as that device."
)]
pub(crate) struct SetViewportInput {
    /// The screen size to use.
    device: ViewportPreset,
}

#[derive(Clone)]
pub(crate) struct SetViewport(pub(crate) AgentTabs);

impl McpServerTool for SetViewport {
    type Input = SetViewportInput;
    type Output = ();
    const NAME: &'static str = "browser_set_viewport";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Set the screen size", false)
    }

    async fn run(&self, input: SetViewportInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let page = self.0.resize(input.device, cx).await?;
        Ok(text(format!(
            "Screen size: {}\n{}",
            input.device.label(),
            page.describe()
        )))
    }
}

/// Reads what the tab recorded of its page, or says why there is nothing.
fn recorded<T>(
    tab: &Entity<BrowserView>,
    cx: &mut AsyncApp,
    read: impl FnOnce(&DevtoolsStore) -> T,
) -> Result<T> {
    tab.read_with(cx, |tab, cx| {
        anyhow::ensure!(
            tab.page_is_recorded,
            "Zode did not record this page: it has not loaded yet, or the \
             browser.devtools_capture setting was off when it did. With the setting on, load \
             the page again with browser_open."
        );
        Ok(read(tab.devtools.read(cx)))
    })
}

/// The newest entries of a list that fit the caps.
struct Listing {
    /// Oldest first.
    lines: Vec<String>,
    total: usize,
}

impl Listing {
    fn of<'a, T: 'a>(
        newest_first: impl Iterator<Item = &'a T>,
        total: usize,
        line: fn(&T) -> String,
    ) -> Self {
        let mut bytes = 0;
        let mut lines = newest_first
            .take(MAX_LISTED)
            .map(line)
            .take_while(|line| {
                bytes += line.len() + 1;
                bytes <= MAX_LISTED_BYTES
            })
            .collect::<Vec<_>>();
        lines.reverse();
        Self { lines, total }
    }
}

fn answer(
    tab: &Entity<BrowserView>,
    what: &str,
    (listing, dropped): (Listing, u64),
    cx: &mut AsyncApp,
) -> String {
    let url = tab.read_with(cx, |tab, _| listed_address(tab.url()));
    let mut answer = notice(&format!("{what} of {url}"));
    if listing.lines.len() < listing.total {
        answer.push_str(&format!(
            "\nCut: only the newest {} of {} are shown.",
            listing.lines.len(),
            listing.total
        ));
    }
    if dropped > 0 {
        answer.push_str(&format!(
            "\nThe page also dropped {dropped} console messages or requests it had no room to send."
        ));
    }
    if listing.lines.is_empty() {
        answer.push_str("\nThere are none.");
    }
    if !listing.lines.is_empty() {
        answer.push('\n');
        answer.push_str(&fenced(&listing.lines.join("\n")));
    }
    answer
}

fn console_line(entry: &ConsoleEntry) -> String {
    let mut line = format!(
        "[{}] {}",
        format!("{:?}", entry.level).to_lowercase(),
        one_line(&entry.text, MAX_MESSAGE_CHARACTERS)
    );
    if let Some(source) = &entry.source {
        line.push_str(&format!(" ({})", listed_source(source)));
    }
    if entry.repeats > 1 {
        line.push_str(&format!(" (×{})", entry.repeats));
    }
    line
}

/// Headers are left out on purpose: they carry the person's cookies and keys.
fn request_line(request: &RequestEntry) -> String {
    let status = match (&request.error, request.status) {
        (Some(error), _) => format!("failed ({})", one_line(error, MAX_ADDRESS_CHARACTERS)),
        (None, _) if request.status_assumed => "unknown".to_string(),
        (None, Some(status)) => status.to_string(),
        (None, None) => "pending".to_string(),
    };
    let time = request
        .duration
        .map_or_else(|| "-".to_string(), |duration| format!("{duration:.0} ms"));
    format!(
        "{} {status} {} {time} {}",
        one_line(&request.method, 20),
        format!("{:?}", request.kind).to_lowercase(),
        listed_address(&request.url)
    )
}

/// An address as a listing gives it: without its secrets, and only then cut, so
/// that the cut cannot leave part of one. One that does not parse is only cut.
fn listed_address(url: &str) -> String {
    let masked = masked_address(url);
    one_line(masked.as_deref().unwrap_or(url), MAX_ADDRESS_CHARACTERS)
}

fn listed_source(source: &str) -> String {
    let address = source_url(source);
    // The line and column are no part of the address's last value.
    let position = source.get(address.len()..).unwrap_or_default();
    let masked = masked_address(address).map(|masked| masked + position);
    one_line(masked.as_deref().unwrap_or(source), MAX_ADDRESS_CHARACTERS)
}
