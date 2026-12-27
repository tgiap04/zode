use crate::{
    BrowserView,
    browser_item::persistence::BrowserTabsDb,
    page_view::{
        DevToolsLevel, GlobalPageViewFactory, PageEvent,
        fake::{FakePageLog, FakePageViewFactory},
    },
};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::{cell::RefCell, rc::Rc, time::Duration};
use workspace::{InIdeBrowser, MultiWorkspace, Workspace, item::test::TestItem};
use zode_actions::browser::{OpenUrlInBrowser, ToggleBrowser};

pub(crate) fn init_test(cx: &mut TestAppContext, fail: bool) -> Rc<RefCell<FakePageLog>> {
    let log = Rc::new(RefCell::new(FakePageLog::default()));
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        cx.set_global(GlobalPageViewFactory(Rc::new(FakePageViewFactory {
            log: log.clone(),
            fail,
        })));
        crate::init_without_platform_factory(cx);
    });
    log
}

pub(crate) async fn test_workspace(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    (workspace, cx)
}

pub(crate) fn add_tab(
    workspace: &Entity<Workspace>,
    url: &str,
    cx: &mut VisualTestContext,
) -> Entity<BrowserView> {
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let view = cx.new(|cx| BrowserView::new(url.to_string(), 1.0, window, cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    });
    cx.run_until_parked();
    view
}

pub(crate) fn set_unload_minutes(cx: &mut VisualTestContext, minutes: u64) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .browser
                    .get_or_insert_default()
                    .unload_hidden_tabs_after_minutes = Some(minutes);
            });
        });
    });
}

#[gpui::test]
async fn toggling_opens_a_tab_whose_page_starts_when_shown(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;

    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleBrowser), cx));
    cx.run_until_parked();

    let tabs = workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<BrowserView>(cx).count()
    });
    assert_eq!(tabs, 1);
    assert_eq!(log.borrow().created, vec!["about:blank".to_string()]);
}

#[gpui::test]
async fn a_page_is_made_while_the_app_is_free_to_be_reentered(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;

    add_tab(&workspace, "https://shown.test", cx);

    let log = log.borrow();
    assert_eq!(log.created, vec!["https://shown.test".to_string()]);
    assert_eq!(
        log.app_free_at_creation,
        vec![true],
        "WebView2 pumps window messages while it starts; an update held across it panics the app"
    );
}

#[gpui::test]
async fn a_page_asked_for_twice_before_it_is_made_is_made_once_for_the_latest_address(
    cx: &mut TestAppContext,
) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://first.test", cx);
    view.update(cx, |view, cx| view.release_page(cx));

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://second.test".into(), window, cx);
        view.navigate("https://third.test".into(), window, cx);
    });
    cx.run_until_parked();

    assert_eq!(
        log.borrow().created,
        vec![
            "https://first.test".to_string(),
            "https://third.test".to_string()
        ]
    );
    assert!(view.read_with(cx, |view, _| view.has_live_page()));
}

#[gpui::test]
async fn toggling_twice_steps_back_without_closing(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let other = workspace.update_in(cx, |workspace, window, cx| {
        let other = cx.new(TestItem::new);
        workspace.add_item_to_active_pane(Box::new(other.clone()), None, true, window, cx);
        other
    });

    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleBrowser), cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleBrowser), cx));
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        let active = workspace.active_item(cx).expect("a tab is active");
        assert_eq!(active.item_id(), other.entity_id());
        assert_eq!(workspace.items_of_type::<BrowserView>(cx).count(), 1);
    });
}

#[gpui::test]
async fn a_tab_that_was_never_shown_starts_no_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;

    let hidden = workspace.update_in(cx, |workspace, window, cx| {
        let hidden = cx.new(|cx| BrowserView::new("https://hidden.test".into(), 1.0, window, cx));
        let shown = cx.new(|cx| BrowserView::new("https://shown.test".into(), 1.0, window, cx));
        workspace.add_item_to_active_pane(Box::new(hidden.clone()), None, false, window, cx);
        workspace.add_item_to_active_pane(Box::new(shown), None, true, window, cx);
        hidden
    });
    cx.run_until_parked();

    assert_eq!(log.borrow().created, vec!["https://shown.test".to_string()]);
    assert!(!hidden.read_with(cx, |view, _| view.has_live_page()));
}

#[gpui::test]
async fn a_hidden_page_is_released_after_the_configured_time(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 10);
    let first = add_tab(&workspace, "https://first.test", cx);
    add_tab(&workspace, "https://second.test", cx);

    cx.executor().advance_clock(Duration::from_secs(9 * 60));
    cx.run_until_parked();
    assert!(
        first.read_with(cx, |view, _| view.has_live_page()),
        "released too early"
    );

    cx.executor().advance_clock(Duration::from_secs(2 * 60));
    cx.run_until_parked();
    assert!(!first.read_with(cx, |view, _| view.has_live_page()));
    assert_eq!(log.borrow().dropped, 1);
}

#[gpui::test]
async fn zero_minutes_keeps_hidden_pages_alive(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 0);
    let first = add_tab(&workspace, "https://first.test", cx);
    add_tab(&workspace, "https://second.test", cx);

    cx.executor()
        .advance_clock(Duration::from_secs(24 * 60 * 60));
    cx.run_until_parked();
    assert!(first.read_with(cx, |view, _| view.has_live_page()));
    assert_eq!(log.borrow().dropped, 0);
}

