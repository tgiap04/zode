use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use settings::SettingsStore;

use crate::browser_view_tests::{add_tab, init_test, test_workspace};
use crate::devtools::devtools_protocol::{ConsoleLevel, DevtoolsBatch, DevtoolsEntry};
use crate::page_view::PageEvent;

fn error_batch(text: &str) -> PageEvent {
    PageEvent::Devtools(DevtoolsBatch {
        dropped: 2,
        document: None,
        entries: vec![DevtoolsEntry::Console {
            level: ConsoleLevel::Error,
            text: text.into(),
            stack: None,
            source: None,
            time: 1.,
        }],
    })
}

fn post(
    log: &std::rc::Rc<std::cell::RefCell<crate::page_view::fake::FakePageLog>>,
    event: PageEvent,
    cx: &mut VisualTestContext,
) {
    let events = log.borrow().events.clone().expect("a page was made");
    events.send(event);
    cx.run_until_parked();
}

#[gpui::test]
async fn a_batch_from_the_page_reaches_the_tabs_store(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    assert_eq!(log.borrow().devtools_captures, vec![true]);

    post(&log, error_batch("boom"), cx);

    view.read_with(cx, |view, cx| {
        let store = view.devtools.read(cx);
        assert_eq!(store.console().len(), 1);
        assert_eq!(store.error_count(), 1);
        assert_eq!(store.dropped(), 2);
    });
}

#[gpui::test]
async fn a_new_document_starts_the_log_over_unless_preserved(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://example.test", cx);
    post(&log, error_batch("first page"), cx);

    view.update(cx, |view, cx| {
        view.devtools
            .update(cx, |store, _| store.preserve_log = true)
    });
    post(&log, PageEvent::LoadStarted, cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view.devtools.read(cx).console().len()),
        1
    );

    view.update(cx, |view, cx| {
        view.devtools
            .update(cx, |store, _| store.preserve_log = false)
    });
    post(&log, PageEvent::LoadStarted, cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view.devtools.read(cx).console().len()),
        0
    );
}

#[gpui::test]
async fn turning_capture_off_leaves_new_pages_without_the_script(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.browser.get_or_insert_default().devtools_capture = Some(false);
            });
        });
    });
    add_tab(&workspace, "https://example.test", cx);
    assert_eq!(log.borrow().devtools_captures, vec![false]);
}

mod panels {
    use super::*;
    use crate::devtools::console_panel::ConsolePanel;
    use crate::devtools::devtools_panels::PanelKind;
    use crate::devtools::devtools_protocol::RequestKind;
    use crate::devtools::network_panel::{Body, DetailTab, KindFilter, NetworkPanel};
    use crate::devtools::performance_panel::PerformancePanel;
    use crate::devtools::storage_panel::{Entries, StorageArea, StoragePanel};
    use crate::page_view::PageCookie;
    use gpui::{Modifiers, MouseButton, Pixels, point, px};
    use zode_actions::browser::ToggleConsole;

    fn request_batch(id: u64, has_body: bool) -> PageEvent {
        PageEvent::Devtools(DevtoolsBatch {
            dropped: 0,
            document: None,
            entries: vec![
                DevtoolsEntry::RequestStart {
                    id,
                    method: "GET".into(),
                    url: format!("https://example.test/api/{id}"),
                    request_kind: RequestKind::Fetch,
                    headers: Vec::new(),
                    time: 1.,
                },
                DevtoolsEntry::RequestEnd {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: Vec::new(),
                    size: Some(9),
                    time: 5.,
                    error: None,
                    has_body,
                    frames: None,
                },
            ],
        })
    }

    #[gpui::test]
    async fn a_panel_opens_inside_the_page_area_and_closes_again(cx: &mut TestAppContext) {
        let _log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);

        view.update_in(cx, |view, window, cx| {
            window.focus(&view.page_focus, cx);
        });
        cx.update(|window, cx| window.dispatch_action(Box::new(ToggleConsole), cx));
        cx.run_until_parked();
        let page = cx.debug_bounds("browser-page-area").expect("the page area");
        let panel = cx
            .debug_bounds("browser-devtools-panel-Console")
            .expect("the console opens");
        assert!(
            page.contains(&panel.origin) && page.contains(&panel.bottom_right()),
            "{panel:?} inside {page:?}"
        );

        cx.update(|window, cx| window.dispatch_action(Box::new(ToggleConsole), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("browser-devtools-panel-Console").is_none());
        view.read_with(cx, |view, _| {
            assert!(
                view.devtools_panel_views.is_empty(),
                "a closed panel is dropped"
            )
        });
    }

