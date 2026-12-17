use crate::remote_link_forwarding::{
    ForwardTask, forward_remote_port, remote_port_to_forward, rewrite_to_local_port,
};
use crate::{NotificationId, Toast, Workspace};
use gpui::{App, ClipboardItem, Entity, Focusable as _, Global, SharedString, Window};
use remote::RemoteClient;
use ui::{ContextMenu, IconName};
use util::ResultExt as _;
use zode_actions::browser::OpenUrlInBrowser;

/// Names the window an agent tab lives in, in the environment of the agent it
/// starts. The CLI forwards it with the links `$BROWSER` hands over, so they
/// open next to the agent rather than in whichever window is in front.
pub const AGENT_WINDOW_ENV_VAR: &str = "ZODE_AGENT_WINDOW";

/// Where a clicked link should open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenLinkTarget {
    /// Wherever the browser settings say.
    Default,
    /// A browser tab inside the IDE.
    Ide,
    /// The system's default browser.
    System,
}

/// What the in-IDE browser can do right now, kept current by `browser_ui`.
///
/// Lives here rather than in `browser_ui` so the editor, the terminal and the
/// previews can route links without depending on the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InIdeBrowser {
    /// False where no webview can be made: an unsupported platform, a missing
    /// WebView2 runtime, or a webview that failed to start.
    pub available: bool,
    /// Whether `OpenLinkTarget::Default` means the IDE.
    pub opens_links_by_default: bool,
    /// Whether a `localhost` link printed by a remote project is forwarded to
    /// this machine before it opens.
    pub forward_remote_localhost: bool,
    /// Whether an agent tab points `$BROWSER` at the IDE, so links its tools
    /// open land in a browser tab here.
    pub agent_urls_open_in_ide: bool,
    /// Whether an agent tab gets the browser tools over MCP.
    pub agent_browser_tools: bool,
}

impl Default for InIdeBrowser {
    fn default() -> Self {
        Self {
            available: false,
            opens_links_by_default: false,
            forward_remote_localhost: true,
            agent_urls_open_in_ide: true,
            agent_browser_tools: true,
        }
    }
}

impl Global for InIdeBrowser {}

/// Opens a link someone clicked in content (terminal output, code, a preview).
///
/// Only http and https open inside the IDE. Everything else, and every link
/// when the in-IDE browser is unavailable, goes to the system. Sign-in and other
/// flows that need the system browser's cookies must keep calling
/// `cx.open_url` directly instead of this.
pub fn open_link(url: &str, target: OpenLinkTarget, window: &mut Window, cx: &mut App) {
    let Some((remote_client, remote_port)) = remote_port_to_forward_for_window(url, window, cx)
    else {
        open_link_now(url, target, window, cx);
        return;
    };
    let forward = forward_remote_port(&remote_client, remote_port, cx);
    open_link_once_forwarded(url, target, forward, window, cx);
}

/// A loopback link printed by a remote project names a port on the remote
/// machine, so it is forwarded first when the connection allows it.
fn remote_port_to_forward_for_window(
    url: &str,
    window: &Window,
    cx: &App,
) -> Option<(Entity<RemoteClient>, u16)> {
    let workspace = Workspace::for_window(window, cx)?;
    let remote_client = workspace.read(cx).project().read(cx).remote_client()?;
    let remote_port = remote_port_to_forward(url, remote_client.read(cx), cx)?;
    Some((remote_client, remote_port))
}

/// Opens the link at the forwarded port once the forward is up. When it fails
/// the link stays unopened: `localhost:PORT` here would reach whatever happens
/// to listen on this machine, so the user chooses from a toast.
fn open_link_once_forwarded(
    url: &str,
    target: OpenLinkTarget,
    forward: ForwardTask,
    window: &mut Window,
    cx: &mut App,
) {
    let url = url.to_string();
    window
        .spawn(cx, async move |cx| {
            let forwarded = forward.await;
            cx.update(|window, cx| match forwarded {
                Ok(local_port) => {
                    let opened = rewrite_to_local_port(&url, local_port).unwrap_or(url);
                    open_link_now(&opened, target, window, cx);
                }
                Err(reason) => show_forward_failed(url, target, reason, window, cx),
            })
            .log_err();
        })
        .detach();
}

