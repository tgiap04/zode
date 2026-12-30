//! The browser tabs one agent opened, which are the only tabs its tools reach.

use super::tools::from_the_page;
use crate::{
    BrowserView, browser_profiles,
    browser_url::{is_page_url, resolve_address_input},
    browser_viewport::ViewportPreset,
};
use anyhow::{Context as _, Result, anyhow};
use gpui::{AnyWindowHandle, AppContext as _, AsyncApp, Entity, WeakEntity};
use std::{cell::RefCell, rc::Rc, time::Duration};
use workspace::{SplitDirection, Workspace};

/// How long a page may take to load before a tool answers anyway.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait for a load to start before taking the page as it is: a
/// click that changes nothing never starts one, and every such click pays it.
const LOAD_START_GRACE: Duration = Duration::from_millis(500);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long a tab brought back to the front may take to get its page again.
const REVEAL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct AgentTabs(Rc<RefCell<Inner>>);

struct Inner {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    /// Least recently used first; the last live one is the one tools act on.
    tabs: Vec<AgentTab>,
    opened: usize,
}

struct AgentTab {
    /// What the agent calls the tab: counted up as tabs are opened, and never
    /// given to another.
    number: usize,
    view: WeakEntity<BrowserView>,
}

/// One of the agent's open tabs, as `browser_tabs` lists it.
pub(crate) struct ListedTab {
    pub(crate) number: usize,
    pub(crate) view: Entity<BrowserView>,
    pub(crate) current: bool,
}

/// Where a page stands once a tool is done with it.
pub(crate) struct PageState {
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    /// False when the page was still loading at the timeout.
    pub(crate) loaded: bool,
}

impl PageState {
    pub(crate) fn describe(&self) -> String {
        let mut text = format!("URL: {}", self.url);
        if let Some(title) = self.title.as_deref().filter(|title| !title.is_empty()) {
            text.push('\n');
            text.push_str(&from_the_page(
                "Details of the page",
                &format!("Title: {title}"),
            ));
        }
        if !self.loaded {
            text.push_str("\nThe page was still loading after 30 seconds.");
        }
        text
    }
}

impl AgentTabs {
    pub(crate) fn new(window: AnyWindowHandle, workspace: WeakEntity<Workspace>) -> Self {
        Self(Rc::new(RefCell::new(Inner {
            window,
            workspace,
            tabs: Vec::new(),
            opened: 0,
        })))
    }

    /// The tab tools act on: the one this agent used last of those still open.
    pub(crate) fn current(&self) -> Result<Entity<BrowserView>> {
        let mut inner = self.0.borrow_mut();
        inner.tabs.retain(|tab| tab.view.upgrade().is_some());
        inner
            .tabs
            .last()
            .and_then(|tab| tab.view.upgrade())
            .ok_or_else(|| anyhow!("No browser tab of yours is open. Open one with browser_open."))
    }

    /// This agent's open tabs, in the order it opened them.
    pub(crate) fn list(&self) -> Vec<ListedTab> {
        let current = self.current().ok().map(|view| view.entity_id());
        let mut tabs = self
            .0
            .borrow()
            .tabs
            .iter()
            .filter_map(|tab| {
                let view = tab.view.upgrade()?;
                Some(ListedTab {
                    number: tab.number,
                    current: Some(view.entity_id()) == current,
                    view,
                })
            })
            .collect::<Vec<_>>();
        tabs.sort_by_key(|tab| tab.number);
        tabs
    }

    /// Makes the tab with `number` the one tools act on.
    pub(crate) fn switch_to(&self, number: usize) -> Result<Entity<BrowserView>> {
        let mut inner = self.0.borrow_mut();
        let found = inner.tabs.iter().enumerate().find_map(|(index, tab)| {
            let view = tab.view.upgrade().filter(|_| tab.number == number)?;
            Some((index, view))
        });
        let (index, view) = found.ok_or_else(|| {
            anyhow!("No tab of yours has number {number}. browser_tabs lists them.")
        })?;
        let tab = inner.tabs.remove(index);
        inner.tabs.push(tab);
        Ok(view)
    }