#[gpui::test]
async fn showing_a_released_tab_reloads_its_url(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 1);
    let first = add_tab(&workspace, "https://first.test", cx);
    add_tab(&workspace, "https://second.test", cx);
    cx.executor().advance_clock(Duration::from_secs(2 * 60));
    cx.run_until_parked();
    assert!(!first.read_with(cx, |view, _| view.has_live_page()));

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&first, true, true, window, cx);
    });
    cx.run_until_parked();

    assert!(first.read_with(cx, |view, _| view.has_live_page()));
    assert_eq!(
        log.borrow().created,
        vec![
            "https://first.test".to_string(),
            "https://second.test".to_string(),
            "https://first.test".to_string(),
        ]
    );
}

#[gpui::test]
async fn showing_a_tab_again_cancels_its_release(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 10);
    let first = add_tab(&workspace, "https://first.test", cx);
    add_tab(&workspace, "https://second.test", cx);
    cx.executor().advance_clock(Duration::from_secs(5 * 60));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&first, true, true, window, cx);
    });
    cx.run_until_parked();

    cx.executor().advance_clock(Duration::from_secs(10 * 60));
    cx.run_until_parked();
    assert!(first.read_with(cx, |view, _| view.has_live_page()));
}

#[gpui::test]
async fn a_failed_webview_shows_an_error_and_sends_links_to_the_system(cx: &mut TestAppContext) {
    let _log = init_test(cx, true);
    let (workspace, cx) = test_workspace(cx).await;
    assert!(cx.update(|_, cx| cx.global::<InIdeBrowser>().available));

    let view = add_tab(&workspace, "https://example.test", cx);

    assert!(view.read_with(cx, |view, _| view.error.is_some()));
    assert!(!cx.update(|_, cx| cx.global::<InIdeBrowser>().available));

    // Once one opens after all, links come back.
    cx.update(|_, cx| {
        cx.set_global(crate::page_view::GlobalPageViewFactory(std::rc::Rc::new(
            crate::page_view::fake::FakePageViewFactory {
                log: std::rc::Rc::default(),
                fail: false,
            },
        )))
    });
    add_tab(&workspace, "https://second.test", cx);
    assert!(cx.update(|_, cx| cx.global::<InIdeBrowser>().available));
}

#[gpui::test]
async fn opening_a_url_adds_a_tab_for_it(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;

    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenUrlInBrowser {
                url: "http://localhost:3000".into(),
            }),
            cx,
        )
    });
    cx.run_until_parked();

    let urls: Vec<String> = workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<BrowserView>(cx)
            .map(|view| view.read(cx).url().to_string())
            .collect()
    });
    assert_eq!(urls, vec!["http://localhost:3000".to_string()]);
    assert_eq!(
        log.borrow().created,
        vec!["http://localhost:3000".to_string()]
    );
}

#[gpui::test]
async fn navigating_a_live_tab_loads_in_its_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://first.test", cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://second.test".into(), window, cx)
    });
    cx.run_until_parked();

    assert_eq!(log.borrow().created.len(), 1);
    assert_eq!(log.borrow().loaded, vec!["https://second.test".to_string()]);
    assert_eq!(
        view.read_with(cx, |view, _| view.url().to_string()),
        "https://second.test"
    );
}

#[gpui::test]
async fn a_blank_tab_puts_the_keyboard_in_the_address_bar(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let blank = add_tab(&workspace, "about:blank", cx);
    let page = add_tab(&workspace, "https://example.test", cx);

    blank.read_with(cx, |view, cx| {
        assert_eq!(view.focus_handle(cx), view.address_bar.focus_handle(cx));
    });
    page.read_with(cx, |view, cx| {
        assert_eq!(view.focus_handle(cx), view.page_focus);
    });
}

#[gpui::test]
async fn zoom_is_clamped_and_reaches_the_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);

    view.update(cx, |view, cx| view.change_zoom(10.0, cx));
    assert_eq!(log.borrow().zoom, Some(3.0));
    view.update(cx, |view, cx| view.change_zoom(0.01, cx));
    assert_eq!(log.borrow().zoom, Some(0.3));
}

#[gpui::test]
async fn tabs_round_trip_through_the_database(_cx: &mut TestAppContext) {
    // Opened first and under the same name: `browser_tabs` has a foreign key into
    // `workspaces`, and migrating sweeps orphans out of every such table.
    let workspaces =
        workspace::WorkspaceDb::open_test_db("tabs_round_trip_through_the_database").await;
    let db = BrowserTabsDb::open_test_db("tabs_round_trip_through_the_database").await;
    let workspace_id = workspaces.next_id().await.expect("workspace row inserts");

    assert_eq!(db.get_tab(1, workspace_id).expect("query runs"), None);
    db.save_tab(1, workspace_id, "http://localhost:3000/a".into(), 1.5, None)
        .await
        .expect("tab saves");
    db.save_tab(
        1,
        workspace_id,
        "http://localhost:3000/b".into(),
        1.0,
        Some("0123456789abcdef".into()),
    )
    .await
    .expect("tab saves again");

    assert_eq!(
        db.get_tab(1, workspace_id).expect("query runs"),
        Some((
            "http://localhost:3000/b".to_string(),
            1.0,
            Some("0123456789abcdef".to_string())
        ))
    );
}

#[gpui::test]
async fn a_mobile_preset_restarts_the_page_with_a_mobile_user_agent(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);

    view.update_in(cx, |view, window, cx| {
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::Iphone15,
            window,
            cx,
        )
    });
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(log.created.len(), 2, "the page is made again");
    assert_eq!(log.dropped, 1, "and the old one released");
    assert_eq!(log.user_agents[0], None);
    assert!(
        log.user_agents[1]
            .as_deref()
            .is_some_and(|agent| agent.contains("iPhone"))
    );
}

