//! Against made-up programs: a script in a temp folder.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use gpui::TestAppContext;

use super::*;
use crate::zcode_credentials::tests::write;

/// A script of `windows` lines on Windows, of `unix` lines elsewhere.
fn script(folder: &Path, name: &str, windows: &str, unix: &str) -> Call {
    let program = if cfg!(windows) {
        let program = folder.join(format!("{name}.cmd"));
        write(&program, format!("@echo off\r\n{windows}\r\n"));
        program
    } else {
        let program = folder.join(name);
        write(&program, format!("#!/bin/sh\n{unix}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        program
    };
    Call {
        program,
        args: Vec::new(),
        env: Vec::new(),
        deadline: Duration::from_secs(60),
        limit: OUTPUT_LIMIT,
    }
}

#[gpui::test]
async fn a_program_s_output_and_exit_are_returned(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut call = script(
        folder.path(),
        "tool",
        "echo %1-%MADE_UP%\r\necho oops 1>&2\r\nexit /b 3",
        "echo \"$1-$MADE_UP\"\necho oops >&2\nexit 3",
    );
    call.args = vec!["usage".into()];
    call.env = vec![("MADE_UP", "value".into())];

    let ran = run(&cx.executor(), &call, folder.path()).await;

    let ran = ran.ok().expect("it ran");
    assert_eq!(ran.code, Some(3));
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "usage-value");
    assert_eq!(String::from_utf8_lossy(&ran.stderr).trim(), "oops");
}

#[gpui::test]
async fn output_over_the_cap_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let big = folder.path().join("big");
    write(&big, vec![b'x'; OUTPUT_LIMIT + 1]);
    write(&folder.path().join("full"), vec![b'x'; OUTPUT_LIMIT]);

    let over = script(folder.path(), "over", "type big", "cat big");
    let outcome = run(&cx.executor(), &over, folder.path()).await;
    assert_eq!(outcome.err(), Some(NotRun::TooLarge));

    let more = Call {
        limit: OUTPUT_LIMIT + 1,
        ..over
    };
    let ran = run(&cx.executor(), &more, folder.path()).await;
    assert_eq!(ran.ok().map(|ran| ran.stdout.len()), Some(OUTPUT_LIMIT + 1));

    let full = script(folder.path(), "within", "type full", "cat full");
    let ran = run(&cx.executor(), &full, folder.path()).await;
    assert_eq!(ran.ok().map(|ran| ran.stdout.len()), Some(OUTPUT_LIMIT));
}

#[gpui::test]
async fn a_program_past_its_deadline_is_killed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    // Writes on and on, so that a survivor shows; bounded, so that one ends.
    let call = script(
        folder.path(),
        "endless",
        "for /L %%i in (1,1,200000) do echo x>>beat",
        "i=0\nwhile [ $i -lt 200000 ]; do echo x >> beat; i=$((i+1)); done",
    );
    let beat = folder.path().join("beat");
    let size = || std::fs::metadata(&beat).map_or(0, |beat| beat.len());
    let executor = cx.executor();
    let path = folder.path().to_path_buf();
    let running = cx
        .executor()
        .spawn(async move { run(&executor, &call, &path).await.err() });
    cx.run_until_parked();
    let since = Instant::now();
    while size() == 0 && since.elapsed() < Duration::from_secs(30) {
        std::thread::yield_now();
    }

    cx.executor().advance_clock(Duration::from_secs(60));
    assert_eq!(running.await, Some(NotRun::TimedOut));

    let left = size();
    assert!(left > 0, "it had started");
    // Another program's whole run, in which a survivor would write again.
    let other = script(folder.path(), "other", "exit /b 0", "exit 0");
    for _ in 0..3 {
        assert!(run(&cx.executor(), &other, folder.path()).await.is_ok());
    }
    assert_eq!(size(), left);
}

#[gpui::test]
async fn a_program_that_cannot_be_started_is_said(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let call = Call {
        program: folder.path().join("not-there"),
        args: Vec::new(),
        env: Vec::new(),
        deadline: Duration::from_secs(60),
        limit: OUTPUT_LIMIT,
    };
    let outcome = run(&cx.executor(), &call, folder.path()).await;
    assert_eq!(outcome.err(), Some(NotRun::Failed));
}

#[gpui::test]
async fn a_test_build_finds_and_runs_nothing_of_this_machine(cx: &mut TestAppContext) {
    let programs = Programs::default();
    let shell = if cfg!(windows) { "cmd" } else { "sh" };
    assert_eq!(programs.find(shell), None);
    let call = Call {
        program: shell.into(),
        args: Vec::new(),
        env: Vec::new(),
        deadline: Duration::from_secs(1),
        limit: OUTPUT_LIMIT,
    };
    let outcome = programs.run(&cx.executor(), call).await;
    assert_eq!(outcome.err(), Some(NotRun::Failed));
}

#[test]
fn a_program_found_through_a_relative_folder_is_passed_over() {
    let whole = std::env::temp_dir().join("tool");
    let found = |paths: &[&Path]| first_absolute(paths.iter().map(|path| path.to_path_buf()));
    assert_eq!(found(&[Path::new("./tool"), &whole]), Some(whole.clone()));
    assert_eq!(found(&[Path::new("node_modules/.bin/tool")]), None);
}

