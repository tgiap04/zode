use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::ToolResponseContent,
};
use devices::{DeviceKey, HostSystem, ToolRunner};
use fs::Fs as _;
use gpui::{Entity, Modifiers, Task, TestAppContext, UpdateGlobal as _, VisualTestContext};
use settings::SettingsStore;
use workspace::{AgentDeviceTab, AgentDeviceTools, Workspace};

use crate::agent_access::{AgentDeviceAccess, TabLease};
use crate::agent_tools::*;
use crate::test_support::*;

const SERIAL: &str = "emulator-5554";
const SHOT: &str = "/data/local/tmp/screen.png";
const PICTURE: &str = "/fake-temp/screen/screen.png";

fn set_tools(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.devices.get_or_insert_default().agent_tools = Some(on);
            });
        });
    });
}

fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(1080u32.to_be_bytes());
    bytes.extend(2400u32.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 1, 2, 3, 4]);
    bytes.extend(b"\0\0\0\0IEND\xae\x42\x60\x82");
    bytes
}

struct Setup<'a> {
    rig: Rig,
    workspace: Entity<Workspace>,
    project: Entity<project::Project>,
    access: Entity<AgentDeviceAccess>,
    cx: &'a mut VisualTestContext,
}

/// A Linux machine with one running emulator and one USB phone, the setting
/// on, and a window with a local project.
async fn setup(cx: &mut TestAppContext) -> Setup<'_> {
    init_test(cx);
    let rig = Rig::linux();
    rig.script_adb_devices("emulator-5554 device model:sdk\nR58M123ABC device model:Galaxy\n");
    for args in [
        vec!["shell", "screencap", "-p", SHOT],
        vec!["pull", SHOT, PICTURE],
        vec!["shell", "rm", "-f", SHOT],
        vec!["shell", "input", "tap", "200", "230"],
    ] {
        let mut all = vec!["-s", SERIAL];
        all.extend(args);
        rig.host.script_output(ADB, all, 0, "", "");
    }
    let host: Arc<dyn HostSystem> = rig.host.clone();
    let runner: Arc<dyn ToolRunner> = rig.runner.clone();
    let access = cx.update(|cx| AgentDeviceAccess::install(host, runner, cx));
    set_tools(cx, true);
    let fs = fs::FakeFs::new(cx.executor());
    let project = project::Project::test(fs, [], cx).await;
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
    Setup {
        rig,
        workspace,
        project,
        access,
        cx,
    }
}

struct Agent {
    session: Session,
    lease: Entity<TabLease>,
}

fn agent(name: &'static str, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Agent {
    let workspace = workspace.downgrade();
    let (session, lease) = cx
        .update(|window, cx| {
            let tab = AgentDeviceTab {
                window: window.window_handle(),
                workspace,
                name: Rc::new(move |_| name.into()),
            };
            open_session(tab, cx)
        })
        .expect("a local project");
    Agent { session, lease }
}

fn call<T: McpServerTool<Output = ()> + 'static>(
    tool: T,
    input: T::Input,
    cx: &mut VisualTestContext,
) -> Task<anyhow::Result<ToolResponse<()>>>
where
    T::Input: 'static,
{
    let task = cx.update(|_, cx| cx.spawn(async move |cx| tool.run(input, cx).await));
    cx.run_until_parked();
    task
}