    /// The current tab with its page open. A tab the user moved away from
    /// drops its page after a while; it is brought back to the front of its
    /// pane, without taking focus, so the page loads again.
    pub(crate) async fn shown(&self, cx: &mut AsyncApp) -> Result<Entity<BrowserView>> {
        self.brought_back_until(BrowserView::has_live_page, cx)
            .await
    }

    /// The current tab with its page on screen, which is brought there the same
    /// way: a page behind another tab is not drawn.
    pub(crate) async fn on_screen(&self, cx: &mut AsyncApp) -> Result<Entity<BrowserView>> {
        self.brought_back_until(BrowserView::shows_page, cx).await
    }

    async fn brought_back_until(
        &self,
        ready: fn(&BrowserView) -> bool,
        cx: &mut AsyncApp,
    ) -> Result<Entity<BrowserView>> {
        let tab = self.current()?;
        if tab.read_with(cx, |tab, _| ready(tab)) {
            return Ok(tab);
        }
        let (window, workspace) = {
            let inner = self.0.borrow();
            (inner.window, inner.workspace.clone())
        };
        window.update(cx, |_, window, cx| {
            let workspace = workspace.upgrade().context("The window was closed")?;
            let pane = workspace.read(cx).panes().iter().find_map(|pane| {
                let index = pane.read(cx).index_for_item(&tab)?;
                Some((pane.clone(), index))
            });
            let (pane, index) = pane.context("The tab is no longer in the window")?;
            pane.update(cx, |pane, cx| {
                pane.activate_item(index, false, false, window, cx)
            });
            anyhow::Ok(())
        })??;
        let mut waited = Duration::ZERO;
        while !tab.read_with(cx, |tab, _| ready(tab)) {
            anyhow::ensure!(
                waited < REVEAL_TIMEOUT,
                "Your browser tab is not on screen. The user may have \
                 switched to another project or window; ask them to show the tab."
            );
            cx.background_executor().timer(POLL_INTERVAL).await;
            waited += POLL_INTERVAL;
        }
        Ok(tab)
    }

    /// Gives the current tab's page the screen size of `preset`, and waits
    /// for the page when that loads it again.
    pub(crate) async fn resize(
        &self,
        preset: ViewportPreset,
        cx: &mut AsyncApp,
    ) -> Result<PageState> {
        let tab = self.on_screen(cx).await?;
        let window = self.0.borrow().window;
        window.update(cx, |_, window, cx| {
            tab.update(cx, |tab, cx| tab.set_viewport(preset, window, cx))
        })?;
        settle(&tab, cx).await
    }

    /// Loads `address` in this agent's current tab, or in a new one when it
    /// has none or asks for one, and waits for the page.
    pub(crate) async fn open(
        &self,
        address: &str,
        new_tab: bool,
        cx: &mut AsyncApp,
    ) -> Result<PageState> {
        let url = web_address(address)?;
        let (window, workspace) = {
            let inner = self.0.borrow();
            (inner.window, inner.workspace.clone())
        };
        let reuse = if new_tab { None } else { self.current().ok() };
        let tab = match reuse {
            Some(tab) => {
                window.update(cx, |_, window, cx| {
                    tab.update(cx, |tab, cx| tab.load(url, window, cx))
                })?;
                tab
            }
            None => {
                let beside = self.current().ok();
                let tab = window.update(cx, |_, window, cx| -> Result<_> {
                    let workspace = workspace.upgrade().context("The window was closed")?;
                    let profile = browser_profiles::for_new_tab(workspace.read(cx), cx);
                    let tab = cx.new(|cx| {
                        let mut tab = BrowserView::new(url, 1.0, window, cx).in_profile(profile);
                        tab.opened_by_agent = true;
                        tab
                    });
                    workspace.update(cx, |workspace, cx| {
                        place_tab(workspace, &tab, beside.as_ref(), window, cx)
                    });
                    Ok(tab)
                })??;
                let mut inner = self.0.borrow_mut();
                inner.opened += 1;
                let number = inner.opened;
                inner.tabs.push(AgentTab {
                    number,
                    view: tab.downgrade(),
                });
                drop(inner);
                tab
            }
        };
        settle(&tab, cx).await
    }