#[gpui::test]
async fn a_desktop_preset_resizes_the_page_without_restarting_it(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    let full = log.borrow().bounds.expect("the page was placed");

    view.update_in(cx, |view, window, cx| {
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::IphoneSe,
            window,
            cx,
        );
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::Responsive,
            window,
            cx,
        );
        view.set_viewport(crate::browser_viewport::ViewportPreset::Laptop, window, cx);
    });
    cx.run_until_parked();

    let log = log.borrow();
    let placed = log.bounds.expect("the page was placed");
    assert!(placed.size.width <= full.size.width && placed.size.height <= full.size.height);
    assert_eq!(
        placed.center(),
        full.center(),
        "the preview is centered in the pane"
    );
}

#[gpui::test]
async fn finding_sends_the_query_and_skips_an_empty_one(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);

    view.update_in(cx, |view, window, cx| view.open_find_bar(window, cx));
    view.update(cx, |view, cx| view.find(false, cx));
    let find_bar = view.read_with(cx, |view, _| {
        view.find_bar.clone().expect("the bar is open")
    });
    find_bar.update_in(cx, |editor, window, cx| {
        editor.set_text("needle", window, cx)
    });
    view.update(cx, |view, cx| {
        view.find(false, cx);
        view.find(true, cx);
    });

    assert_eq!(
        log.borrow().finds,
        vec![("needle".to_string(), false), ("needle".to_string(), true)]
    );
}

#[gpui::test]
async fn a_finished_download_keeps_the_path_chosen_at_its_start(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    let path = std::path::PathBuf::from("/downloads/report.pdf");

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(
            crate::page_view::PageEvent::DownloadStarted(path.clone()),
            window,
            cx,
        );
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.download.clone()),
        Some(crate::browser_view::DownloadStatus {
            path: Some(path.clone()),
            succeeded: None
        })
    );

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(
            crate::page_view::PageEvent::DownloadFinished {
                started_as: None,
                path: None,
                succeeded: true,
            },
            window,
            cx,
        );
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.download.clone()),
        Some(crate::browser_view::DownloadStatus {
            path: Some(path),
            succeeded: Some(true)
        })
    );
}

#[gpui::test]
async fn a_shown_tab_in_a_pane_displays_its_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;

    let view = add_tab(&workspace, "https://example.com", cx);

    assert!(view.read_with(cx, |view, _| view.shows_page()));
    assert_eq!(log.borrow().visible, Some(true));
}

#[gpui::test]
async fn devtools_kept_on_top_stay_so_once_their_window_opens(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);

    view.update(cx, |view, cx| view.toggle_devtools_on_top(cx));
    assert_eq!(log.borrow().devtools_levels, vec![DevToolsLevel::OnTop]);
    assert!(view.read_with(cx, |view, cx| view.devtools_on_top(cx)));

    // The tools' window appears a moment after it is asked for.
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let applied = log.borrow().devtools_levels.clone();
    assert_eq!(log.borrow().devtools_toggles, 1);
    assert!(
        applied.len() > 1,
        "applied again after opening: {applied:?}"
    );
    assert!(applied.iter().all(|level| *level == DevToolsLevel::OnTop));

    view.update(cx, |view, cx| view.toggle_devtools_on_top(cx));
    assert_eq!(
        log.borrow().devtools_levels.last(),
        Some(&DevToolsLevel::Normal)
    );
    assert!(!view.read_with(cx, |view, cx| view.devtools_on_top(cx)));

    // Opening the tools with the switch off raises nothing.
    let before = log.borrow().devtools_levels.len();
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(log.borrow().devtools_levels.len(), before);
}

#[gpui::test]
async fn devtools_opened_from_the_page_menu_are_undocked_until_found(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);
    log.borrow_mut().devtools_open = Some(false);

    // The person may take a while to choose "Inspect Element".
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::ContextMenuOpened, window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let while_closed = log.borrow().undocks;
    assert!(while_closed >= 15, "kept looking: {while_closed}");

    log.borrow_mut().devtools_open = Some(true);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let after_open = log.borrow().undocks;
    assert!(after_open > while_closed);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(log.borrow().undocks, after_open, "stopped once found open");
    // The on-top switch is off, so nothing was raised.
    assert!(log.borrow().devtools_levels.is_empty());
}

#[gpui::test]
async fn devtools_that_cannot_be_watched_are_not_looked_for(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);
    log.borrow_mut().devtools_open = None;

    // Where openness cannot be known and nothing is to be raised, there is
    // nothing to look for.
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(log.borrow().undocks, 1);
}

#[gpui::test]
async fn a_tab_opens_its_page_in_a_floating_window(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    let before = cx.update(|_window, cx| cx.windows().len());

    cx.dispatch_action(zode_actions::browser::OpenInFloatingWindow);
    cx.run_until_parked();

    let after = cx.update(|_window, cx| cx.windows().len());
    assert_eq!(after, before + 1, "exactly one window opens");
    assert_eq!(
        workspace.read_with(cx, |workspace, cx| workspace
            .items_of_type::<BrowserView>(cx)
            .count()),
        1,
        "the tab stays where it was"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let created = log.borrow().created.clone();
    assert!(
        created
            .iter()
            .filter(|url| *url == "https://example.com")
            .count()
            >= 2,
        "the new window shows the same page with a page of its own: {created:?}"
    );
}

#[gpui::test]
async fn a_floating_window_follows_new_window_links_itself(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    // A window with no workspace in it, as the floating window is.
    let (view, cx) = cx.add_window_view(|window, cx| {
        BrowserView::new("https://example.com".to_string(), 1.0, window, cx)
    });
    cx.run_until_parked();

    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(
            crate::page_view::PageEvent::NewWindowRequested("https://other.test/".to_string()),
            window,
            cx,
        )
    });
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.url().to_string()),
        "https://other.test/"
    );
}

