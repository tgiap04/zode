use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use devices::{
    Device, DeviceKey, DeviceKind, DeviceState, FakeDeviceWindows, FakeHost, HostOs, WindowAccess,
    WindowCall, WindowError, WindowFrame, WindowTarget,
};
use fs::FakeFs;
use gpui::UpdateGlobal as _;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use workspace::dock::Panel as _;
use workspace::{MultiWorkspace, Workspace};

use crate::DevicesPanel;
use crate::device_window_coordinator::DeviceWindowCoordinator;
use crate::test_support::{self, init_test};

const FRAME: WindowFrame = WindowFrame {
    x: -1103.0,
    y: 133.0,
    width: 419.0,
    height: 898.0,
};

fn simulator(name: &str) -> Device {
    Device {
        key: DeviceKey::Simulator(format!("udid-{name}")),
        name: name.to_string(),
        kind: DeviceKind::IosSimulator,
        state: DeviceState::Running,
        detail: Some("iOS 26.4".to_string()),
        family: None,
        serial: None,
        run_id: None,
        experimental: false,
    }
}

fn target(device: &Device) -> WindowTarget {
    WindowTarget::for_device(device).expect("a simulator has a window")
}

const ADB: &str = "/sdk/platform-tools/adb";
const SERIAL: &str = "emulator-5554";

fn android_host() -> Arc<FakeHost> {
    let host = Arc::new(FakeHost::new(HostOs::MacOs));
    host.set_environment_variable("ANDROID_HOME", "/sdk");
    host.add_file(ADB, "");
    for command in ["pause", "resume"] {
        host.script_output(ADB, ["-s", SERIAL, "emu", "avd", command], 0, "OK\r\n", "");
    }
    host
}

fn emulator(avd_name: &str) -> Device {
    Device {
        key: DeviceKey::Avd(avd_name.to_string()),
        name: avd_name.replace('_', " "),
        kind: DeviceKind::AndroidEmulator,
        state: DeviceState::Running,
        detail: None,
        family: None,
        serial: Some(SERIAL.to_string()),
        run_id: Some(SERIAL.to_string()),
        experimental: false,
    }
}

fn set_devices_settings(
    cx: &mut VisualTestContext,
    update: impl FnOnce(&mut settings::DevicesPanelSettingsContent) + 'static,
) {
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                update(settings.devices_panel.get_or_insert_default())
            });
        });
    });
    cx.run_until_parked();
}

struct Rig {
    host: Arc<FakeHost>,
    windows: Arc<FakeDeviceWindows>,
    coordinator: Entity<DeviceWindowCoordinator>,
    multi_workspace: Entity<MultiWorkspace>,
    project_a: Entity<Workspace>,
    project_b: Entity<Workspace>,
}

/// One window holding project A and project B, with B active, and the fake
/// windows of `devices` on screen.
async fn rig<'a>(
    cx: &'a mut TestAppContext,
    access: WindowAccess,
    devices: &[&Device],
) -> (Rig, &'a mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/a", json!({})).await;
    fs.insert_tree("/b", json!({})).await;
    let project_a = Project::test(fs.clone(), ["/a".as_ref()], cx).await;
    let project_b = Project::test(fs, ["/b".as_ref()], cx).await;
    let windows = Arc::new(FakeDeviceWindows::new(access));
    for device in devices {
        windows.add_window(target(device), FRAME);
    }
    let host = android_host();
    let coordinator = cx.update(|cx| {
        DeviceWindowCoordinator::install(windows.clone(), host.clone(), host.clone(), cx)
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project_a, window, cx));
    let (workspace_a, workspace_b) =
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.test_enable_background_retention(cx);
            let workspace_a = multi_workspace.workspace().clone();
            let workspace_b = multi_workspace.test_add_workspace(project_b, window, cx);
            (workspace_a, workspace_b)
        });
    cx.run_until_parked();
    let rig = Rig {
        host,
        windows,
        coordinator,
        multi_workspace,
        project_a: workspace_a,
        project_b: workspace_b,
    };
    (rig, cx)
}

