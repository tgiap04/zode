use futures::FutureExt as _;

use super::*;

fn commit(message: &str) -> WorkspaceChange {
    WorkspaceChange::Commit {
        message: message.to_string(),
        staged_version: "s1".into(),
    }
}

fn start(ledger: &mut WriteLedger, device: &str, operation: &str) -> oneshot::Sender<WriteOutcome> {
    start_in("work", ledger, device, operation).finished
}

fn start_in(place: &str, ledger: &mut WriteLedger, device: &str, operation: &str) -> Started {
    match ledger.admit(device, operation, Ok(place.into()), "1", &commit(operation)) {
        Ok(Admission::Start(started)) => started,
        Ok(Admission::AlreadyAsked) => panic!("{operation} was never asked for"),
        Err(error) => panic!("{operation}: {error:?}"),
    }
}

fn refusal(admission: Result<Admission, BrowseError>) -> &'static str {
    match admission {
        Err(error) => error.code,
        Ok(_) => panic!("it was let in"),
    }
}

fn outcome(ledger: &WriteLedger, device: &str, operation: &str) -> Option<WriteOutcome> {
    ledger
        .outcome(device, operation)
        .expect("it is remembered")
        .now_or_never()
}

#[test]
fn a_change_sent_again_is_not_started_again_while_it_runs_or_once_it_is_done() {
    let mut ledger = WriteLedger::default();
    let finished = start(&mut ledger, "phone", "one");
    assert!(matches!(
        ledger.admit("phone", "one", Ok("work".into()), "1", &commit("one")),
        Ok(Admission::AlreadyAsked)
    ));
    assert_eq!(outcome(&ledger, "phone", "one"), None, "still running");

    finished.send(Ok(Some("v2".into()))).expect("is waited for");
    assert!(matches!(
        ledger.admit("phone", "one", Ok("work".into()), "1", &commit("one")),
        Ok(Admission::AlreadyAsked)
    ));
    assert_eq!(
        outcome(&ledger, "phone", "one"),
        Some(Ok(Some("v2".into())))
    );
}

#[test]
fn a_change_that_failed_is_not_tried_again_under_its_name() {
    let mut ledger = WriteLedger::default();
    let error = BrowseError::new(workspace_error::REFUSED, "a hook said no");
    start(&mut ledger, "phone", "one")
        .send(Err(error.clone()))
        .expect("is waited for");
    assert!(matches!(
        ledger.admit("phone", "one", Ok("work".into()), "1", &commit("one")),
        Ok(Admission::AlreadyAsked)
    ));
    assert_eq!(outcome(&ledger, "phone", "one"), Some(Err(error)));
}

#[test]
fn another_change_under_a_name_already_given_is_refused() {
    let mut ledger = WriteLedger::default();
    start(&mut ledger, "phone", "one").send(Ok(None)).ok();
    for (root, message) in [("1", "another"), ("2", "one")] {
        assert_eq!(
            refusal(ledger.admit("phone", "one", Ok("work".into()), root, &commit(message))),
            error_code::MALFORMED
        );
    }
}

#[test]
fn a_device_has_one_change_made_at_a_time_and_holds_up_no_other_device() {
    let mut ledger = WriteLedger::default();
    let first = start(&mut ledger, "phone", "one");
    assert_eq!(
        refusal(ledger.admit("phone", "two", Ok("work".into()), "1", &commit("two"))),
        workspace_error::BUSY
    );
    assert!(
        ledger.outcome("phone", "two").is_none(),
        "what was refused is not remembered, so it may be asked for again"
    );
    start(&mut ledger, "tablet", "one");
    first.send(Ok(None)).ok();
    start(&mut ledger, "phone", "two");
}

