//! The two places an agent tab hooks Claude's status line up: the launch, and
//! the tick that reads what it reported.

use std::path::{Path, PathBuf};

use agent_toolkit::accounts::{self, Accounts, Provider};
use gpui::{App, Entity, TestAppContext, UpdateGlobal as _, VisualContext as _, VisualTestContext};
use project::{AgentId, Project};
use settings::{SettingsContent, SettingsStore};
use util::path;
use workspace::MultiWorkspace;
use zode_actions::agent::AgentViewMode;

use super::{ACTIVITY_TICK, AgentView, SessionOrigin};
use crate::agent_hooks::{
    AgentHooks, HookedAgent,
    status_line_launch::{self, Launch, Surroundings},
};

/// A Linux machine whose own environment sets nothing, whatever runs the test.
const BARE: Surroundings = Surroundings {
    variable: |_| None,
    operating_system: "linux",
    git_bash: || None,
};

/// A Claude tab whose usage is kept under a temp dir, with a work account of
/// Zode's selected.
struct Rig {
    view: Entity<AgentView>,
    project: Entity<Project>,
    work: PathBuf,
    shown: Box<dyn Fn(&App) -> Vec<u8>>,
    _disk: tempfile::TempDir,
}

async fn rig(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
    let fs = fs::FakeFs::new(cx.executor());
    fs.insert_tree(path!("/w"), serde_json::json!({})).await;
    let project = Project::test(fs, [path!("/w").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

    let disk = tempfile::tempdir().unwrap();
    let root = disk.path().join("accounts");
    let mut known = Accounts::default();
    let account = known.add(Provider::Claude, "work");
    known.select(Provider::Claude, Some(&account.id)).unwrap();
    agent_toolkit::store::save(&root.join("accounts.json"), &known).unwrap();
    let work = accounts::home(&root, &account).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"alexandra@work.example.com"}}"#,
    )
    .unwrap();
    let shown = cx.update(|_, cx| agent_usage::install_unread_store(disk.path(), cx));

    let view = cx.new_window_entity({
        let project = project.clone();
        move |_window, cx| {
            AgentView::test_new(
                AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                AgentViewMode::Terminal,
                project,
                workspace.downgrade(),
                SessionOrigin::default(),
                cx,
            )
        }
    });
    let rig = Rig {
        view,
        project,
        work,
        shown: Box::new(shown),
        _disk: disk,
    };
    (rig, cx)
}

impl Rig {
    /// What the launch site asks for this tab.
    async fn launch(&self, cx: &mut VisualTestContext) -> Option<Launch> {
        self.launch_on(BARE, cx).await
    }

    async fn launch_on(
        &self,
        surroundings: Surroundings,
        cx: &mut VisualTestContext,
    ) -> Option<Launch> {
        let project = self.project.clone();
        let work = self.work.clone();
        cx.update(|_, cx| {
            cx.spawn(async move |cx| {
                status_line_launch::launch_on(
                    surroundings,
                    HookedAgent::Claude,
                    &project,
                    Some(Path::new(path!("/w"))),
                    Some(&work),
                    &[],
                    cx,
                )
                .await
            })
        })
        .await
    }
}

fn change_settings(cx: &mut VisualTestContext, change: impl FnOnce(&mut SettingsContent)) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| store.update_user_settings(cx, change));
    });
}

#[gpui::test]
async fn the_tick_hands_a_tab_s_report_to_the_usage_bar(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    let launch = rig.launch(cx).await.expect("a launch with a status line");
    let (hooks, _) =
        AgentHooks::create_with_status_line(HookedAgent::Claude, Some(launch)).unwrap();
    let resets_at = chrono::Utc::now().timestamp() + 2 * 60 * 60;
    let report = serde_json::json!({ "rate_limits": {
        "five_hour": { "used_percentage": 8, "resets_at": resets_at },
        "seven_day": { "used_percentage": 9, "resets_at": resets_at },
    }});
    std::fs::write(
        hooks.events_path().with_file_name("statusline"),
        report.to_string(),
    )
    .unwrap();

    rig.view.update(cx, |view, cx| {
        view.agent_hooks = Some(hooks);
        view.simulate_cli_alive(true, cx);
        view.track_responding(cx);
    });
    cx.executor().advance_clock(ACTIVITY_TICK);
    cx.run_until_parked();

    assert_eq!(cx.update(|_, cx| (rig.shown)(cx)), [8, 9]);
}

#[gpui::test]
async fn a_project_that_moves_the_config_home_gets_no_status_line(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    assert!(rig.launch(cx).await.is_some(), "the control");

    change_settings(cx, |content| {
        content
            .terminal
            .get_or_insert_default()
            .project
            .env
            .get_or_insert_default()
            .insert("CLAUDE_CONFIG_DIR".into(), "/made/up/elsewhere".into());
    });

    assert!(rig.launch(cx).await.is_none());
}

#[gpui::test]
async fn no_status_line_while_claude_usage_is_switched_off(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    for (shown, expected) in [(false, false), (true, true)] {
        change_settings(cx, |content| {
            content
                .status_bar
                .get_or_insert_default()
                .claude_usage_button = Some(shown);
        });
        assert_eq!(rig.launch(cx).await.is_some(), expected, "shown: {shown}");
    }
}

/// Its reports could be checked against nothing, so none would be taken.
#[gpui::test]
async fn no_status_line_where_who_is_signed_in_cannot_be_told(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    std::fs::remove_file(rig.work.join(".claude.json")).unwrap();

    assert!(rig.launch(cx).await.is_none());
}

#[gpui::test]
async fn on_windows_a_tab_gets_a_status_line_only_with_git_bash(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    let windows = Surroundings {
        operating_system: "windows",
        ..BARE
    };
    assert!(rig.launch_on(windows, cx).await.is_none());

    let installed = Surroundings {
        git_bash: || Some("C:/made-up/bash.exe".into()),
        ..windows
    };
    assert!(rig.launch_on(installed, cx).await.is_some());

    // One that is named has to be there, installed or not.
    let named_and_gone = Surroundings {
        variable: |name| (name == "CLAUDE_CODE_GIT_BASH_PATH").then(|| "/made/up/bash.exe".into()),
        ..installed
    };
    assert!(rig.launch_on(named_and_gone, cx).await.is_none());
}

#[gpui::test]
async fn a_credential_in_this_process_s_environment_gets_no_status_line(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    let own_token = Surroundings {
        variable: |name| (name == "CLAUDE_CODE_OAUTH_TOKEN").then(|| "made-up".into()),
        ..BARE
    };

    assert!(rig.launch_on(own_token, cx).await.is_none());
}
