use std::{ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

use chrono::{TimeZone as _, Utc};
use gpui::TestAppContext;
use serde_json::json;

use super::*;
use crate::{
    FailureKind, Reading, UsageWindow, WindowKind,
    usage_cli::{Call, NotRun, Ran},
    usage_machine::{Machine, ReaderMemory},
    usage_test_cli::{FakePrograms, exited, printed},
    usage_test_server::{Server, handed},
    zcode_credentials::tests::write,
};

const HELP: &str =
    "Usage: muse\n\nCommands:\n  login   Sign in\n  usage   Show usage\n\nOptions:\n  -h\n";

/// An install folder with its launcher, and the version file where one is said.
fn install(version: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let launcher = folder.path().join("muse");
    write(&launcher, "launcher");
    if let Some(version) = version {
        write(&folder.path().join(".muse-version"), format!("{version}\n"));
    }
    (folder, launcher)
}

fn muse(
    launcher: &PathBuf,
    respond: impl Fn(&Call) -> Result<Ran, NotRun> + Send + Sync + 'static,
) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(vec![("muse", launcher.clone())], respond))
}

fn allowance() -> String {
    json!({"schemaVersion": 1, "allowance": {
        "window": {"usedPercent": 130.0, "resetsAtMs": 4_102_444_800_000_i64},
        "weekly": {"usedPercent": 7.5},
        "tier": "pro"
    }})
    .to_string()
}

async fn read(programs: &Arc<FakePrograms>, memory: &ReaderMemory, cx: &TestAppContext) -> Outcome {
    let home = tempfile::tempdir().unwrap();
    let mut handed = handed(
        Machine::test(home.path(), &[]).with_programs(programs.programs()),
        &[],
    );
    handed.memory = memory.clone();
    fetch(Server::always(500, "").reach(cx), handed).await
}

async fn read_once(programs: &Arc<FakePrograms>, cx: &TestAppContext) -> Outcome {
    read(programs, &ReaderMemory::default(), cx).await
}

fn reading(outcome: Outcome) -> Reading {
    match outcome {
        Outcome::Windows(reading) => reading,
        other => panic!("no reading: {other:?}"),
    }
}

fn kept(outcome: Outcome) -> (FailureKind, String) {
    match outcome {
        Outcome::Keep(failure) => (failure.kind, failure.message.to_string()),
        other => panic!("not kept: {other:?}"),
    }
}

#[gpui::test]
async fn muse_that_is_not_installed_has_no_row(cx: &mut TestAppContext) {
    let none = Arc::new(FakePrograms::default());
    assert_eq!(read_once(&none, cx).await, Outcome::Absent);
    assert_eq!(none.looked_for(), ["muse"]);
}

#[gpui::test]
async fn a_new_enough_build_is_asked_for_its_usage_and_nothing_else(cx: &mut TestAppContext) {
    let (folder, launcher) = install(Some("1.4.13-R7309.1"));
    let binary = folder.path().join("muse-bin-1.4.13-R7309.1");
    write(&binary, "binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let programs = muse(&launcher, |_| printed(&allowance()));

    let reading = reading(read_once(&programs, cx).await);

    let calls = programs.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].program.file_name(), binary.file_name());
    assert_eq!(calls[0].args, ["usage", "--json"]);
    assert_eq!(calls[0].deadline, Duration::from_secs(6));
    assert_eq!(
        calls[0].env,
        [
            ("MUSE_NO_AUTO_UPDATE", OsString::from("1")),
            ("MUSE_LOGIN", OsString::from("0")),
            ("MUSE_LAUNCHER_INSTALL", OsString::from("0")),
        ]
    );
    assert_eq!(reading.plan, Some("pro".into()));
    assert_eq!(
        reading.windows,
        [
            UsageWindow {
                percent: 100,
                resets_at: Utc.timestamp_millis_opt(4_102_444_800_000).single(),
                label: None,
                kind: WindowKind::Session,
                short_of_full: false,
            },
            UsageWindow {
                percent: 8,
                resets_at: None,
                label: None,
                kind: WindowKind::Weekly,
                short_of_full: false,
            },
        ]
    );
}

#[gpui::test]
async fn an_older_build_is_never_run(cx: &mut TestAppContext) {
    for version in ["1.4.12-R1", "1.3.99-R1.2", "0.9.20-R4"] {
        let (_folder, launcher) = install(Some(version));
        let programs = muse(&launcher, |_| printed(&allowance()));
        assert_eq!(read_once(&programs, cx).await, Outcome::Absent, "{version}");
        assert_eq!(programs.calls().len(), 0);
    }
    for version in ["1.4.14-R1", "1.10.0-R1", "2.0.0-R1"] {
        let (_folder, launcher) = install(Some(version));
        let programs = muse(&launcher, |_| printed(&allowance()));
        reading(read_once(&programs, cx).await);
        // With no binary of its own, the launcher is run.
        assert_eq!(programs.calls()[0].program, launcher, "{version}");
    }
}

