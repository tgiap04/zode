//! An open a device started holds its device's one slot until it is done,
//! whatever happens to the session that asked or to the answer.

use remote_relay_protocol::error_code;

use super::{
    open_requests::{agent_open, agent_tabs},
    session_requests::{Folder, greeted, only_error, request_errors, window, worktree_id_of},
    *,
};
use crate::file_browse::REQUEST_DEADLINE;

#[gpui::test]
async fn hanging_up_does_not_free_the_slot_of_an_open_still_running(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);
    let release = rig.host.update(cx, |host, _| host.stall_opens());

    connected.send(&browser, &agent_open(1, &wanted, "claude"));
    cx.run_until_parked();
    browser.client.close(connected.session_id);
    cx.run_until_parked();
    let mut again = open_session(&rig, &browser, &mut cx.cx);
    again.send(&browser, &hello(1));
    cx.run_until_parked();
    again.controls(&browser);

    again.send(&browser, &agent_open(2, &wanted, "claude"));
    cx.run_until_parked();
    assert_eq!(
        only_error(&again.controls(&browser)),
        (error_code::RATE_LIMITED, 2),
        "the first is still being opened"
    );

    release.send(()).ok();
    cx.run_until_parked();
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 1, "the first arrived");
    again.send(&browser, &agent_open(3, &wanted, "claude"));
    cx.run_until_parked();
    assert!(request_errors(&again.controls(&browser)).is_empty());
    assert_eq!(agent_tabs(&workspaces[0], cx).len(), 2);
}

#[gpui::test]
async fn an_open_that_stalls_past_its_answer_does_not_let_more_stack_up(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);
    let release = rig.host.update(cx, |host, _| host.stall_opens());

    connected.send(&browser, &agent_open(1, &wanted, "claude"));
    cx.run_until_parked();
    cx.executor().advance_clock(REQUEST_DEADLINE);
    cx.run_until_parked();
    assert_eq!(
        only_error(&connected.controls(&browser)),
        (error_code::INTERNAL, 1),
        "the device is told it took too long"
    );
    for request_id in 2..5 {
        connected.send(&browser, &agent_open(request_id, &wanted, "claude"));
        cx.run_until_parked();
        assert_eq!(
            only_error(&connected.controls(&browser)),
            (error_code::RATE_LIMITED, request_id),
            "the first still holds the slot"
        );
    }

    release.send(()).ok();
    cx.run_until_parked();
    assert_eq!(
        agent_tabs(&workspaces[0], cx).len(),
        1,
        "only the one that was let in"
    );
    connected.send(&browser, &agent_open(5, &wanted, "claude"));
    cx.run_until_parked();
    assert!(request_errors(&connected.controls(&browser)).is_empty());
}

/// The second open arrives at every step between the first being let go and
/// its answer being sent, including after the first is done but before its
/// answer goes out; whenever it lands, the first is still answered.
#[gpui::test]
async fn a_second_open_never_swallows_the_answer_to_the_first(cx: &mut TestAppContext) {
    let (rig, browser, mut connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    let wanted = worktree_id_of(&workspaces[0], cx);

    let mut request_id = 0;
    for steps in 0..40 {
        let release = rig.host.update(cx, |host, _| host.stall_opens());
        request_id += 2;
        let first = request_id - 1;
        connected.send(&browser, &agent_open(first, &wanted, "claude"));
        cx.run_until_parked();
        release.send(()).ok();
        for _ in 0..steps {
            cx.executor().tick();
        }
        connected.send(&browser, &agent_open(request_id, &wanted, "claude"));
        cx.run_until_parked();

        let controls = connected.controls(&browser);
        let answered: Vec<u32> = controls
            .iter()
            .filter_map(|control| match control {
                Control::AgentOpened { request_id, .. }
                | Control::Error {
                    request_id: Some(request_id),
                    ..
                } => Some(*request_id),
                _ => None,
            })
            .collect();
        assert!(
            answered.contains(&first),
            "after {steps} steps the first was not answered: {controls:?}"
        );
        assert!(
            answered.contains(&request_id),
            "after {steps} steps the second was not answered: {controls:?}"
        );
        cx.executor()
            .advance_clock(crate::hosting::open::OPEN_WINDOW);
        cx.run_until_parked();
    }
}