fn text(response: &ToolResponse<()>) -> String {
    response
        .content
        .iter()
        .filter_map(|content| match content {
            ToolResponseContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn pictured(response: &ToolResponse<()>) -> bool {
    response.content.iter().any(
        |content| matches!(content, ToolResponseContent::Image { data, .. } if !data.is_empty()),
    )
}

fn screenshot_of(
    agent: &Agent,
    setup_rig: &Rig,
    cx: &mut VisualTestContext,
) -> Task<anyhow::Result<ToolResponse<()>>> {
    setup_rig.host.add_binary_file(PICTURE, png());
    let input = ScreenshotInput {
        device: SERIAL.into(),
    };
    call(Screenshot(agent.session.clone()), input, cx)
}

fn answer(label: &str, cx: &mut VisualTestContext) {
    assert!(cx.has_pending_prompt(), "no question was asked");
    cx.simulate_prompt_answer(label);
    cx.run_until_parked();
}

async fn refusal(task: Task<anyhow::Result<ToolResponse<()>>>) -> String {
    match task.await {
        Ok(response) => panic!("not refused: {}", text(&response)),
        Err(error) => format!("{error:#}"),
    }
}

fn device_commands(rig: &Rig) -> usize {
    rig.host
        .invocations()
        .iter()
        .filter(|invocation| {
            invocation
                .args
                .iter()
                .any(|arg| matches!(arg.as_str(), "shell" | "pull" | "install"))
        })
        .count()
}

#[gpui::test]
async fn nothing_is_offered_with_the_setting_off(cx: &mut TestAppContext) {
    let Setup { workspace, cx, .. } = setup(cx).await;
    cx.update(|_, cx| crate::agent_tools::init(cx));
    let offered = |cx: &mut VisualTestContext| {
        let workspace = workspace.downgrade();
        cx.update(|window, cx| {
            let tab = AgentDeviceTab {
                window: window.window_handle(),
                workspace,
                name: Rc::new(|_| "Claude Code".into()),
            };
            cx.global::<AgentDeviceTools>().clone().start(tab, cx)
        })
        .is_some()
    };
    assert!(offered(cx));
    set_tools(&mut cx.cx, false);
    assert!(!offered(cx));
}

#[gpui::test]
async fn the_list_has_emulators_and_no_phone(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let listed = call(ListDevices(agent.session.clone()), ListInput::default(), cx)
        .await
        .expect("a list");
    let listed = text(&listed);
    assert!(
        listed.contains(SERIAL) && listed.contains("Pixel 8"),
        "{listed}"
    );
    assert!(
        !listed.contains("R58M123ABC") && !listed.contains("Galaxy"),
        "{listed}"
    );
    assert!(listed.contains("1 more is shut down"), "{listed}");
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        rig.command_count(ADB, &["-s", SERIAL, "shell", "screencap", "-p", SHOT]),
        0
    );
}

#[gpui::test]
async fn a_device_the_project_did_not_boot_is_asked_for_once(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        access,
        cx,
        ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    let (question, _) = cx.pending_prompt().expect("a question");
    assert!(
        question.contains("Claude Code") && question.contains("Pixel 8"),
        "{question}"
    );
    assert_eq!(device_commands(&rig), 0, "nothing runs before the answer");
    answer("Allow", cx);
    assert!(pictured(&shot.await.expect("a picture")));

    let again = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    assert!(pictured(&again.await.expect("a picture")));

    let uses = access.read_with(cx, |access, _| access.uses());
    assert_eq!(uses.len(), 1);
    assert_eq!(uses[0].agent, "Claude Code");
    assert_eq!(uses[0].device, "Pixel 8");
    assert_eq!(uses[0].key, DeviceKey::Avd("Pixel_8".into()));
}

#[gpui::test]
async fn two_calls_at_once_ask_one_question(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let first = screenshot_of(&agent, &rig, cx);
    let second = call(
        Tap(agent.session.clone()),
        TapInput {
            device: SERIAL.into(),
            x: Some(200),
            y: Some(230),
            ..TapInput::default()
        },
        cx,
    );
    answer("Allow", cx);
    assert!(!cx.has_pending_prompt(), "the second call asked again");
    first.await.expect("a picture");
    second.await.expect("a tap");
}

#[gpui::test]
async fn a_refused_device_stays_refused_and_is_not_asked_for_again(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        access,
        cx,
        ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    answer("Don't Allow", cx);
    assert!(refusal(shot).await.contains("did not allow"));

    let again = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    assert!(refusal(again).await.contains("did not allow"));
    assert_eq!(device_commands(&rig), 0);
    assert!(access.read_with(cx, |access, _| access.uses()).is_empty());
}

#[gpui::test]
async fn not_now_is_not_asked_about_again_for_ten_minutes(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let claude = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&claude, &rig, cx);
    answer("Not Now", cx);
    assert!(refusal(shot).await.contains("declined"));

    cx.executor().advance_clock(Duration::from_secs(9 * 60));
    let again = screenshot_of(&claude, &rig, cx);
    assert!(!cx.has_pending_prompt(), "asked again at once");
    assert!(refusal(again).await.contains("declined"));
    assert_eq!(device_commands(&rig), 0);
    let listed = call(
        ListDevices(claude.session.clone()),
        ListInput::default(),
        cx,
    )
    .await
    .expect("a list");
    assert!(
        text(&listed).contains("not allowed by the user"),
        "{}",
        text(&listed)
    );

    // Another tab is asked for itself.
    let codex = agent("Codex", &workspace, cx);
    let other = screenshot_of(&codex, &rig, cx);
    answer("Don't Allow", cx);
    refusal(other).await;

    cx.executor().advance_clock(Duration::from_secs(61));
    let later = screenshot_of(&claude, &rig, cx);
    answer("Allow", cx);
    later.await.expect("a picture");
}

#[gpui::test]
async fn each_tab_is_asked_for_itself(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let first = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&first, &rig, cx);
    answer("Allow", cx);
    shot.await.expect("a picture");
    let second = agent("Codex", &workspace, cx);
    let shot = screenshot_of(&second, &rig, cx);
    let (question, _) = cx.pending_prompt().expect("a question");
    assert!(question.contains("Codex"), "{question}");
    answer("Don't Allow", cx);
    refusal(shot).await;
}