fn show_forward_failed(
    url: String,
    target: OpenLinkTarget,
    reason: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    struct ForwardFailed;

    let Some(workspace) = Workspace::for_window(window, cx) else {
        log::error!("could not forward {url}: {reason}");
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<ForwardFailed>(),
                format!("Could not forward the link to this machine: {reason}"),
            )
            .on_click("Open original URL", move |window, cx| {
                open_link_now(&url, target, window, cx)
            }),
            cx,
        );
    });
}

fn open_link_now(url: &str, target: OpenLinkTarget, window: &mut Window, cx: &mut App) {
    if opens_in_ide(url, target, cx) && dispatch_to_ide_browser(url, window, cx) {
        return;
    }
    cx.open_url(url);
}

/// Sends the link to the in-IDE browser, whose handler lives on the workspace.
/// False when no handler can be reached, so the caller can open the link
/// elsewhere instead of losing it.
fn dispatch_to_ide_browser(url: &str, window: &mut Window, cx: &mut App) -> bool {
    let action = OpenUrlInBrowser {
        url: url.to_string(),
    };
    if window.is_action_available(&action, cx) {
        window.dispatch_action(Box::new(action), cx);
        return true;
    }
    dispatch_through_workspace(action, window, cx);
    true
}

/// Focus outside the workspace (a toast, nothing focused) is still a window with
/// an IDE browser. Deferred like `dispatch_action`: callers often hold a lease
/// on an editor or terminal, and opening a tab deactivates the item in front,
/// which would update that leased entity.
fn dispatch_through_workspace(action: OpenUrlInBrowser, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let focus_handle =
            Workspace::for_window(window, cx).map(|workspace| workspace.focus_handle(cx));
        match focus_handle {
            Some(focus_handle) if window.is_action_available_in(&action, &focus_handle) => {
                focus_handle.dispatch_action(&action, window, cx)
            }
            _ => cx.open_url(&action.url),
        }
    });
}

pub(crate) fn opens_in_ide(url: &str, target: OpenLinkTarget, cx: &App) -> bool {
    let browser = cx.try_global::<InIdeBrowser>().copied().unwrap_or_default();
    let wants_ide = match target {
        OpenLinkTarget::Default => browser.opens_links_by_default,
        OpenLinkTarget::Ide => true,
        OpenLinkTarget::System => false,
    };
    wants_ide && browser.available && is_web_url(url)
}

/// The entries a context menu shows when it was opened on a link: open in the
/// IDE, open in the system browser, copy. Shared by the editor and the terminal
/// so both offer the same choice.
pub fn link_menu_entries(menu: ContextMenu, url: &str) -> ContextMenu {
    let in_ide = url.to_string();
    let in_system = url.to_string();
    let copied = url.to_string();
    menu.item(
        ui::ContextMenuEntry::new("Open in IDE Browser")
            .icon(IconName::Public)
            .handler(move |window, cx| open_link(&in_ide, OpenLinkTarget::Ide, window, cx)),
    )
    .item(
        ui::ContextMenuEntry::new("Open in Default Browser")
            .icon(IconName::ArrowUpRight)
            .handler(move |window, cx| open_link(&in_system, OpenLinkTarget::System, window, cx)),
    )
    .item(
        ui::ContextMenuEntry::new("Copy Link")
            .icon(IconName::Copy)
            .handler(move |_window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
            }),
    )
    .separator()
}

fn is_web_url(url: &str) -> bool {
    let lowercase = url.trim_start().to_ascii_lowercase();
    lowercase.starts_with("http://") || lowercase.starts_with("https://")
}

