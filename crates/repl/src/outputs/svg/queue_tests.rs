use std::cell::RefCell;
use std::rc::Rc;

use gpui::TestAppContext;
use parking_lot::Mutex as SyncMutex;

use super::*;

/// Asks the app's queue for a job that takes this long, and gives its result.
/// The job notes when it starts and when it ends.
fn ask(
    name: &'static str,
    duration: Duration,
    events: &Arc<SyncMutex<Vec<String>>>,
    cx: &mut TestAppContext,
) -> Rc<RefCell<Option<Option<&'static str>>>> {
    let events = events.clone();
    let answer = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        let executor = cx.background_executor().clone();
        let job = {
            let executor = executor.clone();
            async move {
                events.lock().push(format!("{name} starts"));
                executor.timer(duration).await;
                events.lock().push(format!("{name} ends"));
                name
            }
        };
        let running = SvgQueue::of_app(cx).run(executor, job);
        let answer = answer.clone();
        cx.spawn(async move |_| {
            let result = running.await;
            *answer.borrow_mut() = Some(result);
        })
        .detach();
    });
    answer
}

fn wait(seconds: u64, cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

#[gpui::test(iterations = 10)]
async fn test_two_svgs_are_never_drawn_at_once(cx: &mut TestAppContext) {
    let events = Arc::default();
    let first = ask("first", Duration::from_secs(5), &events, cx);
    cx.run_until_parked();
    let second = ask("second", Duration::from_secs(1), &events, cx);
    cx.run_until_parked();
    assert_eq!(*events.lock(), ["first starts"]);

    wait(5, cx);
    assert_eq!(
        *events.lock(),
        ["first starts", "first ends", "second starts"]
    );

    wait(1, cx);
    assert_eq!(*first.borrow(), Some(Some("first")));
    assert_eq!(*second.borrow(), Some(Some("second")));
}

#[gpui::test(iterations = 10)]
async fn test_an_svg_that_takes_too_long_is_given_up_but_keeps_its_turn(cx: &mut TestAppContext) {
    let events = Arc::default();
    let slow = ask("slow", Duration::from_secs(30), &events, cx);
    cx.run_until_parked();
    let next = ask("next", Duration::from_secs(1), &events, cx);

    wait(9, cx);
    assert_eq!(*slow.borrow(), None);
    wait(1, cx);
    assert_eq!(*slow.borrow(), Some(None));
    // Waiting for a turn is not taking too long.
    wait(10, cx);
    assert_eq!(*events.lock(), ["slow starts"]);
    assert_eq!(*next.borrow(), None);

    wait(10, cx);
    wait(1, cx);
    assert_eq!(*next.borrow(), Some(Some("next")));
}

#[test]
fn test_a_canvas_is_charged_in_full_until_it_is_dropped() {
    let budget = SvgQueue::with_budget(2 * 16 * 16 * 4).budget;
    let first = budget.take((16, 16));
    assert!(first.is_some());
    assert!(budget.take((16, 17)).is_none(), "one row too many");
    let second = budget.take((16, 16));
    assert!(second.is_some());
    assert!(budget.take((1, 1)).is_none(), "nothing is left");
    drop(first);
    assert!(budget.take((16, 16)).is_some());
}
