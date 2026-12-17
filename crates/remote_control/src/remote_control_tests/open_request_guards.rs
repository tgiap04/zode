//! What keeps a device from opening too much, or in the way: the per-device
//! limits, the tab the person at the screen is in, a notice only for what was
//! opened, and an open that outlives the device hanging up.

use gpui::Focusable as _;
use remote_relay_protocol::error_code;

use super::{
    open_requests::{
        add_terminal_panels, agent_open, agent_tabs, open_toasts, panel_terminals, terminal_open,
    },
    session_requests::{
        Folder, controls_of, greeted, only_error, request_errors, window, worktree_id_of,
    },
    *,
};
use crate::hosting::open::{MAX_OPENS_PER_WINDOW, OPEN_WINDOW};

#[gpui::test]
async fn one_device_opens_one_thing_at_a_time_across_all_its_sessions(cx: &mut TestAppContext) {
    let (rig, browser, mut first) = greeted(cx).await;
    let mut second = open_session(&rig, &browser, cx);
    second.send(&browser, &hello(1));
    cx.run_until_parked();
    controls_of(&browser, &mut [&mut first, &mut second]);
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    first.send(&browser, &agent_open(1, &wanted, "claude"));
    second.send(&browser, &agent_open(2, &wanted, "claude"));
    cx.run_until_parked();
    let [from_first, from_second] = &controls_of(&browser, &mut [&mut first, &mut second])[..]
    else {
        panic!("two connections");
    };
    assert!(request_errors(from_first).is_empty(), "{from_first:?}");
    assert_eq!(
        request_errors(from_second),
        [(error_code::RATE_LIMITED, 2)],
        "the device is already having one opened, on another connection"
    );
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 1);
}

#[gpui::test]
async fn ten_opens_a_minute_per_device_and_reconnecting_does_not_reset_the_count(
    cx: &mut TestAppContext,
) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    for request_id in 0..MAX_OPENS_PER_WINDOW as u32 {
        connected.send(&browser, &agent_open(request_id, &wanted, "codex"));
        cx.run_until_parked();
        let controls = connected.controls(&browser);
        assert!(
            request_errors(&controls).is_empty(),
            "{request_id}: {controls:?}"
        );
    }
    connected.send(&browser, &agent_open(10, &wanted, "codex"));
    cx.run_until_parked();
    assert_eq!(
        only_error(&connected.controls(&browser)),
        (error_code::RATE_LIMITED, 10)
    );

    browser.client.close(connected.session_id);
    cx.run_until_parked();
    let mut again = open_session(&rig, &browser, &mut cx.cx);
    again.send(&browser, &hello(1));
    cx.run_until_parked();
    again.controls(&browser);
    again.send(&browser, &agent_open(11, &wanted, "codex"));
    cx.run_until_parked();
    assert_eq!(
        request_errors(&again.controls(&browser)),
        [(error_code::RATE_LIMITED, 11)],
        "the count belongs to the device, not to the connection"
    );

    cx.executor().advance_clock(OPEN_WINDOW);
    again.send(&browser, &agent_open(12, &wanted, "codex"));
    cx.run_until_parked();
    assert!(request_errors(&again.controls(&browser)).is_empty());
    assert_eq!(
        agent_tabs(&workspaces[0], cx).len(),
        MAX_OPENS_PER_WINDOW + 1
    );
}

#[gpui::test]
async fn nothing_is_announced_on_screen_when_nothing_could_be_opened(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    // No terminal panel in this workspace, so no terminal can be opened in it.
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    connected.send(&browser, &terminal_open(1, &wanted));
    cx.run_until_parked();
    assert_eq!(
        only_error(&connected.controls(&browser)).1,
        1,
        "the open is refused"
    );
    assert_eq!(open_toasts(&workspaces[0], cx), 0);
}

#[gpui::test]
async fn a_new_agent_tab_leaves_the_tab_the_person_is_in_in_front_and_focused(
    cx: &mut TestAppContext,
) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);
    let typing_in = workspaces[0].update_in(cx, |workspace, window, cx| {
        let item = cx.new(workspace::item::test::TestItem::new);
        workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
        item
    });
    cx.run_until_parked();

    connected.send(&browser, &agent_open(1, &wanted, "claude"));
    cx.run_until_parked();
    assert!(request_errors(&connected.controls(&browser)).is_empty());
    let tab = agent_tabs(&workspaces[0], cx).pop().expect("a tab");
    let in_front = workspaces[0].update(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .map(|item| item.item_id())
    });
    assert_eq!(in_front, Some(typing_in.entity_id()), "still in front");
    cx.update(|window, cx| {
        assert!(!tab.focus_handle(cx).contains_focused(window, cx));
        assert!(
            typing_in.focus_handle(cx).is_focused(window),
            "still focused"
        );
    });
}

/// A device that hangs up while its terminal is starting does not leave the
/// panel counting a terminal that never arrives, which would keep it from
/// starting one of its own when opened empty: the terminal still opens, and
/// is announced.
#[gpui::test]
async fn a_terminal_still_opens_when_the_device_hangs_up_while_it_starts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    add_terminal_panels(&workspaces, cx);
    let wanted = worktree_id_of(&workspaces[0], cx);

    connected.send(&browser, &terminal_open(1, &wanted));
    browser.client.close(connected.session_id);
    cx.run_until_parked();
    for _ in 0..200 {
        if !panel_terminals(&workspaces[0], cx).is_empty() {
            break;
        }
        cx.background_executor
            .timer(std::time::Duration::from_millis(10))
            .await;
        cx.run_until_parked();
    }

    let pending = workspaces[0].read_with(cx, |workspace, cx| {
        let panel = workspace
            .panel::<terminal_view::terminal_panel::TerminalPanel>(cx)
            .expect("a panel");
        panel.read(cx).pending_terminals()
    });
    assert_eq!(pending, 0, "nothing is left counted as starting");
    assert_eq!(panel_terminals(&workspaces[0], cx).len(), 1);
    assert_eq!(open_toasts(&workspaces[0], cx), 1, "and it is announced");
}

/// With nothing open in the pane, there is no tab to keep in front: the new
/// one is made the active tab the usual way, still without the focus.
#[gpui::test]
async fn a_new_agent_tab_in_an_empty_pane_is_activated_without_the_focus(cx: &mut TestAppContext) {
    let (_rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);
    let pane = workspaces[0].read_with(cx, |workspace, _| workspace.active_pane().clone());
    assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);
    let activations = std::rc::Rc::new(std::cell::Cell::new(0));
    let _counting = cx.update(|_, cx| {
        let activations = activations.clone();
        cx.subscribe(&pane, move |_, event: &workspace::pane::Event, _| {
            if matches!(event, workspace::pane::Event::ActivateItem { .. }) {
                activations.set(activations.get() + 1);
            }
        })
    });

    connected.send(&browser, &agent_open(1, &wanted, "claude"));
    cx.run_until_parked();
    assert!(request_errors(&connected.controls(&browser)).is_empty());
    let tab = agent_tabs(&workspaces[0], cx).pop().expect("a tab");
    assert!(activations.get() > 0, "the tab was activated");
    let active = workspaces[0].update(cx, |workspace, cx| {
        workspace.active_item(cx).map(|item| item.item_id())
    });
    assert_eq!(active, Some(tab.entity_id()));
    cx.update(|window, cx| assert!(!tab.focus_handle(cx).contains_focused(window, cx)));
}