#[test]
fn a_change_whose_maker_went_away_is_unconfirmed_and_frees_the_device() {
    let mut ledger = WriteLedger::default();
    drop(start(&mut ledger, "phone", "one"));
    assert_eq!(
        outcome(&ledger, "phone", "one")
            .expect("it is over")
            .expect_err("nobody can tell")
            .code,
        workspace_error::UNCONFIRMED
    );
    start(&mut ledger, "phone", "two");
}

#[test]
fn only_so_many_are_remembered_and_one_device_learns_nothing_of_another() {
    let mut ledger = WriteLedger::default();
    for index in 0..=MAX_REMEMBERED_WRITES {
        start(&mut ledger, "phone", &format!("operation {index}"))
            .send(Ok(None))
            .ok();
    }
    assert!(ledger.outcome("phone", "operation 0").is_none());
    assert!(ledger.outcome("phone", "operation 1").is_some());
    assert!(ledger.outcome("tablet", "operation 1").is_none());
}

#[test]
fn a_change_to_what_is_not_open_is_remembered_only_if_it_was_before() {
    let mut ledger = WriteLedger::default();
    let gone = || Err(BrowseError::not_found());
    assert_eq!(
        refusal(ledger.admit("phone", "one", gone(), "1", &commit("one"))),
        error_code::NOT_FOUND
    );
    assert!(ledger.outcome("phone", "one").is_none());

    start(&mut ledger, "phone", "one").send(Ok(None)).ok();
    assert!(
        matches!(
            ledger.admit("phone", "one", gone(), "1", &commit("one")),
            Ok(Admission::AlreadyAsked)
        ),
        "its folder has been closed since"
    );
}

#[test]
fn a_change_needs_a_name_of_a_sane_length() {
    let mut ledger = WriteLedger::default();
    for operation in [String::new(), "x".repeat(MAX_OPERATION_LEN + 1)] {
        assert_eq!(
            refusal(ledger.admit("phone", &operation, Ok("work".into()), "1", &commit("m"))),
            error_code::MALFORMED
        );
    }
}

#[test]
fn a_change_in_one_repository_does_not_hold_up_one_in_another() {
    let mut ledger = WriteLedger::default();
    let _running = start_in("work", &mut ledger, "phone", "one");
    let _elsewhere = start_in("another", &mut ledger, "phone", "two");
    assert_eq!(
        refusal(ledger.admit(
            "phone",
            "three",
            Ok("another".into()),
            "2",
            &commit("three")
        )),
        workspace_error::BUSY
    );
}

#[test]
fn one_that_is_running_is_never_forgotten_for_the_newer_ones() {
    let mut ledger = WriteLedger::default();
    let running = start_in("slow", &mut ledger, "phone", "slow");
    for index in 0..=MAX_REMEMBERED_WRITES {
        start(&mut ledger, "phone", &format!("operation {index}"))
            .send(Ok(None))
            .ok();
    }
    assert!(ledger.outcome("phone", "operation 0").is_none());
    assert_eq!(outcome(&ledger, "phone", "slow"), None);
    running.finished.send(Ok(None)).ok();
    assert_eq!(outcome(&ledger, "phone", "slow"), Some(Ok(None)));
}

/// Carries `started` out as something that never ends by itself, and gives
/// what is dropped when it is ended.
fn never_ending(
    started: Started,
    deadline: oneshot::Receiver<()>,
) -> (impl Future<Output = ()> + Unpin, oneshot::Receiver<()>) {
    let (held, is_dropped) = oneshot::channel::<()>();
    let making = async move {
        let _held = held;
        std::future::pending().await
    };
    let deadline = deadline.map(|_| ());
    (Box::pin(started.carry_out(making, deadline)), is_dropped)
}