#[gpui::test]
async fn a_question_left_unanswered_does_not_hold_the_call_forever(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    cx.executor().advance_clock(Duration::from_secs(121));
    cx.run_until_parked();
    assert!(refusal(shot).await.contains("not answered"));
    assert_eq!(device_commands(&rig), 0);

    let again = screenshot_of(&agent, &rig, cx);
    answer("Allow", cx);
    again.await.expect("a picture");
    assert!(!cx.has_pending_prompt(), "one question, still the first");
}

#[gpui::test]
async fn a_device_the_project_booted_needs_no_question(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        project,
        access,
        cx,
    } = setup(cx).await;
    let key = DeviceKey::Avd("Pixel_8".into());
    access.update(cx, |access, _| {
        access.record_boot(key.clone(), project.entity_id())
    });
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    shot.await.expect("a picture");
    let uses = access.read_with(cx, |access, _| access.uses());
    assert_eq!(uses.len(), 1);

    // Taken away is taken away, though the project booted it.
    access.update(cx, |access, cx| access.take_away(uses[0].tab, &key, cx));
    let again = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    assert!(refusal(again).await.contains("took"));
}

#[gpui::test]
async fn another_projects_boot_allows_nothing(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        access,
        cx,
        ..
    } = setup(cx).await;
    access.update(cx, |access, _| {
        access.record_boot(DeviceKey::Avd("Pixel_8".into()), workspace.entity_id())
    });
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    assert!(cx.has_pending_prompt());
    answer("Don't Allow", cx);
    refusal(shot).await;
}