    #[gpui::test]
    async fn dragging_the_header_moves_the_panel(cx: &mut TestAppContext) {
        let _log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        view.update_in(cx, |view, window, cx| {
            view.toggle_devtools_panel(PanelKind::Console, window, cx)
        });
        cx.run_until_parked();
        let before = cx
            .debug_bounds("browser-devtools-panel-Console")
            .expect("open");
        let header = cx
            .debug_bounds("browser-devtools-header-Console")
            .expect("header");

        let grab = header.origin + point(px(40.), px(10.));
        cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            grab - point(px(60.), px(30.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            grab - point(px(100.), px(50.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_up(
            grab - point(px(100.), px(50.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();

        let after = cx
            .debug_bounds("browser-devtools-panel-Console")
            .expect("still open");
        assert_eq!(after.origin, before.origin - point(px(100.), px(50.)));
        assert_eq!(after.size, before.size);
    }

    #[gpui::test]
    async fn the_console_button_counts_errors(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        add_tab(&workspace, "https://example.test", cx);
        assert!(cx.debug_bounds("browser-console-badge").is_none());

        post(&log, error_batch("boom"), cx);
        assert!(cx.debug_bounds("browser-console-badge").is_some());
    }

    #[gpui::test]
    async fn a_requests_body_is_asked_of_the_page_only_when_shown(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(&log, request_batch(7, true), cx);
        view.update_in(cx, |view, window, cx| {
            view.toggle_devtools_panel(PanelKind::Network, window, cx)
        });
        cx.run_until_parked();
        assert!(
            log.borrow().scripts.is_empty(),
            "nothing asked before a request is shown"
        );

        let panel = view.read_with(cx, |view, _| {
            view.devtools_panel_views[&PanelKind::Network]
                .clone()
                .downcast::<NetworkPanel>()
                .expect("a network panel")
        });
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("{\"ok\":true}").expect("json"));
        panel.update(cx, |panel, cx| panel.select(Some(7), cx));
        cx.run_until_parked();

        assert_eq!(log.borrow().scripts.len(), 1);
        assert!(log.borrow().scripts[0].contains("body(7)"));
        assert!(
            log.borrow().scripts[0].contains("typeof result === 'string' ? result : null"),
            "only a string or null may leave the page: WebKit aborts on a NaN"
        );
        panel.read_with(cx, |panel, cx| {
            assert_eq!(
                panel.body(cx),
                Some(&Body::Text {
                    raw: "{\"ok\":true}".into(),
                    pretty: Some("{\n  \"ok\": true\n}".into()),
                })
            )
        });

        log.borrow_mut().script_replies.push_back("null".into());
        post(&log, request_batch(8, true), cx);
        panel.update(cx, |panel, cx| panel.select(Some(8), cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.body(cx), Some(&Body::Gone))
        });
    }

    #[gpui::test]
    async fn dragging_the_edge_above_a_request_sizes_its_detail(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(&log, request_batch(1, false), cx);
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);
        network.update(cx, |network, cx| network.select(Some(1), cx));
        cx.run_until_parked();
        let before = cx
            .debug_bounds("browser-network-detail-pane")
            .expect("a detail");

        let drag = |from: gpui::Point<Pixels>, by: Pixels, cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(
                from + point(px(0.), by / 2.),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_move(
                from + point(px(0.), by),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_up(
                from + point(px(0.), by),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.run_until_parked();
        };
        let edge = before.origin + point(px(60.), px(1.));
        drag(edge, px(40.), cx);
        let lower = cx
            .debug_bounds("browser-network-detail-pane")
            .expect("a detail");
        assert_eq!(lower.size.height, before.size.height - px(40.));
        assert_eq!(
            lower.bottom(),
            before.bottom(),
            "the list gives way, not the panel"
        );

        drag(lower.origin + point(px(60.), px(1.)), px(2000.), cx);
        let smallest = cx
            .debug_bounds("browser-network-detail-pane")
            .expect("a detail");
        assert_eq!(smallest.size.height, px(80.), "never dragged out of sight");
    }

    fn loaded_request_batch(id: u64, url: &str, kind: RequestKind, method: &str) -> PageEvent {
        PageEvent::Devtools(DevtoolsBatch {
            dropped: 0,
            document: None,
            entries: vec![
                DevtoolsEntry::RequestStart {
                    id,
                    method: method.into(),
                    url: url.into(),
                    request_kind: kind,
                    headers: Vec::new(),
                    time: 1.,
                },
                DevtoolsEntry::RequestEnd {
                    id,
                    status: 200,
                    status_text: "OK".into(),
                    headers: Vec::new(),
                    size: None,
                    time: 5.,
                    error: None,
                    has_body: false,
                    frames: None,
                },
            ],
        })
    }

    #[gpui::test]
    async fn a_body_the_page_did_not_keep_is_loaded_again_with_its_cookies(
        cx: &mut TestAppContext,
    ) {
        use gpui::http_client::{AsyncBody, FakeHttpClient, Response};
        use std::sync::{Arc, Mutex};

        let log = init_test(cx, false);
        let sent: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
        cx.update(|cx| {
            cx.set_http_client(FakeHttpClient::create({
                let sent = sent.clone();
                move |request| {
                    let sent = sent.clone();
                    async move {
                        let url = request.uri().to_string();
                        let cookie = request
                            .headers()
                            .get("cookie")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string);
                        sent.lock().expect("lock").push((url.clone(), cookie));
                        let (content_type, body): (&str, Vec<u8>) = if url.ends_with(".png") {
                            ("image/png", vec![137, 80, 78, 71])
                        } else {
                            (
                                "application/json; charset=utf-8",
                                br#"{"b":1,"a":[2]}"#.to_vec(),
                            )
                        };
                        Ok(Response::builder()
                            .status(200)
                            .header("content-type", content_type)
                            .body(AsyncBody::from(body))?)
                    }
                }
            }))
        });
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut().cookies.push(PageCookie {
            name: "session".into(),
            value: "abc".into(),
            domain: "example.test".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            ..PageCookie::default()
        });
        post(
            &log,
            loaded_request_batch(
                3,
                "https://example.test/logo.png",
                RequestKind::Image,
                "GET",
            ),
            cx,
        );
        post(
            &log,
            loaded_request_batch(4, "https://example.test/api/big", RequestKind::Fetch, "GET"),
            cx,
        );
        post(
            &log,
            loaded_request_batch(
                5,
                "https://example.test/api/save",
                RequestKind::Fetch,
                "POST",
            ),
            cx,
        );
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);

        network.update(cx, |network, cx| network.select(Some(3), cx));
        cx.run_until_parked();
        assert!(
            sent.lock().expect("lock").is_empty(),
            "nothing is loaded again until the Response tab is open"
        );

        network.update(cx, |network, cx| {
            network.show_detail_tab_for_test(DetailTab::Response, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            sent.lock().expect("lock").as_slice(),
            &[(
                "https://example.test/logo.png".to_string(),
                Some("session=abc".to_string())
            )],
            "loaded as the page would, its cookies sent"
        );
        network.read_with(cx, |network, cx| match network.body(cx) {
            Some(Body::Image(image)) => {
                assert_eq!(image.format, gpui::ImageFormat::Png);
                assert_eq!(image.bytes, vec![137, 80, 78, 71]);
            }
            other => panic!("expected an image, got {other:?}"),
        });

        network.update(cx, |network, cx| network.select(Some(4), cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("browser-network-detail").is_some(),
            "the laid-out JSON is drawn"
        );
        let response = network
            .read_with(cx, |network, _| network.response())
            .expect("a response view");
        response.read_with(cx, |response, _| {
            assert_eq!(
                response
                    .shown_text()
                    .map(|text| text.to_string())
                    .as_deref(),
                Some("{\n  \"b\": 1,\n  \"a\": [\n    2\n  ]\n}"),
                "JSON is laid out, its keys in their own order"
            )
        });
        response.update(cx, |response, cx| response.set_pretty_for_test(false, cx));
        network.update(cx, |network, cx| network.copy_response(4, cx));
        assert_eq!(
            clipboard(cx).as_deref(),
            Some(r#"{"b":1,"a":[2]}"#),
            "the copy is the text on show"
        );

        network.update(cx, |network, cx| network.select(Some(5), cx));
        cx.run_until_parked();
        assert_eq!(
            sent.lock().expect("lock").len(),
            2,
            "a POST is never sent again"
        );
        network.read_with(cx, |network, cx| {
            assert!(network.response().is_none());
            assert_eq!(network.body(cx), None);
        });
    }

    fn storage_panel(
        view: &gpui::Entity<crate::BrowserView>,
        cx: &mut VisualTestContext,
    ) -> gpui::Entity<StoragePanel> {
        view.update_in(cx, |view, window, cx| {
            view.toggle_devtools_panel(PanelKind::Storage, window, cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            view.devtools_panel_views[&PanelKind::Storage]
                .clone()
                .downcast::<StoragePanel>()
                .expect("a storage panel")
        })
    }

    #[gpui::test]
    async fn storage_is_read_from_the_page_and_written_back_as_strings(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string(r#"[["theme","dark",false]]"#).expect("json"));
        let panel = storage_panel(&view, cx);
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.entries(),
                &Entries::Pairs(vec![("theme".into(), "dark".into(), false)])
            )
        });

        log.borrow_mut().script_replies.push_back(r#""ok""#.into());
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string(r#"[["theme","light\"",false]]"#).expect("json"));
        panel.update_in(cx, |panel, window, cx| {
            panel.select_for_test(0, window, cx);
            panel.set_value_for_test("light\"", window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.entries(),
                &Entries::Pairs(vec![("theme".into(), "light\"".into(), false)])
            )
        });
        let scripts = log.borrow().scripts.clone();
        assert!(
            scripts
                .iter()
                .any(|script| script.contains(r#"window.localStorage.setItem("theme", "light\"")"#)),
            "{scripts:?}"
        );
        assert!(
            scripts
                .last()
                .is_some_and(|script| script.contains("getItem")),
            "read again after writing"
        );
    }

    #[gpui::test]
    async fn a_value_read_only_in_part_is_not_saved_back(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut().script_replies.push_back(
            serde_json::to_string(r#"[["blob","start of a long value",true]]"#).expect("json"),
        );
        let panel = storage_panel(&view, cx);
        let scripts_before = log.borrow().scripts.len();
        panel.update_in(cx, |panel, window, cx| {
            panel.select_for_test(0, window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            log.borrow().scripts.len(),
            scripts_before,
            "nothing is written over the full value"
        );
    }

    #[gpui::test]
    async fn cookies_come_from_the_webview_and_can_be_deleted(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        let session = PageCookie {
            name: "session".into(),
            value: "abc".into(),
            domain: "example.test".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            ..PageCookie::default()
        };
        log.borrow_mut().cookies.push(session.clone());
        log.borrow_mut().script_replies.push_back("[]".into());
        let panel = storage_panel(&view, cx);
        panel.update(cx, |panel, cx| panel.show(StorageArea::Cookies, cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.entries(), &Entries::Cookies(vec![session.clone()]))
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.select_for_test(0, window, cx);
            panel.write(true, cx);
        });
        cx.run_until_parked();
        log.borrow_mut().script_replies.push_back("null".into());
        cx.run_until_parked();
        assert!(log.borrow().cookies.is_empty());
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.entries(), &Entries::Cookies(Vec::new()))
        });
    }

    fn console_batch(text: &str, stack: Option<&str>, source: Option<&str>) -> PageEvent {
        PageEvent::Devtools(DevtoolsBatch {
            dropped: 0,
            document: None,
            entries: vec![DevtoolsEntry::Console {
                level: ConsoleLevel::Error,
                text: text.into(),
                stack: stack.map(Into::into),
                source: source.map(Into::into),
                time: 1.,
            }],
        })
    }

    fn panel<T: 'static>(
        view: &gpui::Entity<crate::BrowserView>,
        kind: PanelKind,
        cx: &mut VisualTestContext,
    ) -> gpui::Entity<T> {
        let open = view.read_with(cx, |view, _| view.devtools_panels.is_open(kind));
        if !open {
            view.update_in(cx, |view, window, cx| {
                view.toggle_devtools_panel(kind, window, cx)
            });
            cx.run_until_parked();
        }
        view.read_with(cx, |view, _| {
            view.devtools_panel_views[&kind]
                .clone()
                .downcast::<T>()
                .ok()
                .expect("the panel's own view")
        })
    }

    fn choose(
        menu: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> gpui::Entity<ui::ContextMenu>,
        label: &str,
        cx: &mut VisualTestContext,
    ) {
        let chosen = cx.update(|window, cx| {
            let menu = menu(window, cx);
            ui::ContextMenu::activate_entry(&menu, label, window, cx)
        });
        assert!(chosen, "the menu has {label:?}");
        cx.run_until_parked();
    }

    fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[gpui::test]
    async fn the_console_menu_copies_filters_hides_and_clears_only_the_console(
        cx: &mut TestAppContext,
    ) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(
            &log,
            console_batch(
                "boom\nsecond line",
                Some("at f (app.js:1:2)"),
                Some("https://cdn.test/app.js:1:2"),
            ),
            cx,
        );
        post(&log, console_batch("other", None, None), cx);
        post(&log, request_batch(7, false), cx);
        let console = panel::<ConsolePanel>(&view, PanelKind::Console, cx);
        let weak = console.downgrade();

        choose(
            |window, cx| ConsolePanel::row_menu(weak.clone(), 0, window, cx),
            "Copy Message",
            cx,
        );
        assert_eq!(
            clipboard(cx).as_deref(),
            Some("boom\nsecond line\nat f (app.js:1:2)")
        );
        choose(
            |window, cx| ConsolePanel::row_menu(weak.clone(), 0, window, cx),
            "Copy Source URL",
            cx,
        );
        assert_eq!(clipboard(cx).as_deref(), Some("https://cdn.test/app.js"));

        choose(
            |window, cx| ConsolePanel::row_menu(weak.clone(), 0, window, cx),
            "Filter Messages Like This",
            cx,
        );
        console.read_with(cx, |console, cx| assert_eq!(console.shown(cx), vec![0]));
        console.update_in(cx, |console, window, cx| {
            console.set_filter_for_test("", window, cx)
        });
        choose(
            |window, cx| ConsolePanel::row_menu(weak.clone(), 0, window, cx),
            "Hide Messages from This Source",
            cx,
        );
        console.read_with(cx, |console, cx| {
            assert_eq!(
                console.shown(cx),
                vec![1],
                "only the message from another source"
            )
        });

        let labels = cx.update(|window, cx| {
            let menu = ConsolePanel::row_menu(weak.clone(), 1, window, cx);
            menu.read(cx).entry_labels()
        });
        assert!(
            !labels
                .iter()
                .any(|label| label.as_ref() == "Copy Source URL"),
            "no source, no source entries"
        );

        choose(
            |window, cx| ConsolePanel::row_menu(weak.clone(), 1, window, cx),
            "Clear Console",
            cx,
        );
        view.read_with(cx, |view, cx| {
            let store = view.devtools.read(cx);
            assert!(store.console().is_empty());
            assert_eq!(store.error_count(), 0);
            assert_eq!(
                store.request_count(),
                1,
                "the Network panel keeps its requests"
            );
        });
    }

    #[gpui::test]
    async fn the_console_prompt_runs_in_the_page_and_remembers_lines(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        let console = panel::<ConsolePanel>(&view, PanelKind::Console, cx);

        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("ok:42").expect("json"));
        console.update_in(cx, |console, window, cx| {
            console.set_prompt_for_test("6 * 7", window, cx);
            console.evaluate(window, cx);
        });
        cx.run_until_parked();
        log.borrow_mut().script_replies.push_back(
            serde_json::to_string("error:ReferenceError: nope is not defined").expect("json"),
        );
        console.update_in(cx, |console, window, cx| {
            console.set_prompt_for_test("nope", window, cx);
            console.evaluate(window, cx);
        });
        cx.run_until_parked();

        assert!(log.borrow().scripts[0].contains(r#"(0, eval)("6 * 7")"#));
        view.read_with(cx, |view, cx| {
            let lines: Vec<(ConsoleLevel, String)> = view
                .devtools
                .read(cx)
                .console()
                .iter()
                .map(|entry| (entry.level, entry.text.to_string()))
                .collect();
            assert_eq!(
                lines,
                vec![
                    (ConsoleLevel::Log, "› 6 * 7".into()),
                    (ConsoleLevel::Log, "‹ 42".into()),
                    (ConsoleLevel::Log, "› nope".into()),
                    (
                        ConsoleLevel::Error,
                        "Uncaught ReferenceError: nope is not defined".into()
                    ),
                ]
            );
        });

        console.update_in(cx, |console, window, cx| {
            assert_eq!(console.prompt_text(cx), "");
            console.recall_for_test(true, window, cx);
            assert_eq!(console.prompt_text(cx), "nope");
            console.recall_for_test(true, window, cx);
            assert_eq!(console.prompt_text(cx), "6 * 7");
            console.recall_for_test(true, window, cx);
            assert_eq!(console.prompt_text(cx), "6 * 7", "stays at the oldest");
            console.recall_for_test(false, window, cx);
            console.recall_for_test(false, window, cx);
            assert_eq!(
                console.prompt_text(cx),
                "",
                "past the newest is a fresh line"
            );
            console.set_prompt_for_test("half typed", window, cx);
            console.recall_for_test(true, window, cx);
            console.recall_for_test(false, window, cx);
            assert_eq!(
                console.prompt_text(cx),
                "half typed",
                "the line being typed comes back"
            );
        });
    }

    #[gpui::test]
    async fn the_network_menu_copies_the_request_and_clears_only_requests(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(&log, error_batch("kept"), cx);
        post(&log, request_batch(7, true), cx);
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);
        let weak = network.downgrade();

        choose(
            |window, cx| NetworkPanel::row_menu(weak.clone(), 7, window, cx),
            "Copy as cURL (bash)",
            cx,
        );
        assert_eq!(
            clipboard(cx).as_deref(),
            Some("curl --globoff --url 'https://example.test/api/7'")
        );
        choose(
            |window, cx| NetworkPanel::row_menu(weak.clone(), 7, window, cx),
            "Copy URL",
            cx,
        );
        assert_eq!(clipboard(cx).as_deref(), Some("https://example.test/api/7"));

        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("{\"n\":1}").expect("json"));
        choose(
            |window, cx| NetworkPanel::row_menu(weak.clone(), 7, window, cx),
            "Copy Response",
            cx,
        );
        assert_eq!(clipboard(cx).as_deref(), Some("{\"n\":1}"));

        choose(
            |window, cx| NetworkPanel::row_menu(weak.clone(), 7, window, cx),
            "Clear",
            cx,
        );
        view.read_with(cx, |view, cx| {
            let store = view.devtools.read(cx);
            assert_eq!(store.request_count(), 0);
            assert_eq!(store.console().len(), 1, "the console keeps its messages");
        });
    }

    #[gpui::test]
    async fn a_slow_request_is_revealed_in_the_network_panel(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(&log, request_batch(7, false), cx);
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);
        network.update(cx, |network, cx| network.set_kind(KindFilter::Image, cx));
        view.update_in(cx, |view, window, cx| {
            view.toggle_devtools_panel(PanelKind::Network, window, cx)
        });
        let performance = panel::<PerformancePanel>(&view, PanelKind::Performance, cx);

        performance.update_in(cx, |performance, window, cx| {
            performance.reveal_in_network(7, window, cx)
        });
        cx.run_until_parked();

        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);
        network.read_with(cx, |network, _| {
            assert_eq!(network.selected(), Some(7));
        });
        assert_eq!(
            view.read_with(cx, |view, _| view
                .devtools_panels
                .open_panels()
                .last()
                .copied()),
            Some(PanelKind::Network),
            "brought to the front"
        );

        network.update(cx, |network, cx| network.set_kind(KindFilter::Image, cx));
        post(&log, request_batch(8, true), cx);
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("body").expect("json"));
        performance.update_in(cx, |performance, window, cx| {
            performance.reveal_in_network(8, window, cx)
        });
        cx.run_until_parked();
        network.read_with(cx, |network, cx| {
            assert_eq!(
                network.kind(),
                KindFilter::All,
                "a filter that hid it is lifted"
            );
            assert_eq!(network.selected(), Some(8));
            assert_eq!(
                network.body(cx),
                Some(&Body::Text {
                    raw: "body".into(),
                    pretty: None
                }),
                "a request with a body is asked of the page"
            );
        });
    }

    #[gpui::test]
    async fn storage_rows_are_filtered_deleted_and_cleared_from_the_menu(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut().script_replies.push_back(
            serde_json::to_string(r#"[["alpha","1",false],["beta","2",false]]"#).expect("json"),
        );
        let storage = storage_panel(&view, cx);
        let weak = storage.downgrade();

        storage.update_in(cx, |storage, window, cx| {
            storage.set_filter_for_test("bet", window, cx)
        });
        storage.read_with(cx, |storage, cx| assert_eq!(storage.shown(cx), vec![1]));
        storage.update_in(cx, |storage, window, cx| {
            storage.set_filter_for_test("", window, cx)
        });

        choose(
            |window, cx| StoragePanel::row_menu(weak.clone(), 1, window, cx),
            "Copy Value",
            cx,
        );
        assert_eq!(clipboard(cx).as_deref(), Some("2"));

        // A menu made for "beta" at row 1 still deletes "beta" once a reread
        // has moved it.
        let menu = cx.update(|window, cx| StoragePanel::row_menu(weak.clone(), 1, window, cx));
        log.borrow_mut().script_replies.push_back(
            serde_json::to_string(r#"[["beta","2",false],["alpha","1",false]]"#).expect("json"),
        );
        storage.update(cx, |storage, cx| storage.reload(cx));
        cx.run_until_parked();

        log.borrow_mut().script_replies.push_back(r#""ok""#.into());
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string(r#"[["alpha","1",false]]"#).expect("json"));
        assert!(
            cx.update(|window, cx| {
                ui::ContextMenu::activate_entry(&menu, "Delete", window, cx)
            })
        );
        cx.run_until_parked();
        assert!(
            log.borrow()
                .scripts
                .iter()
                .any(|script| script.contains(r#"window.localStorage.removeItem("beta")"#)),
            "{:?}",
            log.borrow().scripts
        );
        storage.read_with(cx, |storage, _| {
            assert_eq!(
                storage.entries(),
                &Entries::Pairs(vec![("alpha".into(), "1".into(), false)])
            )
        });

        log.borrow_mut().script_replies.push_back(r#""ok""#.into());
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("[]").expect("json"));
        choose(
            |window, cx| StoragePanel::row_menu(weak.clone(), 0, window, cx),
            "Clear All",
            cx,
        );
        assert!(
            log.borrow()
                .scripts
                .iter()
                .any(|script| script.contains("window.localStorage.clear()"))
        );
        storage.read_with(cx, |storage, _| {
            assert_eq!(storage.entries(), &Entries::Pairs(Vec::new()))
        });
    }

    #[gpui::test]
    async fn a_body_from_another_origin_is_loaded_without_the_pages_cookies(
        cx: &mut TestAppContext,
    ) {
        use gpui::http_client::{AsyncBody, FakeHttpClient, Response};
        use std::sync::{Arc, Mutex};

        let log = init_test(cx, false);
        let sent: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
        cx.update(|cx| {
            cx.set_http_client(FakeHttpClient::create({
                let sent = sent.clone();
                move |request| {
                    let sent = sent.clone();
                    async move {
                        let cookie = request
                            .headers()
                            .get("cookie")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string);
                        sent.lock()
                            .expect("lock")
                            .push((request.uri().to_string(), cookie));
                        Ok(Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(AsyncBody::from(b"{}".to_vec()))?)
                    }
                }
            }))
        });
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut().cookies.push(PageCookie {
            name: "session".into(),
            value: "abc".into(),
            domain: "example.test".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            ..PageCookie::default()
        });
        post(
            &log,
            loaded_request_batch(
                3,
                "https://cdn.other.test/data.json",
                RequestKind::Fetch,
                "GET",
            ),
            cx,
        );
        post(
            &log,
            loaded_request_batch(4, "http://localhost:8080/admin", RequestKind::Fetch, "GET"),
            cx,
        );
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);
        network.update(cx, |network, cx| {
            network.show_detail_tab_for_test(DetailTab::Response, cx);
            network.select(Some(3), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            sent.lock().expect("lock").as_slice(),
            &[("https://cdn.other.test/data.json".to_string(), None)],
            "another origin never gets the page's cookies"
        );
        let response = network
            .read_with(cx, |network, _| network.response())
            .expect("a response view");
        assert!(response.read_with(cx, |response, _| response.loaded_without_cookies()));

        network.update(cx, |network, cx| network.select(Some(4), cx));
        cx.run_until_parked();
        assert_eq!(
            sent.lock().expect("lock").len(),
            1,
            "an address on this machine a web page named is not called"
        );
        network.read_with(cx, |network, cx| match network.body(cx) {
            Some(Body::Failed(message)) => assert!(message.contains("Not loaded again")),
            other => panic!("expected a refusal, got {other:?}"),
        });
    }

    #[gpui::test]
    async fn a_preserved_requests_body_is_never_asked_of_the_next_document(
        cx: &mut TestAppContext,
    ) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        post(&log, request_batch(7, true), cx);
        view.update(cx, |view, cx| {
            view.devtools
                .update(cx, |store, _| store.preserve_log = true)
        });
        post(&log, PageEvent::LoadStarted, cx);
        post(&log, request_batch(7, true), cx);
        let ids: Vec<u64> = view.read_with(cx, |view, cx| {
            view.devtools
                .read(cx)
                .requests()
                .map(|request| request.id)
                .collect()
        });
        assert_eq!(ids.len(), 2, "the new request does not replace the old");
        assert_eq!(ids[1], 7);
        let network = panel::<NetworkPanel>(&view, PanelKind::Network, cx);

        network.update(cx, |network, cx| network.select(Some(ids[0]), cx));
        cx.run_until_parked();
        assert!(
            log.borrow().scripts.is_empty(),
            "the page now holds another request 7's body"
        );
        network.read_with(cx, |network, cx| {
            assert_eq!(network.body(cx), Some(&Body::Gone))
        });
        network.update(cx, |network, cx| network.copy_response(ids[0], cx));
        cx.run_until_parked();
        assert!(log.borrow().scripts.is_empty());

        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("new").expect("json"));
        network.update(cx, |network, cx| network.select(Some(7), cx));
        cx.run_until_parked();
        assert!(log.borrow().scripts[0].contains("body(7)"));
    }

    #[gpui::test]
    async fn a_storage_write_the_page_refuses_is_shown_and_the_list_kept(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test", cx);
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string(r#"[["k","v",false]]"#).expect("json"));
        let panel = storage_panel(&view, cx);
        log.borrow_mut()
            .script_replies
            .push_back(serde_json::to_string("error:QuotaExceededError").expect("json"));
        panel.update_in(cx, |panel, window, cx| {
            panel.select_for_test(0, window, cx);
            panel.set_value_for_test("much more", window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(
                panel
                    .error()
                    .is_some_and(|error| error.contains("QuotaExceededError")),
                "{:?}",
                panel.error()
            );
            assert_eq!(
                panel.entries(),
                &Entries::Pairs(vec![("k".into(), "v".into(), false)])
            );
        });

        let scripts = log.borrow().scripts.len();
        panel.update_in(cx, |panel, window, cx| {
            panel.add_new(window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        assert_eq!(log.borrow().scripts.len(), scripts, "nothing written");
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.error().map(|error| error.as_ref()),
                Some("A name is needed")
            )
        });
    }

    #[gpui::test]
    async fn the_selected_cookie_is_the_one_changed_and_a_new_one_gets_the_pages_host(
        cx: &mut TestAppContext,
    ) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://example.test/app", cx);
        let cookie = |path: &str, value: &str| PageCookie {
            name: "id".into(),
            value: value.into(),
            domain: "example.test".into(),
            path: path.into(),
            http_only: false,
            secure: false,
            ..PageCookie::default()
        };
        log.borrow_mut().cookies.push(cookie("/", "a"));
        log.borrow_mut().cookies.push(cookie("/app", "b"));
        log.borrow_mut().script_replies.push_back("[]".into());
        let panel = storage_panel(&view, cx);
        panel.update(cx, |panel, cx| panel.show(StorageArea::Cookies, cx));
        cx.run_until_parked();

        panel.update_in(cx, |panel, window, cx| {
            panel.select_for_test(1, window, cx);
            panel.set_value_for_test("changed", window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        let value_at = |path: &str| {
            log.borrow()
                .cookies
                .iter()
                .find(|cookie| cookie.name == "id" && cookie.path == path)
                .map(|cookie| cookie.value.clone())
        };
        assert_eq!(value_at("/app").as_deref(), Some("changed"));
        assert_eq!(value_at("/").as_deref(), Some("a"), "the other one is left");

        panel.update_in(cx, |panel, window, cx| {
            panel.add_new(window, cx);
            panel.set_name_for_test("id", window, cx);
            panel.write(true, cx);
        });
        cx.run_until_parked();
        assert_eq!(log.borrow().cookies.len(), 2, "which one is not guessed");
        panel.read_with(cx, |panel, _| {
            assert!(
                panel
                    .error()
                    .is_some_and(|error| error.contains("More than one cookie"))
            )
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.add_new(window, cx);
            panel.set_name_for_test("fresh", window, cx);
            panel.set_value_for_test("1", window, cx);
            panel.write(false, cx);
        });
        cx.run_until_parked();
        let fresh = log
            .borrow()
            .cookies
            .iter()
            .find(|cookie| cookie.name == "fresh")
            .cloned()
            .expect("set");
        assert_eq!(fresh.domain, "example.test");
        assert_eq!(fresh.path, "/");
        panel.read_with(cx, |panel, _| {
            assert!(panel.entries() != &Entries::Loading);
            match panel.entries() {
                Entries::Cookies(cookies) => {
                    assert!(cookies.iter().any(|cookie| cookie.name == "fresh"))
                }
                other => panic!("cookies expected, got {other:?}"),
            }
        });
    }
}