fn activate(rig: &Rig, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    rig.multi_workspace
        .update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx)
        });
}

fn record(rig: &Rig, device: &Device, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    rig.coordinator.update(cx, |coordinator, cx| {
        coordinator.record(device, workspace, cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_device_hides_with_its_project_and_comes_back_where_it_was(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    activate(&rig, &rig.project_a.clone(), cx);
    record(&rig, &phone, &rig.project_a, cx);
    assert_eq!(rig.windows.take_calls(), Vec::new());

    activate(&rig, &rig.project_b.clone(), cx);
    // The switch itself never waits on another process.
    assert_eq!(rig.windows.take_calls(), Vec::new());
    cx.run_until_parked();
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Hide(target(&phone))]
    );
    assert!(rig.windows.is_hidden(&target(&phone)));
    rig.coordinator.read_with(cx, |coordinator, _| {
        assert!(coordinator.is_hidden(&phone.key));
        assert_eq!(coordinator.hidden_count(), 1);
    });

    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Show(target(&phone), Some(FRAME))]
    );
    assert!(!rig.windows.is_hidden(&target(&phone)));
    rig.coordinator.read_with(cx, |coordinator, _| {
        assert_eq!(coordinator.hidden_count(), 0)
    });
}

#[gpui::test]
async fn a_device_used_by_both_projects_stays_on_screen_when_switching_between_them(
    cx: &mut TestAppContext,
) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    record(&rig, &phone, &rig.project_a, cx);
    // Project B is active, so A's device went out of sight right away.
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Hide(target(&phone))]
    );

    record(&rig, &phone, &rig.project_b, cx);
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Show(target(&phone), Some(FRAME))]
    );

    for project in [&rig.project_a, &rig.project_b, &rig.project_a] {
        activate(&rig, &project.clone(), cx);
        cx.run_until_parked();
        assert_eq!(rig.windows.take_calls(), Vec::new());
        assert!(!rig.windows.is_hidden(&target(&phone)));
        rig.coordinator.read_with(cx, |coordinator, _| {
            assert!(!coordinator.is_hidden(&phone.key));
        });
    }
}

#[gpui::test]
async fn a_device_only_the_other_project_used_still_hides(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let tablet = simulator("iPad Air");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone, &tablet]).await;
    record(&rig, &tablet, &rig.project_b, cx);
    record(&rig, &phone, &rig.project_b, cx);
    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    rig.windows.take_calls();
    record(&rig, &phone, &rig.project_a, cx);
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Show(target(&phone), Some(FRAME))]
    );

    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Show(target(&tablet), Some(FRAME))]
    );
    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Hide(target(&tablet))]
    );
    assert!(!rig.windows.is_hidden(&target(&phone)));
}

#[gpui::test]
async fn rapid_switching_settles_on_the_last_project_only(cx: &mut TestAppContext) {
    let phone_a = simulator("iPhone A");
    let phone_b = simulator("iPhone B");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone_a, &phone_b]).await;
    record(&rig, &phone_b, &rig.project_b, cx);
    activate(&rig, &rig.project_a.clone(), cx);
    record(&rig, &phone_a, &rig.project_a, cx);
    rig.windows.take_calls();

    for round in 0..20 {
        let next = if round % 2 == 0 {
            rig.project_b.clone()
        } else {
            rig.project_a.clone()
        };
        activate(&rig, &next, cx);
    }
    cx.run_until_parked();

    // Ends on project A, where it started: nothing to do at all.
    assert_eq!(rig.windows.take_calls(), Vec::new());
    assert!(!rig.windows.is_hidden(&target(&phone_a)));
    assert!(rig.windows.is_hidden(&target(&phone_b)));

    activate(&rig, &rig.project_b.clone(), cx);
    activate(&rig, &rig.project_a.clone(), cx);
    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();
    let calls = rig.windows.take_calls();
    assert_eq!(calls.len(), 2, "one hide and one show, got {calls:?}");
    assert!(rig.windows.is_hidden(&target(&phone_a)));
    assert!(!rig.windows.is_hidden(&target(&phone_b)));
}

