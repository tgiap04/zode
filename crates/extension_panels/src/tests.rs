//! Panels and file views in a real window, over an extension that answers from
//! a script instead of from WebAssembly.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use db::kvp::KeyValueStore;
use extension::{
    ExtensionHostProxy, ExtensionManifest, ExtensionPanelProxy as _, PanelEvent, PanelExtension,
    PanelNode, PanelPart, PanelTree, ProjectStorageDelegate, TextStyle,
};
use fs::FakeFs;
use gpui::{
    BackgroundExecutor, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext,
    WindowHandle,
};
use parking_lot::Mutex;
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use util::path;
use util::rel_path::rel_path;
use workspace::{MultiWorkspace, Workspace};

use crate::dock_panel::{CLOSE_WHEN_EMPTY_AFTER, ExtensionPanels, Right};
use crate::file_view::{ExtensionFileView, REDRAW_AFTER_EDIT};
use crate::links::{LinkCheck, check_link};
use crate::registry::Registry;
use crate::storage::{
    MAX_KEY_BYTES, MAX_KEYS, MAX_STORAGE_BYTES, MAX_VALUE_BYTES, ProjectStorage, project_keys,
};
use crate::surface::{
    CALL_TIMEOUT, MAX_FIELD_BYTES, MAX_FILE_BYTES, MAX_WAITING_EVENTS, MIN_CALL_INTERVAL,
    MIN_REDRAW_INTERVAL, Surface, View,
};

#[derive(Debug, Clone, PartialEq)]
struct Request {
    id: String,
    text: Option<String>,
    event: Option<PanelEvent>,
}

type Answer = Box<dyn Fn(&Request, &dyn ProjectStorageDelegate) -> Result<PanelTree> + Send>;

struct Script {
    manifest: Arc<ExtensionManifest>,
    executor: BackgroundExecutor,
    requests: Mutex<Vec<(Instant, Request)>>,
    answer: Mutex<Answer>,
    /// How long each answer takes.
    delay: Mutex<Duration>,
}

impl Script {
    async fn draw(
        &self,
        request: Request,
        storage: Arc<dyn ProjectStorageDelegate>,
    ) -> Result<PanelTree> {
        self.requests
            .lock()
            .push((self.executor.now(), request.clone()));
        let delay = *self.delay.lock();
        if !delay.is_zero() {
            self.executor.timer(delay).await;
        }
        (self.answer.lock())(&request, &*storage)
    }

    fn answer(
        &self,
        answer: impl Fn(&Request, &dyn ProjectStorageDelegate) -> Result<PanelTree> + Send + 'static,
    ) {
        *self.answer.lock() = Box::new(answer);
    }

    fn take_events(&self) -> Vec<Option<PanelEvent>> {
        std::mem::take(&mut *self.requests.lock())
            .into_iter()
            .map(|(_, request)| request.event)
            .collect()
    }
}

#[async_trait]
impl PanelExtension for Script {
    fn manifest(&self) -> Arc<ExtensionManifest> {
        self.manifest.clone()
    }

    async fn draw_panel(
        &self,
        panel_id: Arc<str>,
        event: Option<PanelEvent>,
        storage: Arc<dyn ProjectStorageDelegate>,
    ) -> Result<PanelTree> {
        let request = Request {
            id: panel_id.to_string(),
            text: None,
            event,
        };
        self.draw(request, storage).await
    }

    async fn draw_file_view(
        &self,
        view_id: Arc<str>,
        text: String,
        event: Option<PanelEvent>,
        storage: Arc<dyn ProjectStorageDelegate>,
    ) -> Result<PanelTree> {
        let request = Request {
            id: view_id.to_string(),
            text: Some(text),
            event,
        };
        self.draw(request, storage).await
    }
}

fn column(parts: Vec<PanelPart>) -> Result<PanelTree> {
    let mut nodes = vec![PanelNode {
        part: PanelPart::Column,
        children: (1..=parts.len() as u32).collect(),
    }];
    nodes.extend(parts.into_iter().map(|part| PanelNode {
        part,
        children: Vec::new(),
    }));
    PanelTree::from_nodes(nodes)
}

fn text(content: impl Into<String>) -> PanelPart {
    PanelPart::Text {
        content: content.into(),
        style: TextStyle::Normal,
    }
}

fn field(id: &str, value: &str) -> PanelPart {
    PanelPart::TextField {
        id: id.to_string(),
        label: None,
        value: value.to_string(),
        placeholder: "Type here".to_string(),
        disabled: false,
    }
}