    /// Closes this agent's current tab, unless the user has written design
    /// notes in it that no agent has yet: closing would delete them unasked.
    pub(crate) fn close_current(&self, cx: &mut AsyncApp) -> Result<()> {
        let tab = self.current()?;
        let unsent = tab.read_with(cx, |tab, cx| tab.design_notes.read(cx).count());
        anyhow::ensure!(
            unsent == 0,
            "The tab stays open: the user wrote design notes in it that are not sent yet. \
             Ask them to send or remove the notes."
        );
        let (window, workspace) = {
            let inner = self.0.borrow();
            (inner.window, inner.workspace.clone())
        };
        window.update(cx, |_, window, cx| {
            let workspace = workspace.upgrade().context("The window was closed")?;
            let pane = workspace
                .read(cx)
                .panes()
                .iter()
                .find(|pane| pane.read(cx).index_for_item(&tab).is_some())
                .cloned()
                .context("The tab is no longer in the window")?;
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(tab.entity_id(), workspace::SaveIntent::Skip, window, cx)
                    .detach_and_log_err(cx)
            });
            anyhow::Ok(())
        })??;
        Ok(())
    }
}

/// An agent's first tab goes in a pane split off to the right, so the agent
/// stays in view beside it; later ones join the pane of the tab before.
fn place_tab(
    workspace: &mut Workspace,
    tab: &Entity<BrowserView>,
    beside: Option<&Entity<BrowserView>>,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Workspace>,
) {
    // Splitting focuses the new pane; the person at the keyboard keeps theirs.
    let focused = window.focused(cx);
    let pane = beside
        .and_then(|beside| {
            workspace
                .panes()
                .iter()
                .find(|pane| pane.read(cx).index_for_item(beside).is_some())
                .cloned()
        })
        .unwrap_or_else(|| {
            let active = workspace.active_pane().clone();
            workspace.split_pane(active, SplitDirection::Right, window, cx)
        });
    pane.update(cx, |pane, cx| {
        pane.add_item(Box::new(tab.clone()), false, false, None, window, cx)
    });
    if let Some(focused) = focused {
        window.focus(&focused, cx);
    }
}

/// The address an agent asked for, as the page will be sent to it. Only the
/// web and a blank page: a local file or `view-source:` goes through a person
/// typing it, never through an agent.
pub(crate) fn web_address(address: &str) -> Result<String> {
    let url = resolve_address_input(address, crate::browser_url::DEFAULT_SEARCH_URL)
        .context("The address is empty")?;
    anyhow::ensure!(
        is_page_url(&url),
        "Only http and https addresses can be opened, not {url}"
    );
    Ok(url)
}

/// Waits for `tab` to finish loading what it was just asked to, then answers
/// with where it ended up.
pub(crate) async fn settle(tab: &Entity<BrowserView>, cx: &mut AsyncApp) -> Result<PageState> {
    let mut waited = Duration::ZERO;
    let mut saw_loading = false;
    loop {
        let (live, loading) = tab.read_with(cx, |tab, _| (tab.has_live_page(), tab.loading));
        saw_loading |= loading;
        let started_or_never_will = saw_loading || waited >= LOAD_START_GRACE;
        let loaded = live && !loading && started_or_never_will;
        if loaded || waited >= LOAD_TIMEOUT {
            return Ok(tab.read_with(cx, |tab, _| PageState {
                url: tab.url().to_string(),
                title: tab.title.clone(),
                loaded,
            }));
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
    }
}
