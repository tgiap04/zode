//! A test program of its own: the agent host's folder is under the data
//! directory, which can be moved only before anything has asked for it, and the
//! user's real host must not be given these agents.

#![cfg(unix)]

use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

use gpui::{BorrowAppContext as _, TestAppContext};
use project::{Project, hosted_terminals::HostedAs};
use settings::SettingsStore;
use task::SpawnInTerminal;

const PICTURE_HINT: &str = "CLAUDE_CODE_FORCE_TERMINAL_IMAGES";

/// Serves the host from this process, so that no program is started to be one.
fn serve_host(directory: &Path) {
    thread::spawn({
        let directory = directory.to_path_buf();
        move || agent_host::serve(&directory).expect("the host serves")
    });
    let listening = || {
        std::fs::read_dir(directory).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "sock")
            })
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !listening() {
        assert!(
            Instant::now() < deadline,
            "the host did not open its socket"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// What an agent kept running by the host is told, when the user's own
/// environment for it holds `set`.
async fn told(
    id: &str,
    set: &[(&str, &str)],
    project: &gpui::Entity<Project>,
    cx: &mut TestAppContext,
) -> String {
    let task = SpawnInTerminal {
        command: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            format!("printf 'told=[%s]\\n' \"${PICTURE_HINT}\""),
        ],
        env: set
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        ..SpawnInTerminal::default()
    };
    let hosted_as = HostedAs {
        id: id.to_string(),
        note: String::new(),
    };
    let terminal = project
        .update(cx, |project, cx| {
            project.create_hosted_terminal_task(task, hosted_as, cx)
        })
        .await
        .expect("the host starts the agent");
    let status = terminal
        .update(cx, |terminal, cx| terminal.wait_for_completed_task(cx))
        .await;
    assert_eq!(status.and_then(|status| status.code()), Some(0));
    let screen = terminal.read_with(cx, |terminal, _| terminal.get_content());
    screen
        .lines()
        .find(|line| line.starts_with("told=["))
        .unwrap_or_else(|| panic!("nothing was said: {screen}"))
        .to_string()
}

#[gpui::test]
async fn an_agent_kept_running_by_the_host_is_told_of_pictures(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().expect("a folder");
    let data = paths::set_custom_data_dir(data.path().to_str().expect("a plain path"));
    serve_host(&data.join("agent_host"));
    // The agent's output comes from threads the test scheduler cannot see.
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
    });
    let fs = fs::FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;

    // What the agent inherits from this process is not written over, as when the
    // tests are run from such a terminal.
    let told_unasked = |otherwise: &str| {
        let value = std::env::var(PICTURE_HINT).unwrap_or_else(|_| otherwise.to_string());
        format!("told=[{value}]")
    };
    assert_eq!(told("on", &[], &project, cx).await, told_unasked("1"));
    assert_eq!(
        told("users-own", &[(PICTURE_HINT, "0")], &project, cx).await,
        "told=[0]"
    );

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.terminal.get_or_insert_default().inline_images = Some(false);
            });
        });
    });
    assert_eq!(told("off", &[], &project, cx).await, told_unasked(""));
}