fn send_event(view: &Entity<BrowserView>, event: PageEvent, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(event, window, cx)
    });
    cx.run_until_parked();
}

fn url_of(view: &Entity<BrowserView>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, _| view.url().to_string())
}

fn tab_count(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> usize {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<BrowserView>(cx).count()
    })
}

#[gpui::test]
async fn a_url_a_page_claims_is_never_taken_from_the_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://real.test/", cx);

    // The message carries nothing: the tab asks the webview where it is.
    log.borrow_mut().current_url = Some("https://moved.test/app".to_string());
    send_event(&view, PageEvent::UrlMayHaveChanged, cx);
    assert_eq!(url_of(&view, cx), "https://moved.test/app");

    // A webview that cannot say leaves the address alone.
    log.borrow_mut().current_url = None;
    send_event(&view, PageEvent::UrlMayHaveChanged, cx);
    assert_eq!(url_of(&view, cx), "https://moved.test/app");
}

#[gpui::test]
async fn addresses_other_than_the_web_are_not_shown_or_saved(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://real.test/", cx);
    let tab_changes = Rc::new(RefCell::new(0usize));
    let _subscription = cx.update(|_, cx| {
        let tab_changes = tab_changes.clone();
        cx.subscribe(
            &view,
            move |_, _: &crate::browser_view::BrowserViewEvent, _| {
                *tab_changes.borrow_mut() += 1;
            },
        )
    });

    for hostile in [
        "file:///Users/me/.ssh/id_rsa",
        "javascript:alert(1)",
        "data:text/html,spoof",
        "zode-internal://x",
    ] {
        send_event(&view, PageEvent::UrlChanged(hostile.to_string()), cx);
        log.borrow_mut().current_url = Some(hostile.to_string());
        send_event(&view, PageEvent::UrlMayHaveChanged, cx);
        assert_eq!(url_of(&view, cx), "https://real.test/", "{hostile}");
    }
    assert_eq!(*tab_changes.borrow(), 0, "nothing was saved");

    send_event(
        &view,
        PageEvent::UrlChanged("https://real.test/next".to_string()),
        cx,
    );
    assert_eq!(url_of(&view, cx), "https://real.test/next");
    assert_eq!(*tab_changes.borrow(), 1);
}

#[gpui::test]
async fn a_repeated_url_or_title_saves_nothing_more(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://real.test/", cx);
    let tab_changes = Rc::new(RefCell::new(0usize));
    let _subscription = cx.update(|_, cx| {
        let tab_changes = tab_changes.clone();
        cx.subscribe(
            &view,
            move |_, _: &crate::browser_view::BrowserViewEvent, _| {
                *tab_changes.borrow_mut() += 1;
            },
        )
    });

    for _ in 0..5 {
        send_event(
            &view,
            PageEvent::UrlChanged("https://real.test/".to_string()),
            cx,
        );
        send_event(&view, PageEvent::TitleChanged("Real".to_string()), cx);
    }
    assert_eq!(*tab_changes.borrow(), 1, "only the first title is news");
}

#[gpui::test]
async fn a_window_request_for_a_non_web_address_is_dropped(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://real.test/", cx);

    for hostile in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,x",
    ] {
        send_event(
            &view,
            PageEvent::NewWindowRequested(hostile.to_string()),
            cx,
        );
    }
    assert_eq!(tab_count(&workspace, cx), 1);
    assert_eq!(url_of(&view, cx), "https://real.test/");
    assert!(log.borrow().loaded.is_empty());

    // The same request, as the action any caller can dispatch.
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenUrlInBrowser {
                url: "file:///etc/passwd".into(),
            }),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(tab_count(&workspace, cx), 1);
}

#[gpui::test]
async fn a_floating_window_ignores_requests_for_non_web_addresses(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (view, cx) = cx.add_window_view(|window, cx| {
        BrowserView::new("https://example.com".to_string(), 1.0, window, cx)
    });
    cx.run_until_parked();

    send_event(
        &view,
        PageEvent::NewWindowRequested("file:///etc/hosts".into()),
        cx,
    );

    assert_eq!(url_of(&view, cx), "https://example.com");
}

#[gpui::test]
async fn a_tab_in_a_workspace_opens_a_new_tab_even_when_focus_is_elsewhere(
    cx: &mut TestAppContext,
) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://real.test/", cx);
    // Nothing focused, and nothing can be: the action cannot be found along a
    // focus path, as when the view sits in a part of the window outside the
    // workspace's own elements.
    cx.update(|window, _| window.disable_focus());
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| window.is_action_available(
        &OpenUrlInBrowser {
            url: "https://other.test/".into()
        },
        cx
    )));

    send_event(
        &view,
        PageEvent::NewWindowRequested("https://other.test/".to_string()),
        cx,
    );

    assert_eq!(tab_count(&workspace, cx), 2, "a tab opened");
    assert_eq!(url_of(&view, cx), "https://real.test/", "this one stayed");
}

