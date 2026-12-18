use super::{
    agent_tabs::{AgentTabs, web_address},
    tools,
};
use crate::{
    BrowserView,
    browser_view_tests::{add_tab, init_test, test_workspace},
    page_view::{PageEvent, fake::FakePageLog},
};
use context_server::listener::{McpServerTool, ToolResponse};
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, VisualContext as _, VisualTestContext,
};
use serde_json::json;
use std::{cell::RefCell, rc::Rc, time::Duration};
use workspace::Workspace;

fn agent_tabs(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> AgentTabs {
    AgentTabs::new(cx.window_handle(), workspace.downgrade())
}

/// Runs a tool the way the server does, letting pages settle on the way.
async fn call<T: McpServerTool + Clone + 'static>(
    tool: T,
    input: serde_json::Value,
    cx: &mut VisualTestContext,
) -> anyhow::Result<String> {
    let input: T::Input = serde_json::from_value(input).unwrap();
    let task = cx.update(|_, cx| cx.spawn(async move |cx| tool.run(input, cx).await));
    for _ in 0..40 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    cx.run_until_parked();
    let response: ToolResponse<T::Output> = task.await?;
    Ok(response
        .content
        .iter()
        .filter_map(|content| content.text())
        .collect::<Vec<_>>()
        .join("\n"))
}

/// What a page script answers, as WebView2 hands it back: a JSON string
/// holding the script's own JSON.
fn reply(log: &Rc<RefCell<FakePageLog>>, answer: serde_json::Value) {
    let script_answer = serde_json::to_string(&answer).unwrap();
    log.borrow_mut()
        .script_replies
        .push_back(serde_json::to_string(&script_answer).unwrap());
}

fn browser_tabs(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<BrowserView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .panes()
            .iter()
            .flat_map(|pane| {
                pane.read(cx)
                    .items_of_type::<BrowserView>()
                    .collect::<Vec<_>>()
            })
            .collect()
    })
}

#[gpui::test]
async fn an_agents_first_page_opens_beside_it_and_later_ones_reuse_its_tab(
    cx: &mut TestAppContext,
) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    let panes_before = workspace.read_with(cx, |workspace, _| workspace.panes().len());

    let first = call(
        tools::Open(tabs.clone()),
        json!({ "url": "localhost:3000" }),
        cx,
    )
    .await;
    assert!(first.unwrap().contains("URL: http://localhost:3000"));
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        panes_before + 1,
        "the first tab gets a pane of its own beside the agent"
    );

    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://example.com/next" }),
        cx,
    )
    .await
    .unwrap();
    let opened = browser_tabs(&workspace, cx);
    assert_eq!(opened.len(), 1, "a later page loads in the same tab");
    assert_eq!(
        opened[0].read_with(cx, |tab, _| tab.url().to_string()),
        "https://example.com/next"
    );
    assert_eq!(
        log.borrow().loaded.last().map(String::as_str),
        Some("https://example.com/next")
    );
}

#[gpui::test]
async fn a_new_tab_joins_the_pane_of_the_agents_last_one(cx: &mut TestAppContext) {
    init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);

    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    let panes = workspace.read_with(cx, |workspace, _| workspace.panes().len());
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://b.test", "new_tab": true }),
        cx,
    )
    .await
    .unwrap();

    assert_eq!(browser_tabs(&workspace, cx).len(), 2);
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        panes
    );
    let current = tabs.current().unwrap();
    assert_eq!(
        current.read_with(cx, |tab, _| tab.url().to_string()),
        "https://b.test"
    );
}

#[gpui::test]
async fn an_agent_never_reaches_a_tab_it_did_not_open(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "https://mail.example.com", cx);
    let tabs = agent_tabs(&workspace, cx);

    let error = call(tools::Snapshot(tabs.clone()), json!({}), cx)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("browser_open"), "{error}");
    assert!(
        log.borrow().scripts.is_empty(),
        "no script ran in the person's tab"
    );
}

#[test]
fn an_agent_opens_only_web_pages() {
    assert_eq!(
        web_address("localhost:5173/app").unwrap(),
        "http://localhost:5173/app"
    );
    assert_eq!(
        web_address("https://example.com").unwrap(),
        "https://example.com"
    );
    assert_eq!(web_address("about:blank").unwrap(), "about:blank");
    assert!(web_address("file:///C:/Users/me/.ssh/id_ed25519").is_err());
    assert!(web_address("view-source:https://example.com").is_err());
    assert!(web_address("  ").is_err());
}

#[gpui::test]
async fn a_load_that_starts_is_waited_for_until_it_ends(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    let events = log.borrow().events.clone().unwrap();
    reply(&log, json!({ "ok": true }));

    let tool = tools::PressKey(tabs.clone());
    let input = serde_json::from_value(json!({ "key": "Enter" })).unwrap();
    let task = cx.update(|_, cx| cx.spawn(async move |cx| tool.run(input, cx).await));
    cx.run_until_parked();
    events.send(PageEvent::LoadStarted);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert!(!task.is_ready(), "the answer waits while the page loads");

    events.send(PageEvent::TitleChanged("Signed in".into()));
    events.send(PageEvent::LoadFinished);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    let answer = task.await.unwrap();

    let text = answer.content[0].text().unwrap();
    assert!(text.contains("Title: Signed in"), "{text}");
}

