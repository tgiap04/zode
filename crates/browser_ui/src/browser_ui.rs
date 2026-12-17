//! A browser as an editor tab, built on the system webview (WKWebView on macOS,
//! WebView2 on Windows). Nothing starts until a tab is shown: a restored or
//! long-hidden tab holds only its URL.

mod agent_tools;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod browser_downloads;
mod browser_item;
mod browser_settings;
mod browser_url;
mod browser_view;
mod browser_view_render;
mod browser_viewport;
mod browser_window;
mod devtools;
mod devtools_window;
mod page_view;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod wry_page_view;

#[cfg(test)]
mod browser_view_tests;

pub use browser_settings::{BrowserSettings, OpenLinksIn};
pub use browser_url::resolve_address_input;
pub use browser_view::BrowserView;

use browser_view::BLANK_URL;
use gpui::{App, AppContext as _, Context, Window};
use settings::{Settings as _, SettingsStore};
use workspace::{InIdeBrowser, Workspace};
use zode_actions::browser::{NewBrowserTab, OpenInFloatingWindow, OpenUrlInBrowser, ToggleBrowser};

pub fn init(cx: &mut App) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    cx.set_global(page_view::GlobalPageViewFactory(std::rc::Rc::new(
        wry_page_view::WryPageViewFactory::new(),
    )));
    init_without_platform_factory(cx);
}

/// Initializes the browser with pages that never touch a real webview, for
/// other crates' tests.
#[cfg(any(test, feature = "test-support"))]
pub fn init_with_fake_pages(cx: &mut App) {
    cx.set_global(page_view::GlobalPageViewFactory(std::rc::Rc::new(
        page_view::fake::FakePageViewFactory {
            log: std::rc::Rc::default(),
            fail: false,
        },
    )));
    init_without_platform_factory(cx);
}

/// Everything but the webview factory, so tests can install a fake one.
pub(crate) fn init_without_platform_factory(cx: &mut App) {
    workspace::register_serializable_item::<BrowserView>(cx);
    agent_tools::init(cx);
    sync_link_routing(cx);
    cx.observe_global::<SettingsStore>(sync_link_routing)
        .detach();

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &ToggleBrowser, window, cx| {
            if workspace.step_back_from_active_item::<BrowserView>(window, cx) {
                return;
            }
            let existing = workspace.items_of_type::<BrowserView>(cx).next();
            if let Some(existing) = existing {
                workspace.activate_item(&existing, true, true, window, cx);
            } else {
                open_tab(workspace, BLANK_URL.to_string(), window, cx);
            }
        });
        workspace.register_action(|workspace, _: &NewBrowserTab, window, cx| {
            open_tab(workspace, BLANK_URL.to_string(), window, cx);
        });
        workspace.register_action(|workspace, action: &OpenUrlInBrowser, window, cx| {
            // Any caller can dispatch this, so only the web and a blank page
            // are opened, the same as a link a page asks for.
            if browser_url::is_page_url(&action.url) {
                open_tab(workspace, action.url.clone(), window, cx);
            } else {
                log::warn!("ignored a request to open a non-web address in the browser");
            }
        });
        // A focused browser tab answers this itself with its own page; this is
        // the command palette's road when none is focused.
        workspace.register_action(|workspace, _: &OpenInFloatingWindow, _window, cx| {
            let (url, zoom) = workspace
                .active_item_as::<BrowserView>(cx)
                .map(|view| {
                    let view = view.read(cx);
                    (view.url().to_string(), view.zoom)
                })
                .unwrap_or_else(|| (BLANK_URL.to_string(), 1.0));
            browser_window::open_in_floating_window(url, zoom, cx);
        });
    })
    .detach();
}

/// A blank browser, for hosts other than the editor's panes such as the
/// floating window.
pub fn new_blank_browser(window: &mut Window, cx: &mut App) -> gpui::Entity<BrowserView> {
    cx.new(|cx| BrowserView::new(BLANK_URL.to_string(), 1.0, window, cx))
}

fn open_tab(
    workspace: &mut Workspace,
    url: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let view = cx.new(|cx| BrowserView::new(url, 1.0, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

fn sync_link_routing(cx: &mut App) {
    let opens_links_by_default = BrowserSettings::get_global(cx).open_links_in == OpenLinksIn::Ide;
    let available = page_view::page_view_factory(cx).is_some()
        && cx
            .try_global::<InIdeBrowser>()
            .is_none_or(|browser| browser.available);
    let browser = InIdeBrowser {
        available,
        opens_links_by_default,
        forward_remote_localhost: BrowserSettings::get_global(cx).forward_remote_localhost,
        agent_urls_open_in_ide: BrowserSettings::get_global(cx).agent_urls_open_in_ide,
        agent_browser_tools: BrowserSettings::get_global(cx).agent_browser_tools,
    };
    if cx.try_global::<InIdeBrowser>() != Some(&browser) {
        cx.set_global(browser);
    }
}

/// A webview failed to start (on Windows, usually a missing WebView2 runtime):
/// links go to the system browser from now on.
pub(crate) fn mark_unavailable(cx: &mut App) {
    let mut browser = cx.try_global::<InIdeBrowser>().copied().unwrap_or_default();
    browser.available = false;
    cx.set_global(browser);
}