#[gpui::test]
async fn closing_a_project_brings_its_hidden_devices_back(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    record(&rig, &phone, &rig.project_a, cx);
    assert!(rig.windows.is_hidden(&target(&phone)));

    let project_a = rig.project_a.clone();
    rig.multi_workspace
        .update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.close_workspace(&project_a, window, cx)
        })
        .await
        .expect("closing a background project succeeds");
    cx.run_until_parked();

    assert!(!rig.windows.is_hidden(&target(&phone)));
    rig.coordinator.read_with(cx, |coordinator, _| {
        assert_eq!(coordinator.hidden_count(), 0)
    });
}

#[gpui::test]
async fn a_window_that_cannot_be_told_apart_is_left_alone_and_said_so(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    rig.windows.fail(target(&phone), WindowError::Ambiguous);

    record(&rig, &phone, &rig.project_a, cx);

    rig.coordinator.read_with(cx, |coordinator, _| {
        assert!(!coordinator.is_hidden(&phone.key));
        assert_eq!(
            coordinator.error(&phone.key).map(|error| error.to_string()),
            Some(WindowError::Ambiguous.to_string())
        );
    });
}

#[gpui::test]
async fn a_device_with_no_window_of_its_own_is_quietly_skipped(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[]).await;

    record(&rig, &phone, &rig.project_a, cx);

    rig.coordinator.read_with(cx, |coordinator, _| {
        assert!(!coordinator.is_hidden(&phone.key));
        assert_eq!(coordinator.error(&phone.key), None);
    });
}

#[gpui::test]
async fn a_platform_without_window_control_is_never_asked(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Unsupported, &[&phone]).await;

    record(&rig, &phone, &rig.project_a, cx);
    activate(&rig, &rig.project_a.clone(), cx);
    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();

    assert_eq!(rig.windows.take_calls(), Vec::new());
}

#[gpui::test]
async fn a_device_shut_down_is_forgotten(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    record(&rig, &phone, &rig.project_a, cx);
    rig.windows.take_calls();

    rig.coordinator
        .update(cx, |coordinator, cx| coordinator.forget(&phone.key, cx));
    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();

    assert_eq!(rig.windows.take_calls(), Vec::new());
    rig.coordinator.read_with(cx, |coordinator, _| {
        assert_eq!(coordinator.hidden_count(), 0)
    });
}

/// The whole path from a click: Boot in project A's panel, then switching to
/// project B hides that simulator.
#[gpui::test]
async fn booting_from_a_projects_panel_ties_the_simulator_to_that_project(cx: &mut TestAppContext) {
    let devices_rig = test_support::Rig::mac_booting();
    devices_rig.script_simulator_list("Shutdown", "Shutdown");
    devices_rig.script_simulator_list("Booted", "Shutdown");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[]).await;
    activate(&rig, &rig.project_a.clone(), cx);
    let project = rig
        .project_a
        .read_with(cx, |workspace, _| workspace.project().clone());
    let workspace = rig.project_a.downgrade();
    let host = devices_rig.host.clone();
    let runner = devices_rig.runner.clone();
    let panel = cx.update(|_, cx| {
        cx.new(|cx| {
            DevicesPanel::new(
                &project,
                workspace,
                host,
                runner,
                PathBuf::from(test_support::LOG_DIR),
                cx,
            )
        })
    });
    panel.update_in(cx, |panel, window, cx| panel.set_active(true, window, cx));
    cx.run_until_parked();
    let simulator_key = DeviceKey::Simulator(test_support::SIMULATOR_A.to_string());
    let simulator_target = panel.read_with(cx, |panel, _| {
        panel
            .find_device(&simulator_key)
            .and_then(WindowTarget::for_device)
            .expect("the panel lists simulator A")
    });
    rig.windows.add_window(simulator_target.clone(), FRAME);

    panel.update(cx, |panel, cx| panel.boot_device(&simulator_key, cx));
    test_support::advance(cx, Duration::from_secs(3));
    assert_eq!(rig.windows.take_calls(), Vec::new());

    assert_eq!(
        panel.read_with(cx, |panel, cx| panel.window_status(&simulator_key, cx)),
        None
    );

    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Hide(simulator_target)]
    );
    assert_eq!(
        panel.read_with(cx, |panel, cx| panel.window_status(&simulator_key, cx)),
        Some(("Hidden — belongs to a".to_string(), false))
    );
    assert_eq!(
        panel.read_with(cx, |panel, cx| panel.hidden_device_count(cx)),
        1
    );
}