#[gpui::test]
async fn a_hidden_page_is_kept_while_it_downloads_and_released_after(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 1);
    let first = add_tab(&workspace, "https://first.test", cx);
    send_event(
        &first,
        PageEvent::DownloadStarted("/downloads/big.iso".into()),
        cx,
    );
    // The tab shows only this one, and still has the other to wait for.
    send_event(
        &first,
        PageEvent::DownloadStarted("/downloads/small.txt".into()),
        cx,
    );
    for _ in 0..2 {
        // Told twice, as for one that was paused on the way.
        send_event(
            &first,
            PageEvent::DownloadFinished {
                started_as: None,
                path: Some("/downloads/small.txt".into()),
                succeeded: true,
            },
            cx,
        );
    }
    add_tab(&workspace, "https://second.test", cx);

    cx.executor().advance_clock(Duration::from_secs(5 * 60));
    cx.run_until_parked();
    assert!(
        first.read_with(cx, |view, _| view.has_live_page()),
        "released mid-download"
    );
    assert_eq!(log.borrow().dropped, 0);

    send_event(
        &first,
        PageEvent::DownloadFinished {
            started_as: None,
            path: None,
            succeeded: true,
        },
        cx,
    );
    cx.executor().advance_clock(Duration::from_secs(2 * 60));
    cx.run_until_parked();
    assert!(!first.read_with(cx, |view, _| view.has_live_page()));
}

/// A name taken while the file came in has it kept under another.
#[gpui::test]
async fn a_download_kept_under_another_name_is_over_all_the_same(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, 1);
    let first = add_tab(&workspace, "https://first.test", cx);
    for name in ["/downloads/a.zip", "/downloads/b.zip"] {
        send_event(&first, PageEvent::DownloadStarted(name.into()), cx);
    }
    send_event(
        &first,
        PageEvent::DownloadFinished {
            started_as: Some("/downloads/a.zip".into()),
            path: Some("/downloads/a (1).zip".into()),
            succeeded: true,
        },
        cx,
    );
    assert_eq!(
        first.read_with(cx, |view, _| view.download.clone()),
        Some(crate::browser_view::DownloadStatus {
            path: Some("/downloads/a (1).zip".into()),
            succeeded: Some(true)
        }),
        "shown where it is"
    );
    send_event(
        &first,
        PageEvent::DownloadFinished {
            started_as: Some("/downloads/b.zip".into()),
            path: Some("/downloads/b.zip".into()),
            succeeded: false,
        },
        cx,
    );
    add_tab(&workspace, "https://second.test", cx);

    cx.executor().advance_clock(Duration::from_secs(5 * 60));
    cx.run_until_parked();
    assert!(
        !first.read_with(cx, |view, _| view.has_live_page()),
        "kept for a download that is over"
    );
}

/// A page that closed itself and only saves its files goes nowhere.
#[gpui::test]
async fn an_address_for_a_page_that_goes_nowhere_is_not_taken_for_the_tabs(
    cx: &mut TestAppContext,
) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);
    log.borrow_mut().closing = true;
    let loaded = log.borrow().loaded.len();

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://b.test".into(), window, cx)
    });
    cx.run_until_parked();

    assert_eq!(url_of(&view, cx), "https://a.test");
    let shown = view.read_with(cx, |view, cx| view.address_bar.read(cx).text(cx));
    assert_eq!(shown, "https://a.test");
    assert_eq!(
        log.borrow().loaded.len(),
        loaded + 1,
        "the page is asked, and says why it cannot"
    );
}

#[gpui::test]
async fn replacing_a_page_mid_download_clears_the_download_bar(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    send_event(&view, PageEvent::DownloadStarted("/dl/a.zip".into()), cx);

    view.update_in(cx, |view, window, cx| {
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::Iphone15,
            window,
            cx,
        )
    });

    assert_eq!(view.read_with(cx, |view, _| view.download.clone()), None);
}

#[gpui::test]
async fn a_huge_unload_time_does_not_overflow(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_unload_minutes(cx, u64::MAX);
    add_tab(&workspace, "https://first.test", cx);
    add_tab(&workspace, "https://second.test", cx);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
}

#[gpui::test]
async fn a_zoom_change_is_saved_with_the_tab(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    let tab_changes = Rc::new(RefCell::new(0usize));
    let _subscription = cx.update(|_, cx| {
        let tab_changes = tab_changes.clone();
        cx.subscribe(
            &view,
            move |_, _: &crate::browser_view::BrowserViewEvent, _| {
                *tab_changes.borrow_mut() += 1;
            },
        )
    });

    view.update(cx, |view, cx| view.zoom_in(cx));
    assert_eq!(*tab_changes.borrow(), 1);
    view.update(cx, |view, cx| view.change_zoom(3.0, cx));
    view.update(cx, |view, cx| view.change_zoom(3.0, cx));
    assert_eq!(*tab_changes.borrow(), 2, "an unchanged zoom saves nothing");
}

#[gpui::test]
async fn a_page_cannot_keep_restarting_the_devtools_watch(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);
    log.borrow_mut().devtools_open = Some(false);

    // A hostile page posts the menu message over and over.
    for _ in 0..40 {
        send_event(&view, PageEvent::ContextMenuOpened, cx);
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
    }

    // One watch of 60 checks covers 40 ticks; restarting it each time would
    // never let it end, so after its 60 checks no more are made.
    cx.executor().advance_clock(Duration::from_secs(30));
    cx.run_until_parked();
    let undocks = log.borrow().undocks;
    assert!(undocks <= 60, "one watch, not many: {undocks}");
    cx.executor().advance_clock(Duration::from_secs(30));
    cx.run_until_parked();
    assert_eq!(log.borrow().undocks, undocks, "the watch ended");

    // Once it has ended, a real menu starts a new one.
    send_event(&view, PageEvent::ContextMenuOpened, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(log.borrow().undocks > undocks);
}

