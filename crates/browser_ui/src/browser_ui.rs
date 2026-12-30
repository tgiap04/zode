//! A browser as an editor tab, built on the system webview (WKWebView on macOS,
//! WebView2 on Windows) or, on Linux, on an installed Chromium. Nothing starts until a tab is shown: a restored or
//! long-hidden tab holds only its URL.

mod address_masking;
mod address_suggestions;
mod agent_tools;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
mod browser_downloads;
#[cfg(target_os = "windows")]
mod browser_extensions_windows;
mod browser_history;
mod browser_item;
mod browser_manager;
mod browser_passwords;
mod browser_profiles;
mod browser_settings;
mod browser_url;
mod browser_view;
mod browser_view_render;
mod browser_viewport;
mod browser_window;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod chromium_page_view;
mod design_mode;
mod devtools;
mod devtools_window;
mod media_file;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
mod page_messages;
mod page_screenshot;
mod page_view;
mod painted_page;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod wry_page_view;

#[cfg(test)]
mod browser_view_tests;
#[cfg(test)]
mod media_file_tests;
#[cfg(test)]
mod painted_page_tests;

pub use browser_settings::{BrowserSettings, OpenLinksIn};
pub use browser_url::resolve_address_input;
pub use browser_view::BrowserView;

use anyhow::Context as _;
use browser_data::profiles::ProfileId;
use browser_view::BLANK_URL;
use gpui::{App, AppContext as _, Context, Window};
use settings::{Settings as _, SettingsStore};
use terminal_view::SendQuickPromptToAgent;
use util::ResultExt as _;
use workspace::{InIdeBrowser, Workspace};
use zode_actions::browser::{NewBrowserTab, OpenInFloatingWindow, OpenUrlInBrowser, ToggleBrowser};

pub fn init(cx: &mut App) {
    browser_passwords::init(Some(paths::data_dir().clone()), cx);
    browser_profiles::init(Some(paths::data_dir().clone()), cx);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    cx.set_global(page_view::GlobalPageViewFactory(std::rc::Rc::new(
        wry_page_view::WryPageViewFactory::new(),
    )));
    #[cfg(target_os = "linux")]
    cx.set_global(page_view::GlobalPageViewFactory(std::rc::Rc::new(
        chromium_page_view::ChromiumPageViewFactory::new(),
    )));
    cx.background_spawn(async {
        design_mode::delete_old_pictures()
            .context("deleting old pictures of design notes")
            .log_err()
    })
    .detach();
    cx.background_spawn(async { media_file::delete_old_copies() })
        .detach();
    init_without_platform_factory(cx);
    #[cfg(target_os = "linux")]
    chromium_page_view::check_for_a_browser(cx);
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
    if !browser_profiles::BrowserProfiles::is_ready(cx) {
        browser_passwords::init(None, cx);
        browser_profiles::init(None, cx);
    }
    workspace::register_serializable_item::<BrowserView>(cx);
    // Asked before the editor's, which was registered first.
    workspace::register_project_item::<BrowserView>(cx);
    agent_tools::init(cx);
    sync_link_routing(cx);
    cx.observe_global::<SettingsStore>(sync_link_routing)
        .detach();

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &ToggleBrowser, window, cx| {
            // A tab showing a file is that file's, not "the browser".
            let on_a_file = workspace
                .active_item_as::<BrowserView>(cx)
                .is_some_and(|view| view.read(cx).shows_file(cx));
            if !on_a_file && workspace.step_back_from_active_item::<BrowserView>(window, cx) {
                return;
            }
            let existing = workspace
                .items_of_type::<BrowserView>(cx)
                .find(|view| !view.read(cx).shows_file(cx));
            if let Some(existing) = existing {
                workspace.activate_item(&existing, true, true, window, cx);
            } else {
                open_tab(workspace, BLANK_URL.to_string(), window, cx);
            }
        });
        // A terminal's quick command that is a prompt. Handled here because
        // `terminal_view` is under `agent_ui` and cannot reach an agent.
        workspace.register_action(|_, action: &SendQuickPromptToAgent, window, cx| {
            let workspace = cx.entity();
            let prompt = action.prompt.clone();
            // Sending updates this workspace, which is being updated here.
            window.defer(cx, move |window, cx| {
                agent_ui::prompt_to_agent::send_prompt_to_agent(&workspace, &prompt, window, cx);
            });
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
            let (url, zoom, profile, media_file) = workspace
                .active_item_as::<BrowserView>(cx)
                .map(|view| {
                    let view = view.read(cx);
                    (
                        view.url().to_string(),
                        view.zoom,
                        view.profile.clone(),
                        view.media_file.clone(),
                    )
                })
                .unwrap_or_else(|| {
                    let profile = browser_profiles::for_new_tab(workspace, cx);
                    (BLANK_URL.to_string(), 1.0, profile, None)
                });
            browser_window::open_in_floating_window(url, zoom, profile, media_file, cx);
        });
        browser_manager::register(workspace);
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
    let profile = browser_profiles::for_new_tab(workspace, cx);
    open_tab_in(profile, workspace, url, window, cx);
}

pub(crate) fn open_tab_in(
    profile: ProfileId,
    workspace: &mut Workspace,
    url: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> gpui::Entity<BrowserView> {
    let view = cx.new(|cx| BrowserView::new(url, 1.0, window, cx).in_profile(profile));
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view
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

/// While no webview starts (on Windows, usually for want of the WebView2
/// runtime), links go to the system browser.
pub(crate) fn mark_available(available: bool, cx: &mut App) {
    let mut browser = cx.try_global::<InIdeBrowser>().copied().unwrap_or_default();
    if browser.available != available {
        browser.available = available;
        cx.set_global(browser);
    }
}