#[gpui::test]
async fn booting_in_the_panel_allows_that_projects_agents(cx: &mut TestAppContext) {
    init_test(cx);
    let rig = Rig::mac_booting();
    rig.script_simulator_list("Shutdown", "Shutdown");
    rig.script_simulator_list("Booted", "Shutdown");
    let host: Arc<dyn HostSystem> = rig.host.clone();
    let runner: Arc<dyn ToolRunner> = rig.runner.clone();
    let access = cx.update(|cx| AgentDeviceAccess::install(host, runner, cx));
    set_tools(cx, true);
    let fs = fs::FakeFs::new(cx.executor());
    let project = project::Project::test(fs, [], cx).await;
    let (panel, cx) = panel_for_project(cx, &rig, project.clone());
    panel.update(cx, |panel, cx| panel.reload(cx));
    cx.run_until_parked();
    let key = DeviceKey::Simulator(SIMULATOR_A.into());
    panel.update(cx, |panel, cx| panel.boot_device(&key, cx));
    advance(cx, Duration::from_secs(6));

    let (workspace, cx) = cx
        .cx
        .add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let agent = agent("Claude Code", &workspace, cx);
    rig.host.script_output(
        XCRUN,
        [
            "simctl",
            "io",
            SIMULATOR_A,
            "screenshot",
            "--type=png",
            PICTURE,
        ],
        0,
        "",
        "",
    );
    rig.host.add_binary_file(PICTURE, png());
    let input = ScreenshotInput {
        device: SIMULATOR_A.into(),
    };
    let shot = call(Screenshot(agent.session.clone()), input, cx);
    assert!(!cx.has_pending_prompt(), "the project booted it");
    let shot = shot.await.expect("a picture");
    assert!(pictured(&shot));
    assert!(text(&shot).contains("cannot be tapped"), "{}", text(&shot));
    let tap = TapInput {
        device: SIMULATOR_A.into(),
        x: Some(1),
        y: Some(1),
        ..TapInput::default()
    };
    let tapped = call(Tap(agent.session.clone()), tap, cx);
    assert!(refusal(tapped).await.contains("Xcode has no command"));
    assert_eq!(access.read_with(cx, |access, _| access.uses()).len(), 1);
}

#[gpui::test]
async fn a_phone_is_refused_without_a_question(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let input = ScreenshotInput {
        device: "R58M123ABC".into(),
    };
    let shot = call(Screenshot(agent.session.clone()), input, cx);
    assert!(!cx.has_pending_prompt());
    assert!(refusal(shot).await.contains("physical phone"));
    assert_eq!(device_commands(&rig), 0);
}

#[gpui::test]
async fn taking_a_device_away_stops_a_call_that_is_running(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        access,
        cx,
        ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let held = rig
        .runner
        .hold(&["-s", SERIAL, "shell", "screencap", "-p", SHOT]);
    let shot = screenshot_of(&agent, &rig, cx);
    answer("Allow", cx);
    let uses = access.read_with(cx, |access, _| access.uses());
    access.update(cx, |access, cx| {
        access.take_away(uses[0].tab, &uses[0].key, cx)
    });
    cx.run_until_parked();
    assert!(
        refusal(shot).await.contains("took"),
        "it ends while the command still hangs"
    );
    assert_eq!(
        rig.command_count(ADB, &["-s", SERIAL, "pull", SHOT, PICTURE]),
        0
    );
    drop(held);

    let again = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    assert!(refusal(again).await.contains("took"));
    assert!(access.read_with(cx, |access, _| access.uses()).is_empty());
}

#[gpui::test]
async fn the_setting_turned_off_stops_tools_already_handed_out(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    set_tools(&mut cx.cx, false);
    let shot = screenshot_of(&agent, &rig, cx);
    assert!(!cx.has_pending_prompt());
    assert!(refusal(shot).await.contains("tools turned off"));
    assert_eq!(rig.host.invocations().len(), 0);
}

#[gpui::test]
async fn a_closed_tab_reaches_nothing(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        access,
        cx,
        ..
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    answer("Allow", cx);
    shot.await.expect("a picture");
    let Agent { session, lease } = agent;
    drop(lease);
    cx.run_until_parked();
    cx.update(|_, _| {});
    assert!(access.read_with(cx, |access, _| access.uses()).is_empty());
    let input = ScreenshotInput {
        device: SERIAL.into(),
    };
    let shot = call(Screenshot(session), input, cx);
    assert!(refusal(shot).await.contains("closed"));
}