#[gpui::test]
async fn a_floating_browsers_devtools_are_raised_above_it(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut view = BrowserView::new("https://example.com".to_string(), 1.0, window, cx);
        view.in_floating_window = true;
        view
    });
    cx.run_until_parked();
    log.borrow_mut().devtools_open = Some(true);

    // Even with the on-top switch off, the tools would open out of sight.
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();

    let levels = log.borrow().devtools_levels.clone();
    assert!(!levels.is_empty());
    assert!(
        levels
            .iter()
            .all(|level| *level == DevToolsLevel::AboveFloatingWindow),
        "{levels:?}"
    );
}

#[gpui::test]
async fn browser_settings_default_to_forwarding_remote_localhost(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (_workspace, cx) = test_workspace(cx).await;

    assert!(cx.update(|_, cx| { crate::BrowserSettings::get_global(cx).forward_remote_localhost }));
    assert!(cx.update(|_, cx| cx.global::<InIdeBrowser>().forward_remote_localhost));

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .browser
                    .get_or_insert_default()
                    .forward_remote_localhost = Some(false);
            });
        });
    });
    assert!(!cx.update(|_, cx| cx.global::<InIdeBrowser>().forward_remote_localhost));
}

#[gpui::test]
async fn agent_links_open_in_the_ide_until_the_setting_turns_it_off(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (_workspace, cx) = test_workspace(cx).await;

    assert!(cx.update(|_, cx| cx.global::<InIdeBrowser>().agent_urls_open_in_ide));

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .browser
                    .get_or_insert_default()
                    .agent_urls_open_in_ide = Some(false);
            });
        });
    });
    assert!(!cx.update(|_, cx| cx.global::<InIdeBrowser>().agent_urls_open_in_ide));
}

fn set_ui_font_size(cx: &mut VisualTestContext, size: f32) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.theme.ui_font_size = Some(settings::FontSize(size));
            });
        });
    });
}

#[gpui::test]
async fn the_toolbar_is_44_high_with_a_30_high_address_field(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_ui_font_size(cx, 16.);
    add_tab(&workspace, "about:blank", cx);

    let toolbar = cx
        .debug_bounds("browser-toolbar")
        .expect("the browser draws its toolbar");
    let address = cx
        .debug_bounds("browser-address")
        .expect("and its address field");
    assert_eq!(toolbar.size.height, gpui::px(44.));
    assert_eq!(address.size.height, gpui::px(30.));
}

#[gpui::test]
async fn the_address_field_grows_with_the_ui_font_size(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    set_ui_font_size(cx, 20.);
    add_tab(&workspace, "about:blank", cx);

    let address = cx
        .debug_bounds("browser-address")
        .expect("the browser draws its address field");
    assert_eq!(
        address.size.height,
        gpui::px(37.5),
        "30px at the design's 16px UI font, in rems"
    );
}

#[gpui::test]
async fn a_new_tab_shows_a_44_pixel_icon_tile(cx: &mut TestAppContext) {
    let _log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "about:blank", cx);

    let tile = cx
        .debug_bounds("browser-new-tab-tile")
        .expect("a blank tab draws the new-tab page");
    assert_eq!(tile.size, gpui::size(gpui::px(44.), gpui::px(44.)));
}

#[gpui::test]
async fn a_blank_tab_hides_its_web_view_until_it_has_an_address(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "about:blank", cx);

    assert!(!view.read_with(cx, |view, _| view.shows_page()));
    assert_eq!(log.borrow().visible, Some(false));

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://example.com".into(), window, cx)
    });
    cx.run_until_parked();

    assert!(view.read_with(cx, |view, _| view.shows_page()));
    assert_eq!(log.borrow().visible, Some(true));
}

#[gpui::test]
async fn a_page_rebuilt_for_another_user_agent_on_a_blank_tab_stays_hidden(
    cx: &mut TestAppContext,
) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "about:blank", cx);
    assert_eq!(log.borrow().visible, Some(false));
    // The log keeps the last answer of any page, so the old page's would stand in
    // for the new one's.
    log.borrow_mut().visible = None;

    view.update_in(cx, |view, window, cx| {
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::Iphone15,
            window,
            cx,
        )
    });
    cx.run_until_parked();

    assert_eq!(log.borrow().created.len(), 2, "the page was made again");
    assert_eq!(
        log.borrow().visible,
        Some(false),
        "a blank tab's new web view must not sit in front of the new-tab page"
    );
}

#[gpui::test]
async fn a_page_made_by_navigating_to_a_blank_address_starts_hidden(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    view.update(cx, |view, cx| view.release_page(cx));
    assert!(!view.read_with(cx, |view, _| view.has_live_page()));
    log.borrow_mut().visible = None;

    view.update_in(cx, |view, window, cx| {
        view.navigate("about:blank".into(), window, cx)
    });
    cx.run_until_parked();

    assert_eq!(log.borrow().created.len(), 2, "navigating made a page");
    assert_eq!(log.borrow().visible, Some(false));
}

/// WebView2 runs its message loop while it loads an address, takes or gives up
/// focus, and closes; a page call made inside an update panics the app the
/// moment that loop calls back into GPUI.
#[gpui::test]
async fn a_page_is_focused_loaded_and_closed_while_the_app_is_free(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://first.test", cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://second.test".into(), window, cx)
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| view.release_page(cx));
    cx.run_until_parked();

    let log = log.borrow();
    assert!(
        !log.app_free_at_focus.is_empty(),
        "the shown tab's page was never focused"
    );
    assert!(
        log.app_free_at_focus.iter().all(|free| *free),
        "focus moved inside an update: {:?}",
        log.app_free_at_focus
    );
    assert_eq!(log.loaded, vec!["https://second.test".to_string()]);
    assert_eq!(log.app_free_at_load, vec![true], "loaded inside an update");
    assert_eq!(log.app_free_at_drop, vec![true], "closed inside an update");
}

