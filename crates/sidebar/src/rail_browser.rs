use crate::Sidebar;
use crate::rail::rail_button;
use browser_ui::BrowserView;
use gpui::{AnyElement, App, Context, Window};
use i18n::t;
use ui::{Tooltip, prelude::*};

impl Sidebar {
    /// Whether a browser tab is open anywhere in the editor's panes. Same shape
    /// as `database_tab_open` beside it.
    pub(crate) fn browser_tab_open(&self, cx: &App) -> bool {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return false;
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        workspace
            .read(cx)
            .items_of_type::<BrowserView>(cx)
            // A tab showing a file of the project is that file, not the browser.
            .any(|view| !view.read(cx).shows_file(cx))
    }

    /// The button that opens the in-IDE browser, a pane item like the database.
    pub(crate) fn render_rail_browser(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_open = self.browser_tab_open(cx);

        rail_button("project-rail-browser", IconName::Public)
            .toggle_state(is_open)
            .tooltip(move |_window, cx| {
                Tooltip::for_action(
                    if is_open {
                        t("Hide Browser")
                    } else {
                        t("Show Browser")
                    },
                    &zode_actions::browser::ToggleBrowser,
                    cx,
                )
            })
            // Dispatch rather than reaching into the workspace: this body runs
            // inside `Sidebar::update`, and opening a tab reaches back through
            // the workspace. Same trap as `render_rail_database`.
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(zode_actions::browser::ToggleBrowser), cx)
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crate::Sidebar;
    use crate::sidebar_tests::init_test;
    use browser_ui::BrowserView;
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext};
    use project::Project;
    use util::path;
    use workspace::MultiWorkspace;

    /// The button lights from whether a tab exists, and pressing what it is wired
    /// to really opens one -- a button wired to nothing is a defect this repo has
    /// shipped before.
    #[gpui::test]
    async fn the_browser_button_opens_a_tab_and_lights(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let sidebar = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(entity, window, cx));
            multi_workspace.register_sidebar(sidebar.clone(), cx);
            sidebar
        });
        cx.run_until_parked();
        sidebar.read_with(cx, |sidebar, cx| assert!(!sidebar.browser_tab_open(cx)));

        cx.update(|window, cx| {
            window.dispatch_action(Box::new(zode_actions::browser::ToggleBrowser), cx)
        });
        cx.run_until_parked();
        // A real draw with the tab up: reading the workspace from inside
        // `Sidebar::render` is the reentrancy trap that has crashed the rail before.
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        sidebar.read_with(cx, |sidebar, cx| assert!(sidebar.browser_tab_open(cx)));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let view = workspace.read_with(cx, |workspace, cx| {
            let views = workspace
                .items_of_type::<BrowserView>(cx)
                .collect::<Vec<_>>();
            assert_eq!(views.len(), 1);
            views[0].clone()
        });
        // A blank tab draws the new-tab page instead of the web view, so the tab
        // needs a page of its own before the sidebar can be shown not to cover it.
        view.update_in(cx, |view, window, cx| {
            view.navigate("https://example.com/".to_string(), window, cx)
        });
        cx.run_until_parked();
        multi_workspace.update(cx, |multi_workspace, cx| multi_workspace.open_sidebar(cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.shows_page()));
    }

    /// A tab showing a file of the project is that file, not the browser.
    #[gpui::test]
    async fn a_pdf_tab_does_not_light_the_browser_button(cx: &mut TestAppContext) {
        init_test(cx);
        // As in the app, where the browser is asked about a file before the
        // editor is.
        cx.update(workspace::register_project_item::<BrowserView>);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), serde_json::json!({ "doc.pdf": "" }))
            .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let sidebar = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(entity, window, cx));
            multi_workspace.register_sidebar(sidebar.clone(), cx);
            sidebar
        });
        cx.run_until_parked();
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let worktree_id = workspace.read_with(cx, |workspace, cx| {
            let worktree = workspace.project().read(cx).worktrees(cx).next();
            worktree.expect("a worktree").read(cx).id()
        });

        workspace
            .update_in(cx, |workspace, window, cx| {
                let path = (worktree_id, util::rel_path::rel_path("doc.pdf"));
                workspace.open_path(path, None, true, window, cx)
            })
            .await
            .expect("the file opens");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.items_of_type::<BrowserView>(cx).count(), 1);
        });
        sidebar.read_with(cx, |sidebar, cx| assert!(!sidebar.browser_tab_open(cx)));
    }
}