fn one_of_each() -> Vec<PanelPart> {
    vec![
        text("Plain"),
        PanelPart::Markdown("**Bold** and [a link](https://example.com)".into()),
        PanelPart::Code {
            content: "let one = 1;".into(),
            language: Some("rust".into()),
        },
        PanelPart::Button {
            id: "go".into(),
            label: "Go".into(),
            primary: true,
            disabled: false,
        },
        field("name", ""),
        PanelPart::Checkbox {
            id: "check".into(),
            label: "Check".into(),
            checked: false,
            disabled: false,
        },
        PanelPart::List { numbered: true },
        PanelPart::Table {
            columns: vec!["One".into(), "Two".into()],
            rows: vec![vec!["1".into(), "2".into()]],
        },
        PanelPart::Progress {
            label: Some("Half".into()),
            value: Some(0.5),
        },
        PanelPart::Progress {
            label: None,
            value: None,
        },
        PanelPart::Separator,
        PanelPart::Row,
    ]
}

fn pressed(id: &str) -> PanelEvent {
    PanelEvent::Pressed { id: id.into() }
}

fn changed(value: &str) -> PanelEvent {
    PanelEvent::Changed {
        id: "name".into(),
        value: value.into(),
    }
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        cx.set_global(db::AppDatabase::test_new());
        extension::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

fn manifest(id: &str) -> ExtensionManifest {
    serde_json::from_value(json!({
        "id": id,
        "name": format!("Extension {id}"),
        "version": "1.0.0",
        "schema_version": 1,
        "panels": { "main": { "name": "Main", "icon": "list_todo" } },
        "file_views": { "sheet": { "name": "Sheet", "suffixes": [".Sheet"] } },
    }))
    .unwrap()
}

fn register(id: &str, cx: &mut TestAppContext) -> Arc<Script> {
    let script = Arc::new(Script {
        manifest: Arc::new(manifest(id)),
        executor: cx.executor(),
        requests: Mutex::default(),
        answer: Mutex::new(Box::new(|_, _| column(one_of_each()))),
        delay: Mutex::default(),
    });
    register_again(&script, cx);
    script
}

fn register_again(script: &Arc<Script>, cx: &mut TestAppContext) {
    let script = script.clone();
    cx.update(|cx| ExtensionHostProxy::global(cx).register_panels(script, cx));
}

fn unregister(id: &str, cx: &mut TestAppContext) {
    cx.update(|cx| ExtensionHostProxy::global(cx).unregister_panels(id.into(), cx));
}

fn uninstall(id: &str, cx: &mut TestAppContext) {
    let manifest = Arc::new(manifest(id));
    cx.update(|cx| {
        extension::ExtensionEvents::try_global(cx)
            .unwrap()
            .update(cx, |events, cx| {
                events.emit(extension::Event::ExtensionUninstalled(manifest), cx)
            })
    });
}

async fn open_window(
    folder: &str,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        folder,
        json!({
            "one.sheet": "a file",
            "big.sheet": "x".repeat(MAX_FILE_BYTES + 1),
            "sheet.txt": "another file",
            "secret.sheet": "a secret",
        }),
    )
    .await;
    let project = Project::test(fs, [folder.as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    (workspace, cx)
}

fn right_panel(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<ExtensionPanels<Right>> {
    workspace.read_with(cx, |workspace, cx| workspace.panel(cx).unwrap())
}

fn open_right(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Surface> {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_panel::<ExtensionPanels<Right>>(window, cx);
    });
    cx.run_until_parked();
    let panel = right_panel(workspace, cx);
    panel.read_with(cx, |panel, _| panel.shown().unwrap().surface.clone())
}

fn failure(surface: &Entity<Surface>, cx: &mut VisualTestContext) -> Option<String> {
    surface.read_with(cx, |surface, _| match &surface.view {
        View::Failed(message) => Some(message.to_string()),
        _ => None,
    })
}

fn is_drawn(surface: &Entity<Surface>, cx: &mut VisualTestContext) -> bool {
    surface.read_with(cx, |surface, _| matches!(surface.view, View::Drawn(_)))
}

fn send(surface: &Entity<Surface>, event: PanelEvent, cx: &mut VisualTestContext) {
    surface.update_in(cx, |surface, window, cx| surface.send(event, window, cx));
}

fn settle(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(MIN_CALL_INTERVAL);
    cx.run_until_parked();
}

fn field_text(surface: &Entity<Surface>, cx: &mut VisualTestContext) -> String {
    surface.read_with(cx, |surface, cx| {
        surface.fields["name"].input.read(cx).text(cx)
    })
}

fn type_text(surface: &Entity<Surface>, text: &str, cx: &mut VisualTestContext) {
    surface.update_in(cx, |surface, window, cx| {
        let editor = surface.fields["name"].input.read(cx).editor().clone();
        editor.set_text(text, window, cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_panel_is_drawn_once_it_is_shown(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    assert_eq!(script.take_events(), [], "nothing is drawn for nobody");

    let surface = open_right(&workspace, &mut cx);
    assert!(is_drawn(&surface, &mut cx));
    assert_eq!(script.take_events(), [None]);
}

#[gpui::test]
async fn each_side_shows_its_own_panels(cx: &mut TestAppContext) {
    init(cx);
    let mut manifest = serde_json::to_value(manifest("one")).unwrap();
    manifest["panels"] = json!({
        "l": { "name": "Left", "side": "left" },
        "r": { "name": "Right", "side": "right" },
        "b": { "name": "Bottom", "side": "bottom" },
    });
    let script = Arc::new(Script {
        manifest: Arc::new(serde_json::from_value(manifest).unwrap()),
        executor: cx.executor(),
        requests: Mutex::default(),
        answer: Mutex::new(Box::new(|_, _| column(one_of_each()))),
        delay: Mutex::default(),
    });
    register_again(&script, cx);
    let (_workspace, mut cx) = open_window(path!("/project"), cx).await;

    let mut drawn_after = |action: Box<dyn gpui::Action>| {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
        std::mem::take(&mut *script.requests.lock())
            .into_iter()
            .map(|(_, request)| request.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        drawn_after(Box::new(crate::ToggleLeftExtensionPanels)),
        ["l"]
    );
    assert_eq!(
        drawn_after(Box::new(crate::ToggleRightExtensionPanels)),
        ["r"]
    );
    assert_eq!(
        drawn_after(Box::new(crate::ToggleBottomExtensionPanels)),
        ["b"]
    );
}

#[gpui::test]
async fn events_arrive_in_order_and_at_a_limited_rate(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    script.requests.lock().clear();

    let sent = [
        pressed("go"),
        changed("a"),
        changed("ab"),
        pressed("go"),
        changed("abc"),
        PanelEvent::Toggled {
            id: "check".into(),
            checked: true,
        },
    ];
    for event in sent {
        send(&surface, event, &mut cx);
    }
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    let times: Vec<_> = script.requests.lock().iter().map(|(at, _)| *at).collect();
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= MIN_CALL_INTERVAL);
    }
    assert_eq!(
        script.take_events(),
        [
            Some(pressed("go")),
            // The text on the way to this one mattered to nobody.
            Some(changed("ab")),
            Some(pressed("go")),
            Some(changed("abc")),
            Some(PanelEvent::Toggled {
                id: "check".into(),
                checked: true
            }),
        ]
    );
}

#[gpui::test]
async fn events_beyond_what_can_wait_are_left_out_and_said_so(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    script.requests.lock().clear();

    for index in 0..MAX_WAITING_EVENTS + 10 {
        send(&surface, pressed(&index.to_string()), &mut cx);
    }
    assert!(surface.read_with(&cx, |surface, _| surface.ignored_events));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    let count = script.take_events().len();
    assert!(
        (MAX_WAITING_EVENTS..=MAX_WAITING_EVENTS + 1).contains(&count),
        "{count} events arrived"
    );
    assert!(!surface.read_with(&cx, |surface, _| surface.ignored_events));
}

#[gpui::test]
async fn a_call_that_takes_too_long_is_given_up_on(cx: &mut TestAppContext) {
    init(cx);
    let script = register("slow", cx);
    let other = register("swift", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    let panel = right_panel(&workspace, &mut cx);
    assert_eq!(panel.read_with(&cx, |panel, _| panel.tabs.len()), 2);

    *script.delay.lock() = Duration::from_secs(3600);
    send(&surface, pressed("go"), &mut cx);
    settle(&mut cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(surface.read_with(&cx, |surface, _| surface.is_slow));
    assert!(
        is_drawn(&surface, &mut cx),
        "what was there stays meanwhile"
    );

    // The other extension is not held up.
    let other_surface = panel.update(&mut cx, |panel, cx| {
        panel.choose(1, cx);
        panel.shown().unwrap().surface.clone()
    });
    cx.run_until_parked();
    assert!(is_drawn(&other_surface, &mut cx));
    other.take_events();
    send(&other_surface, pressed("go"), &mut cx);
    settle(&mut cx);
    assert_eq!(other.take_events(), [Some(pressed("go"))]);

    cx.executor().advance_clock(CALL_TIMEOUT);
    cx.run_until_parked();
    let message = failure(&surface, &mut cx).expect("the call was given up on");
    assert!(message.contains("10 seconds"), "{message}");

    *script.delay.lock() = Duration::ZERO;
    script.requests.lock().clear();
    panel.update(&mut cx, |panel, cx| panel.choose(0, cx));
    surface.update(&mut cx, |surface, cx| surface.reload(cx));
    settle(&mut cx);
    assert!(is_drawn(&surface, &mut cx));
    assert_eq!(script.take_events(), [None]);
}

#[gpui::test]
async fn an_error_is_shown_cleaned_until_a_reload(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    script.answer(|_, _| Err(anyhow!("broken\u{202E}{}", "x".repeat(5000))));
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);

    let message = failure(&surface, &mut cx).unwrap();
    assert!(message.starts_with("broken<U+202E>x"), "{message}");
    assert!(message.len() < 1100);

    // Nothing is asked of it until the user says so.
    script.requests.lock().clear();
    send(&surface, pressed("go"), &mut cx);
    cx.update(|_, cx| {
        ExtensionHostProxy::global(cx).request_redraw("one".into(), "main".into(), Duration::ZERO)
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(script.take_events(), []);

    script.answer(|_, _| column(one_of_each()));
    surface.update_in(&mut cx, |surface, window, cx| surface.refresh(window, cx));
    settle(&mut cx);
    assert!(is_drawn(&surface, &mut cx));
    assert_eq!(script.take_events(), [None]);
}

#[gpui::test]
async fn redraws_asked_for_are_limited_and_only_for_what_is_shown(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    open_right(&workspace, &mut cx);
    script.requests.lock().clear();

    // Asks far more often than it is drawn.
    let ask = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            ExtensionHostProxy::global(cx).request_redraw(
                "one".into(),
                "main".into(),
                Duration::ZERO,
            )
        });
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
    };
    for _ in 0..200 {
        ask(&mut cx);
    }
    let count = script.take_events().len() as u32;
    let most = (Duration::from_secs(2).as_millis() / MIN_REDRAW_INTERVAL.as_millis()) as u32;
    assert!((most - 1..=most).contains(&count), "{count} redraws");

    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.close_panel::<ExtensionPanels<Right>>(window, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    script.requests.lock().clear();
    for _ in 0..200 {
        ask(&mut cx);
    }
    assert_eq!(script.take_events(), [], "nothing is drawn while hidden");

    open_right(&workspace, &mut cx);
    settle(&mut cx);
    assert_eq!(script.take_events(), [None], "it catches up when shown");
}

#[gpui::test]
async fn typing_is_sent_and_never_undone(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    script.requests.lock().clear();

    // This extension always sends the field back empty.
    type_text(&surface, "abc", &mut cx);
    settle(&mut cx);
    assert_eq!(script.take_events(), [Some(changed("abc"))]);
    assert_eq!(field_text(&surface, &mut cx), "abc");

    // Enter hands the field over.
    surface.update_in(&mut cx, |surface, window, cx| {
        surface.submit("name", window, cx)
    });
    settle(&mut cx);
    assert_eq!(
        script.take_events(),
        [Some(PanelEvent::Submitted {
            id: "name".into(),
            value: "abc".into()
        })]
    );
    assert_eq!(field_text(&surface, &mut cx), "");
    settle(&mut cx);
    assert_eq!(script.take_events(), [], "our own change is no typing");

    // A value it changes is taken over.
    script.answer(|_, _| column(vec![field("name", "from\nit")]));
    send(&surface, pressed("go"), &mut cx);
    settle(&mut cx);
    assert_eq!(field_text(&surface, &mut cx), "from it");
    script.take_events();

    type_text(&surface, &"é".repeat(MAX_FIELD_BYTES), &mut cx);
    settle(&mut cx);
    let Some(Some(PanelEvent::Changed { value, .. })) = script.take_events().pop() else {
        panic!("the text was not sent");
    };
    assert_eq!(value.len(), MAX_FIELD_BYTES);
}

#[gpui::test]
async fn enter_in_a_field_submits_it(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    type_text(&surface, "abc", &mut cx);
    settle(&mut cx);
    script.requests.lock().clear();

    surface.update_in(&mut cx, |surface, window, cx| {
        let focus_handle = surface.fields["name"]
            .input
            .read(cx)
            .editor()
            .focus_handle(cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    settle(&mut cx);
    assert_eq!(
        script.take_events(),
        [Some(PanelEvent::Submitted {
            id: "name".into(),
            value: "abc".into()
        })]
    );
}

#[gpui::test]
async fn a_damaged_tree_ends_the_view_and_not_the_app(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    script.answer(|_, _| {
        PanelTree::from_nodes(vec![PanelNode {
            part: PanelPart::Column,
            children: vec![0],
        }])
    });
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let surface = open_right(&workspace, &mut cx);
    let message = failure(&surface, &mut cx).unwrap();
    assert!(message.contains("more than once"), "{message}");
}

#[gpui::test]
async fn replacing_an_extension_brings_its_panel_back(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    open_right(&workspace, &mut cx);
    let is_open = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.right_dock().read(cx).is_open()
        })
    };

    unregister("one", &mut cx);
    cx.run_until_parked();
    script.requests.lock().clear();
    register_again(&script, &mut cx);
    cx.run_until_parked();
    cx.executor().advance_clock(CLOSE_WHEN_EMPTY_AFTER * 2);
    cx.run_until_parked();
    assert!(is_open(&mut cx));
    assert_eq!(script.take_events(), [None]);

    unregister("one", &mut cx);
    cx.run_until_parked();
    assert!(right_panel(&workspace, &mut cx).read_with(&cx, |panel, _| panel.shown().is_none()));
    cx.executor().advance_clock(CLOSE_WHEN_EMPTY_AFTER * 2);
    cx.run_until_parked();
    assert!(!is_open(&mut cx));
}

#[gpui::test]
async fn state_is_kept_per_project_and_removed_with_the_extension(cx: &mut TestAppContext) {
    init(cx);
    let keep = |request: &Request, storage: &dyn ProjectStorageDelegate| {
        if let Some(PanelEvent::Pressed { id }) = &request.event {
            storage.set("last".into(), id.clone())?;
        }
        column(vec![text(storage.get("last").unwrap_or_default())])
    };
    let shown = |surface: &Entity<Surface>, cx: &mut VisualTestContext| {
        surface.read_with(cx, |surface, _| match &surface.view {
            View::Drawn(element) => match &element.children[0].part {
                crate::drawn::DrawnPart::Text { content, .. } => content.to_string(),
                _ => panic!("not a text"),
            },
            _ => panic!("nothing is drawn"),
        })
    };
    let script = register("one", cx);
    script.answer(keep);
    let other_script = register("two", cx);
    other_script.answer(keep);

    let (first, mut first_cx) = open_window(path!("/first"), cx).await;
    let first_surface = open_right(&first, &mut first_cx);
    send(&first_surface, pressed("kept"), &mut first_cx);
    settle(&mut first_cx);
    assert_eq!(shown(&first_surface, &mut first_cx), "kept");

    let (second, mut second_cx) = open_window(path!("/second"), cx).await;
    let second_surface = open_right(&second, &mut second_cx);
    assert_eq!(shown(&second_surface, &mut second_cx), "");

    // The same project in another window, after the first was forgotten.
    let (again, mut again_cx) = open_window(path!("/first"), cx).await;
    let again_surface = open_right(&again, &mut again_cx);
    assert_eq!(shown(&again_surface, &mut again_cx), "kept");
    let other_surface = right_panel(&again, &mut again_cx).update(&mut again_cx, |panel, cx| {
        panel.choose(1, cx);
        panel.shown().unwrap().surface.clone()
    });
    settle(&mut again_cx);
    assert_eq!(
        shown(&other_surface, &mut again_cx),
        "",
        "each extension has its own"
    );
    send(&other_surface, pressed("other"), &mut again_cx);
    settle(&mut again_cx);

    let saved = |cx: &mut TestAppContext, id: &str| {
        let namespace = format!("extension-panels:{id}");
        cx.update(|cx| {
            KeyValueStore::global(cx)
                .scoped(&namespace)
                .keys()
                .unwrap()
                .len()
        })
    };
    assert_eq!((saved(cx, "one"), saved(cx, "two")), (1, 1));
    uninstall("one", cx);
    cx.run_until_parked();
    assert_eq!((saved(cx, "one"), saved(cx, "two")), (0, 1));

    register_again(&script, cx);
    settle(&mut again_cx);
    right_panel(&again, &mut again_cx).update(&mut again_cx, |panel, cx| panel.choose(0, cx));
    settle(&mut again_cx);
    let surface = right_panel(&again, &mut again_cx)
        .read_with(&again_cx, |panel, _| panel.shown().unwrap().surface.clone());
    assert_eq!(shown(&surface, &mut again_cx), "");
}

#[gpui::test]
async fn what_an_extension_keeps_is_bounded(cx: &mut TestAppContext) {
    init(cx);
    let storage = cx.update(|cx| ProjectStorage::load("one".into(), "project".into(), cx));
    storage
        .set("k".repeat(MAX_KEY_BYTES), "v".repeat(MAX_VALUE_BYTES))
        .unwrap();
    assert!(
        storage
            .set("k".repeat(MAX_KEY_BYTES + 1), "v".into())
            .is_err()
    );
    assert!(
        storage
            .set("k".into(), "v".repeat(MAX_VALUE_BYTES + 1))
            .is_err()
    );
    assert!(storage.set(String::new(), "v".into()).is_err());
    storage.remove(&"k".repeat(MAX_KEY_BYTES));

    // Exactly full, and what is replaced or removed makes room.
    let value = |key: &str| "v".repeat(MAX_VALUE_BYTES - key.len());
    let full = MAX_STORAGE_BYTES / MAX_VALUE_BYTES;
    for index in 0..full {
        let key = index.to_string();
        storage.set(key.clone(), value(&key)).unwrap();
    }
    assert!(storage.set("more".into(), String::new()).is_err());
    storage.set("0".into(), "w".repeat(10)).unwrap();
    storage.set("more".into(), "v".into()).unwrap();
    for key in storage.keys() {
        storage.remove(&key);
    }
    for index in 0..MAX_KEYS {
        storage.set(index.to_string(), String::new()).unwrap();
    }
    assert!(storage.set("one more".into(), String::new()).is_err());
    storage.set("0".into(), "changed".into()).unwrap();
}

async fn rename_table(from: &str, to: &str, cx: &mut TestAppContext) {
    let statement = format!("ALTER TABLE {from} RENAME TO {to}");
    cx.update(|cx| KeyValueStore::global(cx))
        .write(move |connection| connection.exec(&statement).unwrap()().unwrap())
        .await;
}

/// Has the database refuse every read and write of what extensions keep.
async fn break_database(cx: &mut TestAppContext) {
    rename_table("scoped_kv_store", "out_of_reach", cx).await;
}

async fn repair_database(cx: &mut TestAppContext) {
    rename_table("out_of_reach", "scoped_kv_store", cx).await;
}

fn saved(project: &str, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| KeyValueStore::global(cx))
        .scoped("extension-panels:one")
        .read(project)
        .unwrap()
}

#[gpui::test]
async fn damaged_state_is_kept_aside_and_not_written_over(cx: &mut TestAppContext) {
    init(cx);
    let database = cx.update(|cx| KeyValueStore::global(cx));
    database
        .scoped("extension-panels:one")
        .write("project".into(), "{\"a\": 1".into())
        .await
        .unwrap();
    let storage =
        cx.update(|cx| Arc::new(ProjectStorage::load("one".into(), "project".into(), cx)));
    assert_eq!(storage.keys(), Vec::<String>::new());
    storage.set("a".into(), "b".into()).unwrap();
    cx.update(|cx| storage.save(cx));
    cx.run_until_parked();
    assert_eq!(saved("project", cx).as_deref(), Some("{\"a\":\"b\"}"));
    assert_eq!(saved("damaged:project", cx).as_deref(), Some("{\"a\": 1"));
}

#[gpui::test]
async fn state_that_could_not_be_read_is_not_written_over(cx: &mut TestAppContext) {
    init(cx);
    let database = cx.update(|cx| KeyValueStore::global(cx));
    database
        .scoped("extension-panels:one")
        .write("project".into(), "{\"a\":\"kept\"}".into())
        .await
        .unwrap();
    break_database(cx).await;
    let storage =
        cx.update(|cx| Arc::new(ProjectStorage::load("one".into(), "project".into(), cx)));
    repair_database(cx).await;
    let error = storage.set("b".into(), "new".into()).unwrap_err();
    assert!(error.to_string().contains("could not be read"), "{error}");
    storage.remove("a");
    cx.update(|cx| storage.save(cx));
    cx.run_until_parked();
    assert_eq!(saved("project", cx).as_deref(), Some("{\"a\":\"kept\"}"));
}

#[gpui::test]
async fn state_that_could_not_be_written_is_written_later(cx: &mut TestAppContext) {
    init(cx);
    let storage =
        cx.update(|cx| Arc::new(ProjectStorage::load("one".into(), "project".into(), cx)));
    storage.set("a".into(), "b".into()).unwrap();
    break_database(cx).await;
    cx.update(|cx| storage.save(cx));
    cx.run_until_parked();
    repair_database(cx).await;
    assert_eq!(saved("project", cx), None);
    cx.update(|cx| storage.save(cx));
    cx.run_until_parked();
    assert_eq!(saved("project", cx).as_deref(), Some("{\"a\":\"b\"}"));
}

#[gpui::test]
async fn closing_a_panel_writes_what_could_not_be_written_before(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    script.answer(|request, storage| {
        if let Some(PanelEvent::Pressed { id }) = &request.event {
            storage.set("last".into(), id.clone())?;
        }
        column(vec![text("drawn")])
    });
    let (workspace, mut window_cx) = open_window(path!("/first"), cx).await;
    let surface = open_right(&workspace, &mut window_cx);
    break_database(cx).await;
    send(&surface, pressed("kept"), &mut window_cx);
    settle(&mut window_cx);
    repair_database(cx).await;

    drop((workspace, surface));
    window_cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    let keys = cx
        .update(|cx| KeyValueStore::global(cx))
        .scoped("extension-panels:one")
        .keys()
        .unwrap();
    assert_eq!(keys.len(), 1, "{keys:?}");
}

#[gpui::test]
async fn a_project_that_gets_another_folder_keeps_its_state(cx: &mut TestAppContext) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/"), json!({ "b": {}, "a": {}, "c": {} }))
        .await;
    let project = Project::test(fs, [path!("/b").as_ref()], cx).await;
    let storage = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let keys = project_keys(&project, cx);
            Registry::global(cx)
                .update(cx, |registry, cx| registry.storage(&"one".into(), keys, cx))
        })
    };
    let kept = storage(cx);
    kept.set("a".into(), "b".into()).unwrap();
    cx.update(|cx| kept.save(cx));
    cx.run_until_parked();
    drop(kept);
    // One that comes before the first, and one after it.
    for folder in [path!("/a"), path!("/c")] {
        project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(folder, true, cx)
            })
            .await
            .unwrap();
        cx.run_until_parked();
        assert_eq!(storage(cx).get("a").as_deref(), Some("b"), "{folder}");
    }
}