impl Workspace {
    /// If the active pane is showing an item of type `T`, steps back to the tab
    /// that was showing before it and returns true. A rail toggle uses this so
    /// its second press puts the tool away without closing it.
    pub fn step_back_from_active_item<T: 'static>(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let pane = self.active_pane().clone();
        // The whole read is taken through one borrow: reaching for the pane again
        // partway through is how this repo has previously turned a stale read
        // into an abort.
        let previous = {
            let pane = pane.read(cx);
            let showing_item = pane
                .active_item()
                .and_then(|item| item.downcast::<T>())
                .is_some();
            if !showing_item {
                return false;
            }
            // The last entry is the tab just activated -- `Pane::update_history`
            // dedupes then pushes -- so the one before it is where the press goes.
            pane.activation_history()
                .iter()
                .rev()
                .skip(1)
                .find_map(|entry| {
                    pane.items()
                        .position(|item| item.item_id() == entry.entity_id)
                })
        };
        // Nothing to step back to: a pane holding only this stays as it is.
        let Some(index) = previous else {
            return false;
        };
        pane.update(cx, |pane, cx| {
            pane.activate_item(index, true, true, window, cx)
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_test;
    use fs::FakeFs;
    use futures::FutureExt as _;
    use gpui::{AppContext as _, Task, TestAppContext, VisualTestContext};
    use project::Project;
    use std::{cell::RefCell, rc::Rc};

    fn routes_to_ide(
        cx: &mut TestAppContext,
        browser: Option<InIdeBrowser>,
        url: &str,
        target: OpenLinkTarget,
    ) -> bool {
        cx.update(|cx| {
            if let Some(browser) = browser {
                cx.set_global(browser);
            }
            opens_in_ide(url, target, cx)
        })
    }

    const READY_IDE: InIdeBrowser = InIdeBrowser {
        available: true,
        opens_links_by_default: true,
        forward_remote_localhost: true,
        agent_urls_open_in_ide: true,
        agent_browser_tools: true,
    };
    const READY_SYSTEM: InIdeBrowser = InIdeBrowser {
        available: true,
        opens_links_by_default: false,
        forward_remote_localhost: true,
        agent_urls_open_in_ide: true,
        agent_browser_tools: true,
    };
    const UNAVAILABLE: InIdeBrowser = InIdeBrowser {
        available: false,
        opens_links_by_default: true,
        forward_remote_localhost: true,
        agent_urls_open_in_ide: true,
        agent_browser_tools: true,
    };

    #[gpui::test]
    fn web_links_follow_the_setting(cx: &mut TestAppContext) {
        assert!(routes_to_ide(
            cx,
            Some(READY_IDE),
            "http://localhost:3000",
            OpenLinkTarget::Default
        ));
        assert!(!routes_to_ide(
            cx,
            Some(READY_SYSTEM),
            "https://example.com",
            OpenLinkTarget::Default
        ));
    }

    #[gpui::test]
    fn an_explicit_target_overrides_the_setting(cx: &mut TestAppContext) {
        assert!(routes_to_ide(
            cx,
            Some(READY_SYSTEM),
            "https://example.com",
            OpenLinkTarget::Ide
        ));
        assert!(!routes_to_ide(
            cx,
            Some(READY_IDE),
            "https://example.com",
            OpenLinkTarget::System
        ));
    }

    #[gpui::test]
    fn other_schemes_always_go_to_the_system(cx: &mut TestAppContext) {
        for url in [
            "mailto:a@b.c",
            "file:///tmp/a.html",
            "zode://settings",
            "javascript:alert(1)",
        ] {
            assert!(
                !routes_to_ide(cx, Some(READY_IDE), url, OpenLinkTarget::Ide),
                "{url}"
            );
        }
    }

    #[gpui::test]
    fn an_unavailable_browser_sends_everything_to_the_system(cx: &mut TestAppContext) {
        assert!(!routes_to_ide(
            cx,
            Some(UNAVAILABLE),
            "https://example.com",
            OpenLinkTarget::Default
        ));
        assert!(!routes_to_ide(
            cx,
            Some(UNAVAILABLE),
            "https://example.com",
            OpenLinkTarget::Ide
        ));
    }

    #[gpui::test]
    fn without_a_browser_registered_links_go_to_the_system(cx: &mut TestAppContext) {
        assert!(!routes_to_ide(
            cx,
            None,
            "https://example.com",
            OpenLinkTarget::Ide
        ));
    }

    #[gpui::test]
    fn scheme_matching_ignores_case(cx: &mut TestAppContext) {
        assert!(routes_to_ide(
            cx,
            Some(READY_IDE),
            "HTTPS://Example.com",
            OpenLinkTarget::Default
        ));
    }

    const SAMPLE_URL: &str = "http://localhost:3000/app?x=1";

    async fn workspace_window(
        browser: InIdeBrowser,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        init_test(cx);
        cx.update(|cx| cx.set_global(browser));
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            crate::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        (workspace, cx)
    }

    fn forwarded(result: Result<u16, SharedString>) -> ForwardTask {
        Task::ready(result).shared()
    }

    #[gpui::test]
    async fn a_forwarded_link_opens_at_the_local_port(cx: &mut TestAppContext) {
        let (_workspace, cx) = workspace_window(READY_SYSTEM, cx).await;
        cx.update(|window, cx| {
            open_link_once_forwarded(
                SAMPLE_URL,
                OpenLinkTarget::System,
                forwarded(Ok(49152)),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://127.0.0.1:49152/app?x=1")
        );
    }

    #[gpui::test]
    async fn a_failed_forward_shows_a_toast_and_opens_nothing(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace_window(READY_SYSTEM, cx).await;
        cx.update(|window, cx| {
            open_link_once_forwarded(
                SAMPLE_URL,
                OpenLinkTarget::System,
                forwarded(Err("the forward did not start".into())),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(cx.opened_url(), None, "localhost here is another service");
        let toasts = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(toasts, 1);
    }

    #[gpui::test]
    async fn a_link_with_no_ide_browser_handler_falls_back_to_the_system(cx: &mut TestAppContext) {
        let (_workspace, cx) = workspace_window(READY_IDE, cx).await;
        cx.update(|window, cx| open_link("https://example.com/a", OpenLinkTarget::Ide, window, cx));
        cx.run_until_parked();
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/a"));
    }

    #[gpui::test]
    async fn a_link_goes_to_the_ide_browser_when_its_handler_is_reachable(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace_window(READY_IDE, cx).await;
        let received = Rc::new(RefCell::new(Vec::new()));
        workspace.update(cx, |workspace, _| {
            let received = received.clone();
            workspace.register_action(move |_, action: &OpenUrlInBrowser, _, _| {
                received.borrow_mut().push(action.url.clone());
            });
        });
        workspace.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.update(|window, cx| open_link("https://example.com/a", OpenLinkTarget::Ide, window, cx));
        cx.run_until_parked();
        assert_eq!(
            *received.borrow(),
            vec!["https://example.com/a".to_string()]
        );
        assert_eq!(cx.opened_url(), None);
    }

    /// Editors and terminals open links from inside their own update. When the
    /// handler is reached through the workspace rather than the focused element,
    /// it must not run until that update is over, or opening a tab would update
    /// the entity still being updated.
    #[gpui::test]
    async fn a_link_sent_through_the_workspace_waits_for_the_callers_update(
        cx: &mut TestAppContext,
    ) {
        let (workspace, cx) = workspace_window(READY_IDE, cx).await;
        let leased = cx.new(|_| 0usize);
        workspace.update(cx, |workspace, _| {
            let leased = leased.clone();
            workspace.register_action(move |_, _: &OpenUrlInBrowser, _, cx| {
                leased.update(cx, |count, _| *count += 1);
            });
        });
        workspace.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        leased.update_in(cx, |_, window, cx| {
            let action = OpenUrlInBrowser {
                url: "https://example.com/a".to_string(),
            };
            dispatch_through_workspace(action, window, cx)
        });
        cx.run_until_parked();

        assert_eq!(leased.read_with(cx, |count, _| *count), 1);
        assert_eq!(cx.opened_url(), None);
    }
}