#[gpui::test]
async fn the_panel_asks_for_accessibility_only_once_a_device_follows_a_project(
    cx: &mut TestAppContext,
) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::ProcessOnly, &[&phone]).await;
    let panel = cx.update(|_, cx| {
        let project = rig.project_a.read(cx).project().clone();
        let workspace = rig.project_a.downgrade();
        let host = Arc::new(FakeHost::new(HostOs::MacOs));
        cx.new(|cx| {
            DevicesPanel::new(
                &project,
                workspace,
                host.clone(),
                host,
                PathBuf::from(test_support::LOG_DIR),
                cx,
            )
        })
    });
    assert!(!panel.read_with(cx, |panel, cx| panel.needs_window_access(cx)));

    record(&rig, &phone, &rig.project_a, cx);
    // Simulators share one process: without the permission it stays put.
    assert_eq!(
        panel.read_with(cx, |panel, cx| panel.window_status(&phone.key, cx)),
        Some((WindowError::NeedsAccess.to_string(), true))
    );
    assert!(panel.read_with(cx, |panel, cx| panel.needs_window_access(cx)));

    panel.update(cx, |panel, cx| panel.request_window_access(cx));
    cx.run_until_parked();
    assert!(
        rig.windows
            .take_calls()
            .contains(&WindowCall::RequestAccess)
    );

    rig.windows.set_access(WindowAccess::Full);
    panel.update_in(cx, |panel, window, cx| panel.set_active(true, window, cx));
    cx.run_until_parked();
    assert!(!panel.read_with(cx, |panel, cx| panel.needs_window_access(cx)));
}

#[gpui::test]
async fn turning_the_setting_off_brings_every_hidden_device_back(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone]).await;
    record(&rig, &phone, &rig.project_a, cx);
    assert!(rig.windows.is_hidden(&target(&phone)));
    rig.windows.take_calls();

    set_devices_settings(cx, |settings| settings.follow_project = Some(false));
    assert_eq!(
        rig.windows.take_calls(),
        vec![WindowCall::Show(target(&phone), Some(FRAME))]
    );

    activate(&rig, &rig.project_a.clone(), cx);
    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();
    assert_eq!(rig.windows.take_calls(), Vec::new());
}

#[gpui::test]
async fn a_hidden_emulator_is_paused_and_resumed_when_asked(cx: &mut TestAppContext) {
    let pixel = emulator("Pixel_9");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&pixel]).await;
    let pauses = |rig: &Rig, command: &str| {
        rig.host
            .invocations()
            .iter()
            .filter(|invocation| invocation.args == ["-s", SERIAL, "emu", "avd", command])
            .count()
    };

    record(&rig, &pixel, &rig.project_a, cx);
    assert!(rig.windows.is_hidden(&target(&pixel)));
    assert_eq!(pauses(&rig, "pause"), 0, "pausing is off by default");
    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    assert_eq!(pauses(&rig, "resume"), 0);

    set_devices_settings(cx, |settings| settings.pause_hidden_emulators = Some(true));
    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();
    assert_eq!(pauses(&rig, "pause"), 1);
    assert_eq!(pauses(&rig, "resume"), 0);

    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    assert_eq!(pauses(&rig, "resume"), 1);
    assert!(!rig.windows.is_hidden(&target(&pixel)));
}