/// L-3: npm installs a CLI as a `.cmd` that starts the real program.
#[cfg(windows)]
#[gpui::test]
async fn what_a_program_past_its_deadline_started_is_killed_with_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    script(
        folder.path(),
        "real",
        "for /L %%i in (1,1,200000) do echo x>>beat",
        "",
    );
    let shim = script(folder.path(), "shim", "cmd /d /c \"%~dp0real.cmd\"", "");
    let beat = folder.path().join("beat");
    let size = || std::fs::metadata(&beat).map_or(0, |beat| beat.len());
    let executor = cx.executor();
    let path = folder.path().to_path_buf();
    let running = cx
        .executor()
        .spawn(async move { run(&executor, &shim, &path).await.err() });
    cx.run_until_parked();
    let since = Instant::now();
    while size() == 0 && since.elapsed() < Duration::from_secs(30) {
        std::thread::yield_now();
    }
    cx.executor().advance_clock(Duration::from_secs(60));
    assert_eq!(running.await, Some(NotRun::TimedOut));

    // The whole tree is told at once and goes in its own time.
    let other = script(folder.path(), "other", "exit /b 0", "");
    assert!(run(&cx.executor(), &other, folder.path()).await.is_ok());
    let left = size();
    assert!(left > 0, "it had started");
    for _ in 0..3 {
        assert!(run(&cx.executor(), &other, folder.path()).await.is_ok());
    }
    assert_eq!(size(), left);
}

/// npm's shims start plain `node`, which `cmd` looks for in its own folder
/// before the path, and Zode's own folder can be a cloned project. The test
/// starts itself again there, as Zode would be, to run a made-up shim.
#[cfg(windows)]
mod where_a_shim_looks {
    use super::*;

    const SHIM: &str = "ZODE_TEST_MADE_UP_SHIM";

    fn with_node(parent: &Path, name: &str, words: &str) -> PathBuf {
        let folder = parent.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        script(&folder, "node", &format!("echo {words}"), "");
        folder
    }

    /// What the shim printed in a Zode that runs only `test` of this module.
    fn printed_in_a_project(test: &str) -> String {
        let folder = tempfile::tempdir().unwrap();
        let project = with_node(folder.path(), "project", "planted");
        let installed = with_node(folder.path(), "installed", "installed");
        let shim = script(folder.path(), "shim", "echo in %CD%\r\nnode", "").program;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(installed).chain(std::env::split_paths(&path));

        let mut zode = util::command::new_command(std::env::current_exe().unwrap());
        zode.args(["--exact", "--nocapture"])
            .arg(format!("usage_cli::tests::where_a_shim_looks::{test}"))
            .env(SHIM, &shim)
            .env("PATH", std::env::join_paths(path).unwrap())
            // Some terminals set it, and this one may be such.
            .env_remove("NoDefaultCurrentDirectoryInExePath")
            .current_dir(&project);
        let output = smol::block_on(zode.output()).unwrap();
        let printed = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(printed.contains("shim: in "), "{printed}");
        printed
    }

    fn say(stdout: &[u8]) {
        println!("shim: {}", String::from_utf8_lossy(stdout).trim());
    }

    #[test]
    fn codex_s_shim_finds_none_in_the_folder_zode_was_started_in() {
        if let Some(shim) = std::env::var_os(SHIM) {
            let mut command = crate::codex::app_server_command(Path::new(&shim), None);
            return say(&smol::block_on(command.output()).unwrap().stdout);
        }
        let printed =
            printed_in_a_project("codex_s_shim_finds_none_in_the_folder_zode_was_started_in");
        assert!(!printed.contains("planted"), "{printed}");
        assert!(printed.contains("installed"), "{printed}");
        assert!(!printed.contains("project"), "{printed}");
    }

    /// A relative home would be another folder for the program than for Zode,
    /// which run in different ones: neither goes by it.
    #[test]
    fn a_program_is_not_handed_a_home_that_zode_does_not_go_by() {
        if let Some(shim) = std::env::var_os(SHIM) {
            let mut command = neutral_command(Path::new(&shim));
            return say(&smol::block_on(command.output()).unwrap().stdout);
        }
        let folder = tempfile::tempdir().unwrap();
        let shim = script(
            folder.path(),
            "homes",
            "echo [%CODEX_HOME%] [%CLAUDE_CONFIG_DIR%]",
            "",
        );
        let absolute = folder.path().to_string_lossy().into_owned();
        for (home, handed) in [("made-up-home", ""), (absolute.as_str(), absolute.as_str())] {
            let mut zode = util::command::new_command(std::env::current_exe().unwrap());
            zode.args(["--exact", "--nocapture"])
                .arg(
                    "usage_cli::tests::where_a_shim_looks::\
                     a_program_is_not_handed_a_home_that_zode_does_not_go_by",
                )
                .env(SHIM, &shim.program)
                .env("CODEX_HOME", home)
                .env("CLAUDE_CONFIG_DIR", home);
            let output = smol::block_on(zode.output()).unwrap();
            let printed = String::from_utf8_lossy(&output.stdout).into_owned();
            let expected = format!("shim: [{handed}] [{handed}]");
            assert!(printed.contains(&expected), "{expected}: {printed}");
        }
    }

    /// Whatever folder it is given.
    #[gpui::test]
    async fn a_read_s_shim_finds_none_in_its_own_folder(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        if let Some(shim) = std::env::var_os(SHIM) {
            let call = Call {
                program: shim.into(),
                args: Vec::new(),
                env: Vec::new(),
                deadline: Duration::from_secs(60),
                limit: OUTPUT_LIMIT,
            };
            let folder = std::env::current_dir().unwrap();
            let ran = run(&cx.executor(), &call, &folder).await;
            return say(&ran.ok().expect("it ran").stdout);
        }
        let printed = printed_in_a_project("a_read_s_shim_finds_none_in_its_own_folder");
        assert!(!printed.contains("planted"), "{printed}");
        assert!(printed.contains("installed"), "{printed}");
    }
}