#[gpui::test]
async fn a_reference_from_the_screen_is_tapped_once(cx: &mut TestAppContext) {
    let Setup {
        rig, workspace, cx, ..
    } = setup(cx).await;
    const DUMP: &str = "/data/local/tmp/ui.xml";
    for args in [
        vec!["shell", "uiautomator", "dump", DUMP],
        vec!["pull", DUMP, "/fake-temp/ui/ui.xml"],
        vec!["shell", "rm", "-f", DUMP],
    ] {
        let mut all = vec!["-s", SERIAL];
        all.extend(args);
        rig.host.script_output(ADB, all, 0, "", "");
    }
    rig.host.add_file(
        "/fake-temp/ui/ui.xml",
        r#"<hierarchy rotation="0"><node class="a.Button" text="OK" clickable="true" bounds="[100,200][300,260]" /></hierarchy>"#,
    );
    let agent = agent("Claude Code", &workspace, cx);
    let tap = |reference: &str| TapInput {
        device: SERIAL.into(),
        reference: Some(reference.into()),
        ..TapInput::default()
    };
    let described = call(
        Describe(agent.session.clone()),
        DescribeInput {
            device: SERIAL.into(),
        },
        cx,
    );
    answer("Allow", cx);
    assert!(text(&described.await.expect("a tree")).contains("ref=e1"));
    call(Tap(agent.session.clone()), tap("e1"), cx)
        .await
        .expect("a tap");
    assert_eq!(
        rig.command_count(ADB, &["-s", SERIAL, "shell", "input", "tap", "200", "230"]),
        1
    );
    // The screen has changed, so the reference says nothing any more.
    let stale = call(Tap(agent.session.clone()), tap("e1"), cx);
    assert!(refusal(stale).await.contains("device_describe"));
    let neither = TapInput {
        device: SERIAL.into(),
        ..TapInput::default()
    };
    refusal(call(Tap(agent.session.clone()), neither, cx)).await;
    assert_eq!(
        rig.command_count(ADB, &["-s", SERIAL, "shell", "input", "tap", "200", "230"]),
        1
    );
}

/// A trusted `/work` and an untrusted `/other`, with an agent in the window.
async fn install_setup(cx: &mut TestAppContext) -> (Rig, Agent, &mut VisualTestContext) {
    use project::trusted_worktrees::{DbTrustedPaths, PathTrust, TrustedWorktrees};

    init_test(cx);
    let rig = Rig::linux();
    rig.script_adb_devices("emulator-5554 device\n");
    let host: Arc<dyn HostSystem> = rig.host.clone();
    let runner: Arc<dyn ToolRunner> = rig.runner.clone();
    cx.update(|cx| AgentDeviceAccess::install(host, runner, cx));
    set_tools(cx, true);
    cx.update(|cx| project::trusted_worktrees::init(DbTrustedPaths::default(), cx));
    let fs = fs::FakeFs::new(cx.executor());
    for root in ["/work", "/other"] {
        fs.create_dir(Path::new(root)).await.expect("fake folder");
    }
    let project = project::Project::test_with_worktree_trust(
        fs,
        [Path::new("/work"), Path::new("/other")],
        cx,
    )
    .await;
    let store = cx
        .update(|cx| TrustedWorktrees::try_get_global(cx))
        .expect("trust store");
    let worktree_store = project.read_with(cx, |project, _| project.worktree_store());
    let trusted = worktree_store.read_with(cx, |worktree_store, cx| {
        worktree_store
            .worktrees()
            .filter(|worktree| worktree.read(cx).abs_path().as_ref() == Path::new("/work"))
            .map(|worktree| PathTrust::Worktree(worktree.read(cx).id()))
            .collect()
    });
    store.update(cx, |store, cx| store.trust(&worktree_store, trusted, cx));
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let agent = agent("Claude Code", &workspace, cx);
    (rig, agent, cx)
}

