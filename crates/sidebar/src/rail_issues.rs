use code_hosts_ui::{OpenReviews, ReviewsView};
use gpui::{Action, AnyElement, App, Context};
use i18n::t;
use issue_trackers_ui::{IssuesView, OpenIssues};
use ui::{Tooltip, prelude::*};
use workspace::Item;

use crate::Sidebar;
use crate::rail::rail_button;

impl Sidebar {
    /// Offered only to someone who has connected Jira or Linear. Connecting the
    /// first one starts from the command palette.
    pub(crate) fn shows_issues_button(&self, cx: &App) -> bool {
        !self.issue_connections.read(cx).list().is_empty()
    }

    /// Offered only to someone who has connected GitLab, Bitbucket, Azure
    /// DevOps or Gitea.
    pub(crate) fn shows_reviews_button(&self, cx: &App) -> bool {
        !self.review_connections.read(cx).list().is_empty()
    }

    pub(crate) fn render_rail_issues(&self, cx: &mut Context<Self>) -> AnyElement {
        tab_button::<IssuesView>(
            rail_button("project-rail-issues", IconName::ListTodo),
            t("Jira and Linear Issues"),
            OpenIssues,
            self,
            cx,
        )
    }

    pub(crate) fn render_rail_reviews(&self, cx: &mut Context<Self>) -> AnyElement {
        tab_button::<ReviewsView>(
            rail_button("project-rail-reviews", IconName::PullRequest),
            t("Reviews"),
            OpenReviews,
            self,
            cx,
        )
    }
}

/// `button`, for the one tab of type `V` that `open` brings forward.
fn tab_button<V: Item>(
    button: IconButton,
    label: &'static str,
    open: impl Action + Clone,
    sidebar: &Sidebar,
    cx: &App,
) -> AnyElement {
    let is_open = sidebar.multi_workspace.upgrade().is_some_and(|workspaces| {
        let workspace = workspaces.read(cx).workspace().read(cx);
        workspace.items_of_type::<V>(cx).next().is_some()
    });
    button
        .toggle_state(is_open)
        .tooltip({
            let open = open.clone();
            move |_window, cx| Tooltip::for_action(label, &open, cx)
        })
        // Dispatched for the reason `render_rail_github` is.
        .on_click(move |_, window, cx| window.dispatch_action(Box::new(open.clone()), cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Arc;

    use code_hosts_ui::{CodeHostEnvironment, ReviewsView};
    use credentials_provider::CredentialsProvider;
    use db::{AppDatabase, kvp::KeyValueStore};
    use gpui::{AsyncApp, Modifiers, TestAppContext};
    use issue_trackers_ui::{IssuesView, TrackerEnvironment};

    use crate::rail_test_support::{TwoProjects, redraw, two_projects};

    /// Keeps the tab off the real keychain. With no secret it asks nobody.
    struct EmptyKeychain;

    type Answer<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>>;

    impl CredentialsProvider for EmptyKeychain {
        fn read_credentials<'a>(
            &'a self,
            _: &'a str,
            _: &'a AsyncApp,
        ) -> Answer<'a, Option<(String, Vec<u8>)>> {
            Box::pin(async { Ok(None) })
        }

        fn write_credentials<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: &'a [u8],
            _: &'a AsyncApp,
        ) -> Answer<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn delete_credentials<'a>(&'a self, _: &'a str, _: &'a AsyncApp) -> Answer<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    #[gpui::test]
    async fn the_issues_button_is_offered_only_once_a_tracker_is_connected(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_global(AppDatabase::test_new()));
        let (_projects, cx) = two_projects(cx).await;
        assert!(cx.debug_bounds("ICON-ListTodo").is_none());
        assert!(cx.debug_bounds("ICON-PullRequest").is_none());
    }

    #[gpui::test]
    async fn the_reviews_button_opens_the_tab(cx: &mut TestAppContext) {
        let store = cx.update(|cx| {
            cx.set_global(AppDatabase::test_new());
            cx.set_global(CodeHostEnvironment {
                credentials: Arc::new(EmptyKeychain),
                make_host: Arc::new(|_, _, _| unreachable!("there is no secret to use")),
            });
            KeyValueStore::global(cx)
        });
        let saved = r#"[{"id":"1","name":"Work","kind":"git_lab","site":"https://gitlab.com"}]"#;
        store
            .write_kvp("code_hosts.connections".into(), saved.into())
            .await
            .unwrap();
        let (
            TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = two_projects(cx).await;

        let button = cx.debug_bounds("ICON-PullRequest").expect("it is offered");
        cx.simulate_click(button.center(), Modifiers::none());
        redraw(cx);
        let workspace =
            multi_workspace.read_with(cx, |workspaces, _| workspaces.workspace().clone());
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items_of_type::<ReviewsView>(cx).count(), 1);
        });
    }

    #[gpui::test]
    async fn the_issues_button_opens_the_tab(cx: &mut TestAppContext) {
        let store = cx.update(|cx| {
            // Tests share one otherwise, and would see this connection.
            cx.set_global(AppDatabase::test_new());
            cx.set_global(TrackerEnvironment {
                credentials: Arc::new(EmptyKeychain),
                make_tracker: Arc::new(|_, _, _| unreachable!("there is no secret to use")),
            });
            KeyValueStore::global(cx)
        });
        let saved = r#"[{"id":"1","name":"Work","kind":"linear","site":"https://api.linear.app"}]"#;
        store
            .write_kvp("issue_trackers.connections".into(), saved.into())
            .await
            .unwrap();
        let (
            TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = two_projects(cx).await;

        let button = cx.debug_bounds("ICON-ListTodo").expect("it is offered");
        cx.simulate_click(button.center(), Modifiers::none());
        redraw(cx);
        let workspace =
            multi_workspace.read_with(cx, |workspaces, _| workspaces.workspace().clone());
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items_of_type::<IssuesView>(cx).count(), 1);
        });
    }
}