/// The address can change while the page is being made, from a task the
/// start-up's message loop runs. The page is then sent to the new address,
/// outside any update.
#[gpui::test]
async fn an_address_changed_while_the_page_was_made_is_loaded_while_the_app_is_free(
    cx: &mut TestAppContext,
) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://first.test", cx);
    view.update(cx, |view, cx| view.release_page(cx));
    cx.run_until_parked();
    log.borrow_mut().run_tasks_while_creating = true;

    view.update_in(cx, |view, window, cx| {
        view.navigate("https://second.test".into(), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |view, window, cx| {
                view.navigate("https://third.test".into(), window, cx)
            })
            .ok();
        })
        .detach();
    });
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(
        log.created,
        vec![
            "https://first.test".to_string(),
            "https://second.test".to_string()
        ]
    );
    assert_eq!(log.loaded, vec!["https://third.test".to_string()]);
    assert_eq!(log.app_free_at_load, vec![true], "loaded inside an update");
}

#[gpui::test]
async fn closing_a_browser_window_closes_its_page_while_the_app_is_free(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    // The page's own window goes with it, so the page asks one that stays
    // whether the app could be updated.
    let bystander = cx
        .add_empty_window()
        .update(|window, _| window.window_handle());
    let (view, cx) = cx.add_window_view(|window, cx| {
        BrowserView::new("https://example.test".to_string(), 1.0, window, cx)
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.has_live_page()));
    log.borrow_mut().probe_window = Some(bystander);

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(log.dropped, 1, "the closed window's page is still open");
    assert_eq!(log.app_free_at_drop, vec![true], "closed inside an update");
}

/// Two tabs shown in the same frame both want a page. WebView2's start-up runs
/// a message loop, which runs the other tab's task; one start-up must not begin
/// inside the other's.
#[gpui::test]
async fn two_tabs_shown_together_make_their_pages_one_after_the_other(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    log.borrow_mut().run_tasks_while_creating = true;

    let (first, second) = workspace.update_in(cx, |workspace, window, cx| {
        let first = cx.new(|cx| BrowserView::new("https://first.test".into(), 1.0, window, cx));
        workspace.add_item_to_active_pane(Box::new(first.clone()), None, true, window, cx);
        let second = cx.new(|cx| BrowserView::new("https://second.test".into(), 1.0, window, cx));
        workspace.split_item(
            workspace::SplitDirection::Right,
            Box::new(second.clone()),
            window,
            cx,
        );
        (first, second)
    });
    cx.run_until_parked();

    let mut created = log.borrow().created.clone();
    created.sort();
    assert_eq!(
        created,
        vec![
            "https://first.test".to_string(),
            "https://second.test".to_string()
        ]
    );
    assert_eq!(
        log.borrow().nested_creations,
        0,
        "a page was started inside another page's start-up"
    );
    assert!(first.read_with(cx, |view, _| view.has_live_page()));
    assert!(second.read_with(cx, |view, _| view.has_live_page()));
}

/// A closed tab's view, and the webview its page holds, must go with the tab.
#[gpui::test]
async fn closing_a_browser_tab_releases_its_view_and_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://closed.test", cx);
    send_event(&view, PageEvent::TitleChanged("Closed".into()), cx);
    view.update(cx, |view, cx| view.change_zoom(1.5, cx));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.has_live_page()));
    let weak_view = view.downgrade();
    let item_id = view.entity_id();
    drop(view);

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.active_pane().update(cx, |pane, cx| {
            pane.remove_item(item_id, false, false, window, cx)
        })
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(workspace::SERIALIZATION_THROTTLE_TIME * 2);
    cx.run_until_parked();

    weak_view.assert_released();
    let log = log.borrow();
    assert_eq!(log.dropped, 1, "the closed tab's page is still open");
    assert_eq!(log.app_free_at_drop, vec![true], "closed inside an update");
}

/// Hiding a focused WebView2 window hands focus to the editor's window, and
/// opening or closing its tools runs its message loop; either one, made inside
/// an update, calls back into an app that cannot answer.
#[gpui::test]
async fn a_page_is_shown_hidden_and_inspected_while_the_app_is_free(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://shown.test", cx);

    view.update_in(cx, |view, window, cx| {
        view.navigate("about:blank".into(), window, cx)
    });
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        view.navigate("https://shown-again.test".into(), window, cx)
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.run_until_parked();
    view.update(cx, |view, cx| view.toggle_devtools(cx));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(log.visible, Some(true));
    assert!(
        log.app_free_at_visibility.len() >= 3,
        "shown, hidden and shown again: {:?}",
        log.app_free_at_visibility
    );
    assert!(
        log.app_free_at_visibility.iter().all(|free| *free),
        "shown or hidden inside an update: {:?}",
        log.app_free_at_visibility
    );
    assert_eq!(
        log.app_free_at_devtools,
        vec![true, true],
        "the tools were opened or closed inside an update"
    );
}