#[test]
fn links_are_checked_before_they_open() {
    let texts = github_ui::link_texts(
        "[github.com](https://evil.example/x) [docs](https://example.com/docs)",
    );
    for refused in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "zode://x",
        "../up",
    ] {
        assert_eq!(check_link(&texts, refused), LinkCheck::Refused, "{refused}");
    }
    assert!(matches!(
        check_link(&texts, "https://example.com/docs"),
        LinkCheck::Open(_)
    ));
    assert!(matches!(
        check_link(&texts, "https://evil.example/x"),
        LinkCheck::Ask { message, .. } if message.contains("evil.example")
    ));
    assert!(matches!(
        check_link(&texts, "http://example.com/"),
        LinkCheck::Ask { .. }
    ));
}

async fn open_file(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Option<Entity<ExtensionFileView>> {
    let worktree_id = workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        project.visible_worktrees(cx).next().unwrap().read(cx).id()
    });
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path(name)), None, true, window, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    item.downcast()
}

#[gpui::test]
async fn a_file_view_gets_the_text_of_its_file_and_nothing_else(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;

    assert!(open_file(&workspace, "sheet.txt", &mut cx).await.is_none());
    assert!(open_file(&workspace, "big.sheet", &mut cx).await.is_none());
    assert_eq!(script.take_events(), []);

    let view = open_file(&workspace, "one.sheet", &mut cx).await.unwrap();
    let requests = std::mem::take(&mut *script.requests.lock());
    assert_eq!(
        requests
            .into_iter()
            .map(|(_, request)| request)
            .collect::<Vec<_>>(),
        [Request {
            id: "sheet".into(),
            text: Some("a file".into()),
            event: None,
        }]
    );
    let surface = view.read_with(&cx, |view, _| view.surface.clone());
    assert!(is_drawn(&surface, &mut cx));

    // Opening it again shows the same tab.
    let again = open_file(&workspace, "one.sheet", &mut cx).await.unwrap();
    assert_eq!(again, view);
    script.take_events();

    let project = workspace.read_with(&cx, |workspace, _| workspace.project().clone());
    let buffer = project
        .update(&mut cx, |project, cx| {
            let worktree_id = project.visible_worktrees(cx).next().unwrap().read(cx).id();
            project.open_buffer((worktree_id, rel_path("one.sheet")), cx)
        })
        .await
        .unwrap();
    for text in ["1", "2", "3"] {
        buffer.update(&mut cx, |buffer, cx| buffer.edit([(0..0, text)], None, cx));
        cx.run_until_parked();
    }
    cx.executor().advance_clock(REDRAW_AFTER_EDIT);
    settle(&mut cx);
    let texts: Vec<_> = std::mem::take(&mut *script.requests.lock())
        .into_iter()
        .map(|(_, request)| request.text)
        .collect();
    assert_eq!(texts, [Some("321a file".to_string())]);

    // It grew past the limit while it was open.
    buffer.update(&mut cx, |buffer, cx| {
        buffer.edit([(0..0, "x".repeat(MAX_FILE_BYTES))], None, cx)
    });
    cx.run_until_parked();
    cx.executor().advance_clock(REDRAW_AFTER_EDIT);
    settle(&mut cx);
    assert!(
        failure(&surface, &mut cx)
            .unwrap()
            .contains("larger than 1 MB")
    );
    assert_eq!(script.take_events(), []);
}