#[gpui::test]
async fn an_unversioned_install_must_list_usage_in_its_help(cx: &mut TestAppContext) {
    let (_folder, launcher) = install(None);
    let without = muse(&launcher, |_| {
        printed("Commands:\n  login  Sign in\n\nOptions:\n  usage  no command\n")
    });
    assert_eq!(read_once(&without, cx).await, Outcome::Absent);
    assert_eq!(without.runs(), ["--help"]);

    let with = muse(&launcher, |call| {
        if call.args == ["--help"] {
            printed(HELP)
        } else {
            printed(&allowance())
        }
    });
    let memory = ReaderMemory::default();
    reading(read(&with, &memory, cx).await);
    reading(read(&with, &memory, cx).await);
    assert_eq!(with.runs(), ["--help", "usage --json", "usage --json"]);
    assert_eq!(with.calls()[0].deadline, Duration::from_secs(2));

    // A launcher that changed is asked again.
    write(&launcher, "a newer launcher");
    reading(read(&with, &memory, cx).await);
    assert_eq!(with.runs()[3], "--help");

    let silent = muse(&launcher, |_| Err(NotRun::TimedOut));
    assert_eq!(
        kept(read_once(&silent, cx).await),
        (
            FailureKind::UsageUnavailable,
            "Muse usage is unavailable. The Muse CLI did not answer `muse --help`.".to_string()
        )
    );
}

#[gpui::test]
async fn each_way_muse_fails_is_told_or_hidden(cx: &mut TestAppContext) {
    let (_folder, launcher) = install(Some("1.4.13-R1"));
    let rows: [(fn(&Call) -> Result<Ran, NotRun>, FailureKind, &str); 5] = [
        (
            |_| exited(1, "", "request failed"),
            FailureKind::Server,
            "Muse usage is unavailable. The Muse allowance request failed.",
        ),
        (
            |_| Err(NotRun::TimedOut),
            FailureKind::UsageUnavailable,
            "Muse usage is unavailable. The Muse CLI did not answer in time.",
        ),
        (
            |_| Err(NotRun::Failed),
            FailureKind::CliUnavailable,
            "Muse usage is unavailable. The Muse CLI could not be started.",
        ),
        (
            |_| Err(NotRun::TooLarge),
            FailureKind::Parse,
            "Muse usage is unavailable. The Muse CLI returned an unrecognized usage response.",
        ),
        (
            |_| printed("{\"schemaVersion\": 2, \"allowance\": null}"),
            FailureKind::Parse,
            "Muse usage is unavailable. The Muse CLI returned an unrecognized usage response.",
        ),
    ];
    for (respond, kind, message) in rows {
        let outcome = read_once(&muse(&launcher, respond), cx).await;
        assert_eq!(kept(outcome), (kind, message.to_string()));
    }

    let hidden: [fn(&Call) -> Result<Ran, NotRun>; 4] = [
        |_| exited(1, "", "not logged in: run `muse login` first"),
        |_| exited(1, "Not Signed In", ""),
        |_| printed("{\"schemaVersion\": 1, \"allowance\": null, \"reason\": \"api_key\"}"),
        |_| printed("{\"schemaVersion\": 1, \"allowance\": {}, \"reason\": \"no_allowance\"}"),
    ];
    for respond in hidden {
        assert_eq!(
            read_once(&muse(&launcher, respond), cx).await,
            Outcome::Absent
        );
    }

    for broken in [
        "nonsense",
        "{\"schemaVersion\": 1}",
        "{\"schemaVersion\": 1, \"allowance\": 3}",
        "{\"schemaVersion\": 1, \"allowance\": {\"window\": {\"usedPercent\": -1}}}",
        "{\"schemaVersion\": 1, \"allowance\": {\"weekly\": {\"usedPercent\": 1, \"resetsAtMs\": 0}}}",
    ] {
        let programs = muse(&launcher, move |_| printed(broken));
        assert_eq!(
            kept(read_once(&programs, cx).await).0,
            FailureKind::Parse,
            "{broken}"
        );
    }
}

#[gpui::test]
async fn an_update_during_the_read_is_not_believed(cx: &mut TestAppContext) {
    let (folder, launcher) = install(Some("1.4.13-R1"));
    let version = folder.path().join(".muse-version");
    let programs = muse(&launcher, move |_| {
        write(&version, "1.4.14-R1\n");
        printed(&allowance())
    });
    assert_eq!(
        kept(read_once(&programs, cx).await),
        (
            FailureKind::UsageUnavailable,
            "Muse usage is unavailable. Muse updated during the refresh.".to_string()
        )
    );
}
