use std::collections::HashSet;

use crate::DeviceKey;
use crate::ownership::*;

const A: OwnerId = OwnerId(1);
const B: OwnerId = OwnerId(2);
const C: OwnerId = OwnerId(3);

fn simulator(name: &str) -> DeviceKey {
    DeviceKey::Simulator(name.to_string())
}

fn avd(name: &str) -> DeviceKey {
    DeviceKey::Avd(name.to_string())
}

fn visible(owners: &[OwnerId]) -> HashSet<OwnerId> {
    owners.iter().copied().collect()
}

#[test]
fn no_devices_plan_nothing() {
    let ownership = DeviceOwnership::default();
    assert_eq!(ownership.plan_switch(&visible(&[A])), SwitchPlan::default());
}

#[test]
fn leaving_a_project_hides_its_devices_and_shows_the_new_ones() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("one"), A);
    ownership.record(avd("two"), B);

    let plan = ownership.plan_switch(&visible(&[B]));

    assert_eq!(plan.hide, vec![simulator("one")]);
    assert_eq!(plan.show, vec![avd("two")]);
}

#[test]
fn a_shared_device_stays_on_screen_in_every_project_that_used_it() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("shared"), A);
    ownership.record(simulator("shared"), B);

    assert_eq!(ownership.owner_of(&simulator("shared")), Some(B));
    for project in [A, B] {
        let plan = ownership.plan_switch(&visible(&[project]));
        assert!(plan.hide.is_empty(), "{project:?}");
        assert_eq!(plan.show, vec![simulator("shared")], "{project:?}");
        assert!(ownership.is_owned_by_any(&simulator("shared"), &visible(&[project])));
    }

    let plan = ownership.plan_switch(&visible(&[C]));
    assert_eq!(plan.hide, vec![simulator("shared")]);
    assert!(plan.show.is_empty());
    assert!(!ownership.is_owned_by_any(&simulator("shared"), &visible(&[C])));
}

#[test]
fn using_a_shared_device_again_makes_that_project_its_latest_owner() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("shared"), A);
    ownership.record(simulator("shared"), B);
    ownership.record(simulator("shared"), A);

    assert_eq!(ownership.owner_of(&simulator("shared")), Some(A));
}

#[test]
fn closing_one_of_two_projects_leaves_a_shared_device_with_the_other() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("shared"), A);
    ownership.record(simulator("shared"), B);

    assert!(ownership.release_owner(B).is_empty());

    assert_eq!(ownership.owner_of(&simulator("shared")), Some(A));
    assert_eq!(
        ownership.plan_switch(&visible(&[C])).hide,
        vec![simulator("shared")]
    );
    assert_eq!(ownership.release_owner(A), vec![simulator("shared")]);
    assert_eq!(ownership.owner_of(&simulator("shared")), None);
    assert_eq!(ownership.plan_switch(&visible(&[C])), SwitchPlan::default());
}

#[test]
fn every_visible_project_keeps_its_devices_on_screen() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("one"), A);
    ownership.record(avd("two"), B);
    ownership.record(avd("three"), C);

    let plan = ownership.plan_switch(&visible(&[A, B]));

    assert_eq!(plan.hide, vec![avd("three")]);
    assert_eq!(plan.show, vec![simulator("one"), avd("two")]);
}

#[test]
fn a_closed_project_leaves_its_devices_alone() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("one"), A);
    ownership.record(avd("two"), B);

    let released = ownership.release_owner(A);

    assert_eq!(released, vec![simulator("one")]);
    assert_eq!(ownership.owner_of(&simulator("one")), None);
    let plan = ownership.plan_switch(&visible(&[B]));
    assert!(plan.hide.is_empty());
    assert_eq!(plan.show, vec![avd("two")]);
}

#[test]
fn a_forgotten_device_is_neither_hidden_nor_shown() {
    let mut ownership = DeviceOwnership::default();
    ownership.record(simulator("one"), A);

    ownership.forget(&simulator("one"));

    assert_eq!(ownership.plan_switch(&visible(&[B])), SwitchPlan::default());
}