#[test]
fn a_change_ends_when_it_is_stopped_or_too_late_and_nobody_can_say_what_it_did() {
    for is_stopped in [true, false] {
        let mut ledger = WriteLedger::default();
        let started = start_in("work", &mut ledger, "phone", "one");
        let (too_late, deadline) = oneshot::channel();
        let (mut running, mut is_dropped) = never_ending(started, deadline);
        assert_eq!((&mut running).now_or_never(), None);
        ledger.stop("tablet", "one");
        ledger.stop("phone", "two");
        assert_eq!((&mut running).now_or_never(), None, "neither names it");
        if is_stopped {
            ledger.stop("phone", "one");
        } else {
            too_late.send(()).expect("is waited for");
        }
        assert_eq!(running.now_or_never(), Some(()));
        assert!(is_dropped.try_recv().is_err(), "what made it was ended");
        let error = outcome(&ledger, "phone", "one")
            .expect("it is over")
            .expect_err("nobody can tell");
        assert_eq!(error.code, workspace_error::UNCONFIRMED);
        start(&mut ledger, "phone", "two");
    }
}

#[test]
fn a_change_ends_with_the_ledger_and_with_its_device() {
    let mut ledger = WriteLedger::default();
    let started = start_in("work", &mut ledger, "phone", "one");
    let (_too_late, deadline) = oneshot::channel();
    let (mut running, mut is_dropped) = never_ending(started, deadline);
    assert_eq!((&mut running).now_or_never(), None);
    drop(ledger);
    assert_eq!(
        running.now_or_never(),
        Some(()),
        "nobody could stop it any more"
    );
    assert!(is_dropped.try_recv().is_err(), "what made it was ended");

    let mut ledger = WriteLedger::default();
    let started = start_in("work", &mut ledger, "phone", "one");
    let (_too_late, deadline) = oneshot::channel();
    let (mut running, _) = never_ending(started, deadline);
    ledger.forget(|device| device == "tablet");
    assert_eq!((&mut running).now_or_never(), None);
    ledger.forget(|device| device == "phone");
    assert_eq!(running.now_or_never(), Some(()));
    assert!(ledger.outcome("phone", "one").is_none());
}

#[test]
fn a_change_told_to_stop_before_it_started_is_never_begun() {
    for is_ledger_gone in [false, true] {
        let mut ledger = WriteLedger::default();
        let started = start_in("work", &mut ledger, "phone", "one");
        if is_ledger_gone {
            drop(ledger);
        } else {
            ledger.stop("phone", "one");
        }
        let mut is_begun = false;
        let making = async {
            is_begun = true;
            Ok(None)
        };
        assert_eq!(
            started
                .carry_out(making, std::future::pending())
                .now_or_never(),
            Some(())
        );
        assert!(!is_begun, "the ledger is gone: {is_ledger_gone}");
    }
}

#[test]
fn stopping_everything_keeps_others_out_until_each_has_stopped() {
    let mut ledger = WriteLedger::default();
    start(&mut ledger, "phone", "done")
        .send(Ok(Some("v2".into())))
        .expect("is waited for");
    let phone = start_in("work", &mut ledger, "phone", "one");
    let tablet = start_in("work", &mut ledger, "tablet", "one");
    let (_phone_deadline, deadline) = oneshot::channel();
    let (mut phone, _) = never_ending(phone, deadline);
    let (_tablet_deadline, deadline) = oneshot::channel();
    let (mut tablet, _) = never_ending(tablet, deadline);

    ledger.stop_all();
    assert_eq!(
        refusal(ledger.admit("phone", "two", Ok("work".into()), "1", &commit("two"))),
        workspace_error::BUSY,
        "the first has yet to stop"
    );
    assert_eq!((&mut phone).now_or_never(), Some(()));
    assert_eq!((&mut tablet).now_or_never(), Some(()));
    for device in ["phone", "tablet"] {
        let error = outcome(&ledger, device, "one")
            .expect("it is over")
            .expect_err("nobody can tell");
        assert_eq!(error.code, workspace_error::UNCONFIRMED);
    }
    assert_eq!(
        outcome(&ledger, "phone", "done"),
        Some(Ok(Some("v2".into()))),
        "one that had finished is as it was"
    );
    start(&mut ledger, "phone", "two");
}