#[gpui::test]
async fn a_snapshot_lists_the_page_with_its_refs(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    reply(
        &log,
        json!({
            "url": "https://a.test/",
            "title": "Sign in",
            "text": "heading \"Sign in\" [level=1]\ntextbox \"Email\" [ref=e1] value=\"\"",
            "truncated": true,
        }),
    );

    let snapshot = call(tools::Snapshot(tabs.clone()), json!({}), cx)
        .await
        .unwrap();

    assert!(snapshot.starts_with("URL: https://a.test/\nTitle: Sign in\n\nheading"));
    assert!(snapshot.contains("[ref=e1]"));
    assert!(snapshot.ends_with("this is its first part."));
}

#[gpui::test]
async fn a_click_on_a_ref_the_page_lost_asks_for_a_fresh_snapshot(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    reply(&log, json!({ "error": "missing" }));

    let error = call(tools::Click(tabs.clone()), json!({ "ref": "e7" }), cx)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("browser_snapshot"), "{error}");
}

#[gpui::test]
async fn a_ref_that_is_not_one_never_reaches_the_page(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    let scripts_before = log.borrow().scripts.len();

    let error = call(
        tools::Type(tabs.clone()),
        json!({ "ref": "e1\"],script", "text": "x" }),
        cx,
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("not a ref"), "{error}");
    assert_eq!(log.borrow().scripts.len(), scripts_before);
}

#[gpui::test]
async fn eval_answers_with_what_the_script_resolved_to(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    reply(&log, json!({ "started": true }));
    reply(&log, json!({ "ok": "{\"count\":3}" }));
    let eval = tools::Eval {
        tabs: tabs.clone(),
        next_id: Rc::default(),
    };

    let answer = call(
        eval,
        json!({ "expression": "await fetch('/api').then(r => r.json())" }),
        cx,
    );

    assert_eq!(answer.await.unwrap(), "{\"count\":3}");
}

#[gpui::test]
async fn closing_the_agents_tab_makes_its_previous_one_current(cx: &mut TestAppContext) {
    init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://b.test", "new_tab": true }),
        cx,
    )
    .await
    .unwrap();

    call(tools::Close(tabs.clone()), json!({}), cx)
        .await
        .unwrap();

    let current = tabs.current().unwrap();
    assert_eq!(
        current.read_with(cx, |tab, _| tab.url().to_string()),
        "https://a.test"
    );
    assert_eq!(browser_tabs(&workspace, cx).len(), 1);
}

#[gpui::test]
async fn opening_a_page_leaves_the_keyboard_where_the_person_had_it(cx: &mut TestAppContext) {
    init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        let handle = workspace.active_pane().focus_handle(cx);
        window.focus(&handle, cx);
    });
    cx.run_until_parked();
    let typing_in = cx.update(|window, cx| window.focused(cx));
    assert!(typing_in.is_some());

    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();

    let focused = cx.update(|window, cx| window.focused(cx));
    assert_eq!(
        focused, typing_in,
        "an agent's page must not take the keys the person is typing"
    );
}

#[gpui::test]
async fn a_tab_the_person_moved_away_from_comes_back_for_the_agent(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    let agent_tab = tabs.current().unwrap();
    // The person opens another tab over it, and the hidden page is unloaded.
    workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace
            .panes()
            .iter()
            .find(|pane| pane.read(cx).index_for_item(&agent_tab).is_some())
            .unwrap()
            .clone();
        let other = cx.new(|cx| BrowserView::new("https://mail.test".into(), 1.0, window, cx));
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(other), true, true, None, window, cx)
        });
    });
    cx.run_until_parked();
    agent_tab.update(cx, |tab, cx| tab.release_page(cx));
    assert!(!agent_tab.read_with(cx, |tab, _| tab.has_live_page()));
    reply(
        &log,
        json!({ "url": "https://a.test/", "title": "A", "text": "heading \"A\"", "truncated": false }),
    );

    let snapshot = call(tools::Snapshot(tabs.clone()), json!({}), cx).await;

    assert!(snapshot.unwrap().contains("heading \"A\""));
}

#[gpui::test]
async fn a_page_that_never_answers_fails_the_call_instead_of_hanging_it(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let tabs = agent_tabs(&workspace, cx);
    call(
        tools::Open(tabs.clone()),
        json!({ "url": "https://a.test" }),
        cx,
    )
    .await
    .unwrap();
    log.borrow_mut().scripts_hang = true;

    let input = serde_json::from_value(json!({})).unwrap();
    let tool = tools::Snapshot(tabs.clone());
    let task = cx.update(|_, cx| cx.spawn(async move |cx| tool.run(input, cx).await));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    let error = task.await.err().expect("the call ends with an error");

    assert!(error.to_string().contains("within 30 seconds"), "{error}");
}

#[test]
fn only_reading_tools_tell_the_client_they_change_nothing() {
    let read = super::tools::annotations("Read the page", true);
    let act = super::tools::annotations("Click", false);
    assert_eq!(read.destructive_hint, Some(false));
    assert_eq!(
        act.destructive_hint,
        Some(true),
        "clients that ask before a destructive call must ask before a click on a signed-in page"
    );
}