#[gpui::test]
async fn only_a_trusted_projects_app_is_installed(cx: &mut TestAppContext) {
    let (rig, agent, cx) = install_setup(cx).await;
    rig.host.add_binary_file("/work/build/app.apk", "apk");
    rig.host.add_binary_file("/other/app.apk", "apk");
    rig.host.add_binary_file("/secret/app.apk", "apk");
    rig.host
        .add_symlink_to("/work/build/link.apk", "/secret/app.apk");
    rig.host.script_output(
        ADB,
        ["-s", SERIAL, "install", "-r", "/work/build/app.apk"],
        0,
        "Success\n",
        "",
    );
    let install = |path: &str| InstallInput {
        device: SERIAL.into(),
        path: path.into(),
    };
    let first = call(Install(agent.session.clone()), install("build/app.apk"), cx);
    answer("Allow", cx);
    first.await.expect("installed");
    for path in [
        "/other/app.apk",
        "/secret/app.apk",
        "/work/build/link.apk",
        "/work/../secret/app.apk",
        "../secret/app.apk",
        "/work/build/missing.apk",
        "",
    ] {
        let refused = call(Install(agent.session.clone()), install(path), cx);
        refusal(refused).await;
    }
    let installs = rig
        .host
        .invocations()
        .iter()
        .filter(|invocation| invocation.args.iter().any(|arg| arg == "install"))
        .count();
    assert_eq!(installs, 1);
}

#[gpui::test]
async fn the_panel_says_who_uses_a_device_and_takes_it_away(cx: &mut TestAppContext) {
    let Setup {
        rig,
        workspace,
        project,
        access,
        cx,
    } = setup(cx).await;
    let agent = agent("Claude Code", &workspace, cx);
    let shot = screenshot_of(&agent, &rig, cx);
    answer("Allow", cx);
    shot.await.expect("a picture");

    let (_panel, panel_cx) = panel_for_project(&mut cx.cx, &rig, project);
    draw(panel_cx);
    let button = panel_cx
        .debug_bounds("agent-take-away-0")
        .expect("a note of who uses the device, with a button");
    panel_cx.simulate_click(button.center(), Modifiers::default());
    panel_cx.run_until_parked();
    assert!(
        access
            .read_with(panel_cx, |access, _| access.uses())
            .is_empty()
    );
    draw(panel_cx);
    assert!(panel_cx.debug_bounds("agent-take-away-0").is_none());

    let again = screenshot_of(&agent, &rig, cx);
    assert!(refusal(again).await.contains("took"));
}

#[gpui::test]
async fn the_server_starts_with_its_tools_and_reads_what_an_agent_sends(cx: &mut TestAppContext) {
    let Setup { workspace, cx, .. } = setup(cx).await;
    cx.executor().allow_parking();
    cx.update(|_, cx| crate::agent_tools::init(cx));
    let workspace = workspace.downgrade();
    let started = cx.update(|window, cx| {
        let tab = AgentDeviceTab {
            window: window.window_handle(),
            workspace,
            name: Rc::new(|_| "Claude Code".into()),
        };
        cx.global::<AgentDeviceTools>().clone().start(tab, cx)
    });
    let server = started.expect("offered").await.expect("a server");
    assert!(server.socket_path.starts_with(&server.config_dir));

    let tap: TapInput = serde_json::from_str(r#"{"device":"emulator-5554","ref":"e3"}"#).unwrap();
    assert_eq!(tap.reference.as_deref(), Some("e3"));
    assert_eq!((tap.x, tap.y), (None, None));
    for (name, valid) in [
        ("home", true),
        ("back", true),
        ("rotate", true),
        ("power", false),
    ] {
        let input = serde_json::json!({"device": "emulator-5554", "button": name});
        assert_eq!(
            serde_json::from_value::<PressInput>(input).is_ok(),
            valid,
            "{name}"
        );
    }
}