/// Closing a whole Zode window ends its projects without any "removed" event;
/// their devices must not stay hidden for good once another window switches.
#[gpui::test]
async fn closing_a_whole_window_never_strands_its_devices(cx: &mut TestAppContext) {
    let phone = simulator("iPhone 17");
    let tablet = simulator("iPad");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&phone, &tablet]).await;
    // A device of this window's own project, so its switches are followed.
    record(&rig, &tablet, &rig.project_b, cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/c", json!({})).await;
    let project_c = Project::test(fs, ["/c".as_ref()], &mut cx.cx).await;
    let other_window = cx
        .cx
        .add_window(|window, cx| MultiWorkspace::test_new(project_c, window, cx));
    cx.run_until_parked();
    let workspace_c = other_window
        .read_with(&cx.cx, |multi_workspace, _| {
            multi_workspace.workspace().clone()
        })
        .expect("the second window is open");
    record(&rig, &phone, &workspace_c, cx);
    let weak_multi = workspace_c
        .read_with(cx, |workspace, _| workspace.multi_workspace().cloned())
        .expect("joined its window");
    let weak_c = workspace_c.downgrade();
    drop(workspace_c);
    rig.windows.take_calls();

    other_window
        .update(&mut cx.cx, |_, window, _| window.remove_window())
        .expect("the second window is open");
    cx.run_until_parked();
    assert!(weak_multi.upgrade().is_none() && weak_c.upgrade().is_none());
    activate(&rig, &rig.project_a.clone(), cx);
    activate(&rig, &rig.project_b.clone(), cx);
    cx.run_until_parked();

    assert!(
        !rig.windows
            .take_calls()
            .contains(&WindowCall::Hide(target(&phone))),
        "nobody could ever bring it back"
    );
    assert!(!rig.windows.is_hidden(&target(&phone)));
}

#[gpui::test]
async fn an_emulator_that_will_not_resume_says_so_and_is_tried_again(cx: &mut TestAppContext) {
    let pixel = emulator("Pixel_9");
    let (rig, cx) = rig(cx, WindowAccess::Full, &[&pixel]).await;
    let status = |rig: &Rig, cx: &mut VisualTestContext| {
        rig.coordinator
            .read_with(cx, |coordinator, _| coordinator.status(&pixel.key))
    };
    let round_trip = |rig: &Rig, cx: &mut VisualTestContext| {
        activate(rig, &rig.project_b.clone(), cx);
        cx.run_until_parked();
        activate(rig, &rig.project_a.clone(), cx);
        cx.run_until_parked();
    };
    set_devices_settings(cx, |settings| settings.pause_hidden_emulators = Some(true));
    record(&rig, &pixel, &rig.project_a, cx);
    // The fake answers in order and repeats its last answer: the scripted
    // "OK" goes first, then every resume is refused.
    rig.host.script_output(
        ADB,
        ["-s", SERIAL, "emu", "avd", "resume"],
        0,
        "KO: emulator console unavailable\r\n",
        "",
    );
    activate(&rig, &rig.project_a.clone(), cx);
    cx.run_until_parked();
    assert_eq!(status(&rig, cx), None);

    round_trip(&rig, cx);
    assert!(!rig.windows.is_hidden(&target(&pixel)));
    let refused = status(&rig, cx);
    assert!(
        refused
            .as_ref()
            .is_some_and(|(text, problem)| *problem && text.contains("still paused")),
        "{refused:?}"
    );

    rig.host
        .script_output(ADB, ["-s", SERIAL, "emu", "avd", "resume"], 0, "OK\r\n", "");
    round_trip(&rig, cx);
    round_trip(&rig, cx);
    assert_eq!(status(&rig, cx), None);
}