#[gpui::test]
async fn a_private_file_is_left_to_the_editor(cx: &mut TestAppContext) {
    init(cx);
    let script = register("one", cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.private_files =
                    Some(vec!["**/secret.*".to_string()].into());
            });
        });
    });
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    assert!(
        open_file(&workspace, "secret.sheet", &mut cx)
            .await
            .is_none()
    );
    assert_eq!(script.take_events(), []);
}

#[gpui::test]
async fn the_ordinary_editor_takes_the_place_of_a_file_view(cx: &mut TestAppContext) {
    init(cx);
    register("one", cx);
    let (workspace, mut cx) = open_window(path!("/project"), cx).await;
    let view = open_file(&workspace, "one.sheet", &mut cx).await.unwrap();
    view.update_in(&mut cx, |view, window, cx| view.open_as_text(window, cx));
    cx.run_until_parked();
    workspace.read_with(&cx, |workspace, cx| {
        let items: Vec<_> = workspace.items(cx).collect();
        assert_eq!(items.len(), 1);
        let editor = items[0].downcast::<editor::Editor>().unwrap();
        assert_eq!(editor.read(cx).text(cx), "a file");
    });
    assert!(open_file(&workspace, "one.sheet", &mut cx).await.is_none());
}

#[gpui::test]
async fn the_longest_suffix_wins_and_names_are_bounded(cx: &mut TestAppContext) {
    init(cx);
    let extension = |id: &str, value: serde_json::Value| {
        let mut manifest = serde_json::to_value(manifest(id)).unwrap();
        manifest
            .as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        Arc::new(Script {
            manifest: Arc::new(serde_json::from_value(manifest).unwrap()),
            executor: cx.executor(),
            requests: Mutex::default(),
            answer: Mutex::new(Box::new(|_, _| column(Vec::new()))),
            delay: Mutex::default(),
        })
    };
    let panels: serde_json::Map<_, _> = (0..50)
        .map(|index| {
            let name = "n".repeat(1000);
            (
                index.to_string(),
                json!({ "name": name, "icon": "no_such_icon" }),
            )
        })
        .collect();
    let short = extension(
        "a",
        json!({ "panels": panels, "file_views": { "ts": { "name": "TS", "suffixes": ["ts", "", "."] } } }),
    );
    let long = extension(
        "b",
        json!({ "file_views": { "dts": { "name": "\n", "suffixes": ["d.ts"] } } }),
    );
    register_again(&short, cx);
    register_again(&long, cx);
    cx.update(|cx| {
        let registry = Registry::global(cx).read(cx);
        let view = |name: &str| registry.file_view(name).map(|view| view.id.to_string());
        assert_eq!(view("main.ts"), Some("ts".into()));
        assert_eq!(view("Types.D.TS"), Some("dts".into()));
        assert_eq!(view("mats"), None);
        assert_eq!(view("other.rs"), None);
        assert_eq!(registry.file_view("a.d.ts").unwrap().name, "dts");
        let panels = registry.panels(extension::PanelSide::Right);
        assert_eq!(panels.len(), crate::registry::MAX_PANELS + 1);
        assert!(panels[0].name.chars().count() <= 65);
        assert_eq!(panels[0].icon, ui::IconName::Blocks);
    });
}