#[gpui::test]
async fn a_page_stays_on_screen_when_its_pane_is_zoomed(cx: &mut TestAppContext) {
    init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.com", cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |view, _| view.shows_page()),
        "the page shows before the pane is zoomed"
    );

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.active_pane().update(cx, |pane, cx| {
            pane.toggle_zoom(&workspace::ToggleZoom, window, cx)
        })
    });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert!(
        workspace.read_with(cx, |workspace, _| workspace.zoomed_item().is_some()),
        "the pane is zoomed"
    );
    assert!(
        view.read_with(cx, |view, _| view.shows_page()),
        "nothing should cover the page of a zoomed pane"
    );
}

/// A modal: its backdrop covers the whole window and blocks the mouse, as the
/// command palette's does, so the page under it is covered.
struct CoveringModal(gpui::FocusHandle);

impl gpui::EventEmitter<gpui::DismissEvent> for CoveringModal {}

impl gpui::Focusable for CoveringModal {
    fn focus_handle(&self, _cx: &gpui::App) -> gpui::FocusHandle {
        self.0.clone()
    }
}

impl workspace::ModalView for CoveringModal {}

impl gpui::Render for CoveringModal {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::InteractiveElement as _;
        gpui::div().track_focus(&self.0)
    }
}

fn cover_page(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| CoveringModal(cx.focus_handle()))
    });
    cx.run_until_parked();
}

fn uncover_page(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| workspace.hide_modal(window, cx));
    cx.run_until_parked();
}

fn painted_holes(cx: &mut VisualTestContext) -> Vec<gpui::Bounds<gpui::Pixels>> {
    cx.update(|window, _| window.native_view_holes())
}

#[gpui::test]
async fn a_covered_page_stays_on_screen_and_stops_taking_the_mouse(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    assert_eq!(log.borrow().visible, Some(true));
    assert_eq!(log.borrow().inputs, [true]);

    cover_page(&workspace, cx);
    assert_eq!(
        log.borrow().hides,
        0,
        "the page stays beneath what covers it"
    );
    assert_eq!(log.borrow().visible, Some(true));
    assert_eq!(
        log.borrow().inputs,
        [true, false],
        "clicks over a covered page belong to what covers it"
    );
    assert!(view.read_with(cx, |view, _| view.shows_page()));
    assert!(
        cx.debug_bounds("browser-page-placeholder").is_none(),
        "nothing is drawn in the page's place"
    );

    // The page is laid out again on every frame of a resize.
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(700.)));
    cx.run_until_parked();
    assert_eq!(log.borrow().inputs, [true, false]);

    uncover_page(&workspace, cx);
    assert_eq!(
        log.borrow().inputs,
        [true, false, true],
        "told once of each change, however many frames it lasts"
    );
    assert_eq!(log.borrow().hides, 0);
}

#[gpui::test]
async fn a_page_made_again_is_told_it_takes_input(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    view.update(cx, |view, cx| view.release_page(cx));
    view.update_in(cx, |view, window, cx| {
        view.navigate("https://example.test/again".into(), window, cx)
    });
    cx.run_until_parked();

    assert_eq!(log.borrow().created.len(), 2);
    assert_eq!(
        log.borrow().inputs,
        [true, true],
        "the new page knows nothing of what the old one was told"
    );
}

#[gpui::test]
async fn page_calls_for_covering_run_outside_any_update(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "https://example.test", cx);
    cover_page(&workspace, cx);
    uncover_page(&workspace, cx);

    let log = log.borrow();
    assert_eq!(log.app_free_at_input.len(), 3);
    assert!(log.app_free_at_input.iter().all(|free| *free));
}

#[gpui::test]
async fn the_window_lets_the_page_show_through_where_it_is(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    let page = log.borrow().bounds.expect("the page was placed");
    assert_eq!(painted_holes(cx), vec![page]);

    cover_page(&workspace, cx);
    assert_eq!(
        painted_holes(cx),
        vec![page],
        "a covered page still shows through, beneath what covers it"
    );
    uncover_page(&workspace, cx);

    view.update_in(cx, |view, window, cx| {
        view.set_viewport(
            crate::browser_viewport::ViewportPreset::Iphone15,
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let device = log.borrow().bounds.expect("the new page was placed");
    assert!(device.size.width < page.size.width);
    assert_eq!(
        painted_holes(cx),
        vec![device],
        "only where a device-sized page is, not the whole page area"
    );

    view.update(cx, |view, cx| view.rotate_viewport(cx));
    cx.run_until_parked();
    let rotated = log.borrow().bounds.expect("the page was moved");
    assert_ne!(rotated, device);
    assert_eq!(
        painted_holes(cx),
        vec![rotated],
        "the hole follows the page where it moved"
    );
}

#[gpui::test]
async fn a_page_that_is_not_shown_leaves_no_hole(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "about:blank", cx);
    assert_eq!(log.borrow().visible, Some(false));
    assert!(
        painted_holes(cx).is_empty(),
        "the new-tab page is drawn where a blank tab's page would be"
    );

    let view = add_tab(&workspace, "https://example.test", cx);
    assert_eq!(painted_holes(cx).len(), 1);
    view.update(cx, |view, cx| view.release_page(cx));
    cx.run_until_parked();
    assert!(
        painted_holes(cx).is_empty(),
        "a released page's place shows its placeholder"
    );
}

/// A terminal's quick command that is a prompt for an agent is handled here:
/// the terminal cannot reach agents itself. With none running, it says so.
#[gpui::test]
async fn a_quick_prompt_with_no_agent_to_take_it_says_so(cx: &mut TestAppContext) {
    init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "about:blank", cx);

    cx.dispatch_action(terminal_view::SendQuickPromptToAgent {
        prompt: "Review the diff".to_string(),
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.notification_ids().len(), 1);
    });
}
