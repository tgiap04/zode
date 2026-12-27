//! The reviews tab: merge requests and pull requests of GitLab, Bitbucket,
//! Azure DevOps and Gitea in an editor tab, one review per tab beside it.
//!
//! Nothing is sent until the tab is opened, and it is not restored at
//! start-up. No secret is kept here: see [`code_hosts`].

mod connect_form;
mod connections;
mod create_review;
mod projects;
mod remote_markdown;
mod review_files;
mod review_view;
mod review_view_render;
mod reviews_view;
mod reviews_view_render;

use gpui::{App, AppContext as _, Context, Entity, Window, actions};
use workspace::Workspace;

pub use connections::{CodeHostEnvironment, Connections, HostFactory};
pub use reviews_view::ReviewsView;

actions!(
    code_hosts,
    [
        /// Opens the tab of GitLab, Bitbucket, Azure DevOps and Gitea reviews.
        OpenReviews
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &OpenReviews, window, cx| {
            open(workspace, window, cx);
        });
    })
    .detach();
}

/// Whether a code host has been connected, for places that offer the tab only
/// then. Reads the saved list once; nothing is sent.
pub fn has_connections(cx: &mut App) -> bool {
    !Connections::global(cx).read(cx).list().is_empty()
}

/// Brings the reviews tab forward, or opens one.
pub fn open(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<ReviewsView> {
    let existing = workspace.items_of_type::<ReviewsView>(cx).next();
    if let Some(existing) = existing {
        workspace.activate_item(&existing, true, true, window, cx);
        return existing;
    }
    let project = workspace.project().clone();
    let view = cx.new(|cx| ReviewsView::new(project, window, cx));
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view
}

#[cfg(test)]
mod view_tests;
