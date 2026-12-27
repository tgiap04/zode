//! The Issues tab: Jira and Linear issues in an editor tab, one issue per tab
//! beside it.
//!
//! Nothing is sent until the tab is opened, and it is not restored at
//! start-up. No secret is kept here: see [`issue_trackers`].

mod connect_form;
mod connections;
mod create_issue;
mod issue_view;
mod issue_view_render;
mod issues_view;
mod issues_view_render;
mod remote_markdown;

use gpui::{App, AppContext as _, Context, Entity, Window, actions};
use workspace::Workspace;

pub use connections::{Connections, TrackerEnvironment, TrackerFactory};
pub use issues_view::IssuesView;

actions!(
    issue_trackers,
    [
        /// Opens the tab of Jira and Linear issues.
        OpenIssues
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &OpenIssues, window, cx| {
            open(workspace, window, cx);
        });
    })
    .detach();
}

/// Whether Jira or Linear has been connected, for places that offer the tab
/// only then. Reads the saved list once; nothing is sent.
pub fn has_connections(cx: &mut App) -> bool {
    !Connections::global(cx).read(cx).list().is_empty()
}

/// Brings the Issues tab forward, or opens one.
pub fn open(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<IssuesView> {
    let existing = workspace.items_of_type::<IssuesView>(cx).next();
    if let Some(existing) = existing {
        workspace.activate_item(&existing, true, true, window, cx);
        return existing;
    }
    let view = cx.new(|cx| IssuesView::new(window, cx));
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view
}

#[cfg(test)]
mod view_tests;
