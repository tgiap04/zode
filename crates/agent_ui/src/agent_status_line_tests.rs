use std::path::{Path, PathBuf};

use collections::HashMap;

#[cfg(unix)]
use super::status_line::settings_entry;
use super::{
    status_line::{Report, runs_posix_commands, takes_status_line},
    status_line_launch::{Launch, launch_in},
    status_line_ownership::{Places, managed_directory},
    *,
};

/// A status line the user set up.
const USERS: &str = r#"{"statusLine":{"type":"command","command":"made-up"}}"#;
/// Settings that set no status line.
const OTHER: &str = r#"{"model":"made-up","env":{"statusLine":"not this one"}}"#;

/// Everything a launch reads, all under one temp dir.
struct Disk(tempfile::TempDir);

impl Disk {
    fn new() -> Self {
        let disk = Self(tempfile::tempdir().unwrap());
        std::fs::create_dir_all(disk.path("project")).unwrap();
        disk
    }

    fn path(&self, relative: &str) -> PathBuf {
        dunce::canonicalize(self.0.path()).unwrap().join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn places(&self, cwd: &str) -> Places {
        Places {
            config_home: self.path("config"),
            cwd: self.path(cwd),
            managed: self.path("managed"),
            arguments: Vec::new(),
        }
    }

    fn launch(&self) -> Launch {
        Launch {
            account_home: Some(PathBuf::from("/made/up/account")),
            places: self.places("project"),
            sign_in: None,
        }
    }
}

/// Where Claude reads settings for a session in `project`.
const SETTINGS_FILES: [&str; 6] = [
    "config/settings.json",
    "config/remote-settings.json",
    "project/.claude/settings.json",
    "project/.claude/settings.local.json",
    "managed/managed-settings.json",
    "managed/managed-settings.d/10-made-up.json",
];

#[test]
fn settings_that_set_no_status_line_take_no_place() {
    let disk = Disk::new();
    assert!(!disk.places("project").holds_a_status_line(), "no file");
    for file in SETTINGS_FILES {
        disk.write(file, OTHER);
    }
    disk.write("config/settings.json", &format!("\u{feff}{OTHER}"));
    disk.write("managed/managed-settings.d/notes.txt", "not settings");
    assert!(!disk.places("project").holds_a_status_line());
}

#[test]
fn a_status_line_of_the_users_is_found_wherever_claude_reads_one() {
    for file in SETTINGS_FILES {
        let disk = Disk::new();
        disk.write(file, USERS);
        assert!(disk.places("project").holds_a_status_line(), "{file}");
    }
    let disk = Disk::new();
    disk.write("config/settings.json", &format!("\u{feff}{USERS}"));
    assert!(disk.places("project").holds_a_status_line(), "with a mark");
}

/// Claude keeps the local file at the top of the repository, and at the top of
/// the main checkout for a worktree.
#[test]
fn a_status_line_kept_at_the_top_of_the_repository_is_found() {
    for file in ["settings.json", "settings.local.json"] {
        let disk = Disk::new();
        std::fs::create_dir_all(disk.path("project/.git")).unwrap();
        std::fs::create_dir_all(disk.path("project/nested/deeper")).unwrap();
        assert!(!disk.places("project/nested/deeper").holds_a_status_line());
        disk.write(&format!("project/.claude/{file}"), USERS);
        assert!(
            disk.places("project/nested/deeper").holds_a_status_line(),
            "{file}"
        );
    }
    for pointer in [
        None,
        Some("gitdir: ../main/.git/worktrees/side\n".to_string()),
    ] {
        let disk = Disk::new();
        let pointer = pointer.unwrap_or_else(|| {
            format!(
                "gitdir: {}\n",
                disk.path("main/.git/worktrees/side").display()
            )
        });
        std::fs::create_dir_all(disk.path("main/.git/worktrees/side")).unwrap();
        disk.write("side/.git", &pointer);
        assert!(!disk.places("side").holds_a_status_line());
        disk.write("main/.claude/settings.local.json", USERS);
        assert!(disk.places("side").holds_a_status_line(), "{pointer}");
    }
}

#[test]
fn a_file_that_cannot_be_read_or_parsed_counts_as_the_users() {
    let oversized = format!("{{\"padding\":\"{}\"}}", "x".repeat(2 * 1024 * 1024));
    for file in SETTINGS_FILES {
        for contents in ["{", "[]", "", "// mine\n{}", &oversized] {
            let disk = Disk::new();
            disk.write(file, contents);
            assert!(
                disk.places("project").holds_a_status_line(),
                "{file}: {:.20}",
                contents
            );
        }
        let disk = Disk::new();
        std::fs::create_dir_all(disk.path(file)).unwrap();
        assert!(
            disk.places("project").holds_a_status_line(),
            "{file} is a directory"
        );
    }
    let disk = Disk::new();
    disk.write("managed/managed-settings.d", "not a directory");
    assert!(disk.places("project").holds_a_status_line());

    let disk = Disk::new();
    disk.write("project/.git", "made up");
    assert!(
        disk.places("project").holds_a_status_line(),
        "where the main checkout is cannot be told"
    );
}

#[test]
fn the_managed_settings_of_each_platform() {
    assert_eq!(
        managed_directory("macos", None),
        Path::new("/Library/Application Support/ClaudeCode")
    );
    assert_eq!(
        managed_directory("linux", Some("ignored".into())),
        Path::new("/etc/claude-code")
    );
    assert_eq!(
        managed_directory("windows", Some(r"D:\Apps".into())),
        Path::new(r"D:\Apps").join("ClaudeCode")
    );
    assert_eq!(
        managed_directory("windows", None),
        Path::new(r"C:\Program Files").join("ClaudeCode")
    );
}

fn launched(
    environment: &[(&str, &str)],
    own: &[(&str, &str)],
    account_home: Option<&str>,
) -> Option<Launch> {
    let environment: HashMap<String, String> = environment
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    launch_in(
        &environment,
        |wanted| {
            own.iter()
                .find(|(name, _)| *name == wanted)
                .map(|(_, value)| value.to_string())
        },
        Path::new("/users/made-up"),
        Path::new("/work/project"),
        account_home.map(Path::new),
    )
}

#[test]
fn a_launch_reads_the_settings_of_the_account_it_runs_under() {
    let own = launched(&[], &[], None).expect("the CLI's own sign-in");
    assert_eq!(own.account_home, None);
    assert_eq!(own.places.config_home, Path::new("/users/made-up/.claude"));
    assert_eq!(own.places.cwd, Path::new("/work/project"));

    // A full path on either system, unlike `/moved`.
    let folder = std::env::temp_dir().join("made-up-moved");
    let moved = [("CLAUDE_CONFIG_DIR", folder.to_str().expect("a plain path"))];
    let own = launched(&moved, &moved, None).expect("moved for Zode too");
    assert_eq!(own.places.config_home, folder);

    for environment in [&[][..], &[("CLAUDE_CONFIG_DIR", "/accounts/work")][..]] {
        let work = launched(environment, &[], Some("/accounts/work")).expect("an account");
        assert_eq!(work.account_home, Some("/accounts/work".into()));
        assert_eq!(work.places.config_home, Path::new("/accounts/work"));
    }
}

/// The CLI takes a relative home from the folder it runs in, and Zode goes by
/// the default one: the tab's numbers would be taken for the wrong account's.
#[test]
fn a_relative_config_home_gets_no_status_line() {
    for home in ["made-up-home", "./made-up-home", "../made-up-home"] {
        let relative = [("CLAUDE_CONFIG_DIR", home)];
        for environment in [&[][..], &relative[..]] {
            assert!(
                launched(environment, &relative, None).is_none(),
                "{home} {environment:?}"
            );
        }
        // Zode names an account it starts by its full path.
        let work = [("CLAUDE_CONFIG_DIR", "/accounts/work")];
        assert!(launched(&work, &relative, Some("/accounts/work")).is_some());
    }
}

#[test]
fn an_environment_that_reports_another_accounts_numbers_gets_no_status_line() {
    let token = [("CLAUDE_CODE_OAUTH_TOKEN", "made-up")];
    for account_home in [None, Some("/accounts/work")] {
        for environment in [[("CLAUDE_CONFIG_DIR", "/elsewhere")], token] {
            assert!(
                launched(&environment, &[], account_home).is_none(),
                "{environment:?} {account_home:?}"
            );
        }
        assert!(launched(&[], &token, account_home).is_none());
        // As the polling has it: a key or an endpoint of the user's own counts
        // for the CLI's sign-in, and Zode clears them for an account it starts.
        for environment in [
            [("ANTHROPIC_API_KEY", "made-up")],
            [("ANTHROPIC_AUTH_TOKEN", "made-up")],
            [("ANTHROPIC_BASE_URL", "http://made-up")],
        ] {
            for (project, zode) in [(&environment[..], &[][..]), (&[][..], &environment[..])] {
                assert_eq!(
                    launched(project, zode, account_home).is_some(),
                    account_home.is_some(),
                    "{environment:?} {account_home:?}"
                );
            }
        }
        // Zode empties them for an account launch, which unsets them.
        assert!(launched(&[("CLAUDE_CODE_OAUTH_TOKEN", "")], &[], account_home).is_some());
    }
}

#[test]
fn only_a_cli_known_to_be_new_enough_takes_a_status_line() {
    assert!(takes_status_line(Ok((2, 1, 80))));
    assert!(takes_status_line(Ok((2, 1, 357))));
    assert!(takes_status_line(Ok((3, 0, 0))));
    assert!(!takes_status_line(Ok((2, 1, 79))));
    assert!(!takes_status_line(Ok((2, 0, 999))));
    assert!(!takes_status_line(Err(anyhow::anyhow!("made up"))));
}

fn settings_of(launch: &HookLaunch) -> serde_json::Value {
    let path = launch.args[0]
        .strip_prefix("--settings=")
        .expect("a settings file");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn the_status_line_goes_beside_the_hooks_of_a_claude_tab() {
    let disk = Disk::new();
    let (_hooks, launch) =
        AgentHooks::create_with_status_line(HookedAgent::Claude, Some(disk.launch())).unwrap();
    let settings = settings_of(&launch);
    assert_eq!(settings["statusLine"]["type"], "command");
    assert!(
        settings["statusLine"]["command"]
            .as_str()
            .is_some_and(|command| command.contains("statusline.tmp")),
        "{settings}"
    );
    assert_eq!(
        settings["hooks"].as_object().unwrap().len(),
        CLAUDE_EVENTS.len()
    );

    let (_hooks, launch) = AgentHooks::create(HookedAgent::Claude).unwrap();
    assert_eq!(settings_of(&launch).get("statusLine"), None);
}

/// A CLI that answers `--version` the way `script` does.
#[cfg(unix)]
fn fake_claude(disk: &Disk, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    disk.write("bin/claude", &format!("#!/bin/sh\n{script}\n"));
    let path = disk.path("bin/claude");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[gpui::test]
async fn a_claude_tab_gets_a_status_line_only_where_it_takes_nobodys_place(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let executor = cx.executor();
    for (script, users, expected) in [
        ("echo '2.1.80 (Claude Code)'", false, true),
        ("echo '2.1.79 (Claude Code)'", false, false),
        ("echo 'made up'", false, false),
        ("exit 1", false, false),
        ("echo '2.1.80 (Claude Code)'", true, false),
    ] {
        let disk = Disk::new();
        if users {
            disk.write("project/.claude/settings.local.json", USERS);
        }
        let binary = fake_claude(&disk, script);
        let (_hooks, launch) = crate::agent_hooks_launch::prepare(
            HookedAgent::Claude,
            &binary,
            Some(disk.launch()),
            &executor,
        )
        .await
        .expect("the hooks, whatever the CLI is");
        let settings = settings_of(&launch);
        assert_eq!(
            settings.get("statusLine").is_some(),
            expected,
            "{script}, the user's own: {users}"
        );
        assert_eq!(
            settings["hooks"].as_object().unwrap().len(),
            CLAUDE_EVENTS.len()
        );
        let theirs = std::fs::read_to_string(disk.path("project/.claude/settings.local.json"));
        assert_eq!(
            theirs.ok().as_deref(),
            users.then_some(USERS),
            "not written"
        );
    }
}

/// Runs the command the way Claude runs it: the report on stdin.
#[cfg(unix)]
fn run(command: &str, report: &str) -> std::process::Output {
    smol::block_on(async {
        use smol::io::AsyncWriteExt as _;

        let mut child = smol::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(smol::process::Stdio::piped())
            .stdout(smol::process::Stdio::piped())
            .stderr(smol::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // A command with nowhere to write ends without reading, maybe before
        // the report is sent.
        match stdin.write_all(report.as_bytes()).await {
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
            written => written.unwrap(),
        }
        drop(stdin);
        child.output().await.unwrap()
    })
}

#[test]
#[cfg(unix)]
fn the_status_line_keeps_the_last_report_and_prints_nothing() {
    use std::os::unix::fs::MetadataExt as _;

    let disk = Disk::new();
    let directory = disk.path(r#"it's a "tab" $HOME `dir`"#);
    std::fs::create_dir_all(&directory).unwrap();
    let entry = settings_entry(&directory);
    let command = entry["command"].as_str().expect("a command");
    let file = directory.join("statusline");

    let mut inodes = Vec::new();
    for report in [r#"{"first":1}"#, r#"{"second":"a longer one"}"#] {
        let output = run(command, report);
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), report);
        inodes.push(std::fs::metadata(&file).unwrap().ino());
    }
    assert!(!directory.join("statusline.tmp").exists());
    // Moved into place, so a reader never sees half of one.
    assert_ne!(inodes[0], inodes[1]);

    // A directory that is gone, as after Zode quit on a CLI left running.
    let gone = settings_entry(&disk.path("gone"));
    let output = run(gone["command"].as_str().unwrap(), "{}");
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn a_report_is_taken_once_for_each_change_and_only_while_it_is_small() {
    let disk = Disk::new();
    let (mut hooks, _) =
        AgentHooks::create_with_status_line(HookedAgent::Claude, Some(disk.launch())).unwrap();
    let file = hooks.events_path().with_file_name("statusline");
    let taken = |contents: Vec<u8>| Report {
        contents,
        account_home: Some(PathBuf::from("/made/up/account")),
        sign_in: None,
    };
    assert_eq!(hooks.take_status_line(), None, "nothing reported yet");

    let limit = agent_usage::MAX_STATUS_LINE_BYTES;
    for report in [vec![b'a'; 3], vec![b'b'; 5], vec![b'c'; limit]] {
        std::fs::write(&file, &report).unwrap();
        assert_eq!(hooks.take_status_line(), Some(taken(report)));
        assert_eq!(hooks.take_status_line(), None, "already taken");
    }
    std::fs::write(&file, vec![b'd'; limit + 1]).unwrap();
    assert_eq!(hooks.take_status_line(), None, "too large to be a report");

    for (agent, launch) in [
        (HookedAgent::Claude, None),
        (HookedAgent::Codex, Some(disk.launch())),
    ] {
        let (mut hooks, _) = AgentHooks::create_with_status_line(agent, launch).unwrap();
        std::fs::write(hooks.events_path().with_file_name("statusline"), "{}").unwrap();
        assert_eq!(hooks.take_status_line(), None, "{agent:?}");
    }
}

/// Each moves a session to a credential or an endpoint of its own, or to
/// another config home.
const SIGN_IN_VARIABLES: [&str; 12] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CONFIG_DIR",
];

/// Each has the CLI bill another provider than the plan the bar shows.
const OTHER_PROVIDERS: [&str; 7] = [
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_GATEWAY",
];

#[test]
fn settings_that_move_a_session_to_another_sign_in_rule_the_status_line_out() {
    for file in SETTINGS_FILES {
        let holds = |contents: &str| {
            let disk = Disk::new();
            disk.write(file, contents);
            disk.places("project").holds_a_status_line()
        };
        for name in SIGN_IN_VARIABLES {
            assert!(
                holds(&format!(r#"{{"env":{{"{name}":"made-up"}}}}"#)),
                "{file}: {name}"
            );
        }
        assert!(
            holds(r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":1}}"#),
            "{file}: not a string"
        );
        assert!(holds(r#"{"apiKeyHelper":"/made/up/helper"}"#), "{file}");
        assert!(
            !holds(r#"{"env":{"ANTHROPIC_API_KEY":"","EDITOR":"made-up"},"apiKeyHelper":null}"#),
            "{file}: nothing set"
        );
    }
}

/// Zode cannot unset these for an account it starts, and no plan is spent.
#[test]
fn another_provider_in_the_environment_gets_no_status_line() {
    for account_home in [None, Some("/accounts/work")] {
        for name in OTHER_PROVIDERS {
            let variable = [(name, "1")];
            assert!(
                launched(&variable, &[], account_home).is_none(),
                "{name} {account_home:?}"
            );
            assert!(
                launched(&[], &variable, account_home).is_none(),
                "{name} {account_home:?}"
            );
        }
    }
}

/// The reason is logged, and a path names the user and their projects.
#[test]
fn the_reason_names_the_place_and_no_path() {
    let places = [
        "user settings",
        "server-managed settings",
        "project settings",
        "project local settings",
        "managed settings",
        "managed settings",
    ];
    for (file, place) in SETTINGS_FILES.into_iter().zip(places) {
        for contents in [USERS, "{"] {
            let disk = Disk::new();
            disk.write(file, contents);
            let reason = disk.places("project").refusal().expect("a reason");
            assert!(reason.starts_with(place), "{file}: {reason}");
            let root = disk.path("").to_string_lossy().into_owned();
            assert!(!reason.contains(root.trim_end_matches('/')), "{reason}");
        }
    }
    let disk = Disk::new();
    disk.write("project/.git", "made up");
    let reason = disk.places("project").refusal().expect("a reason");
    let root = disk.path("").to_string_lossy().into_owned();
    assert!(!reason.contains(root.trim_end_matches('/')), "{reason}");
}

#[test]
fn settings_the_command_already_passes_are_looked_at_too() {
    let disk = Disk::new();
    disk.write("project/mine.json", USERS);
    disk.write("project/plain.json", OTHER);
    disk.write("project/broken.json", "{");
    let holds = |arguments: &[&str]| {
        let mut places = disk.places("project");
        places.arguments = arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect();
        places.holds_a_status_line()
    };
    let absolute = disk
        .path("project/mine.json")
        .to_string_lossy()
        .into_owned();
    let inline = format!("--settings={USERS}");
    for theirs in [
        &["--settings", "mine.json"][..],
        &["--resume", "made-up", "--settings=mine.json"],
        &["--settings", &absolute],
        &["--settings", "broken.json"],
        &["--settings", "missing.json"],
        &["--settings"],
        &["--settings", USERS],
        &[&inline],
        &["--settings", "{"],
        &["--settings", r#"{"apiKeyHelper":"made-up"}"#],
        &["--settings", "plain.json", "--settings", "mine.json"],
    ] {
        assert!(holds(theirs), "{theirs:?}");
    }
    for none in [
        &[][..],
        &["--resume", "made-up"],
        &["--settings", "plain.json"],
        &["--settings", OTHER],
    ] {
        assert!(!holds(none), "{none:?}");
    }
}

/// Claude Code runs the command in PowerShell where there is no Git Bash, which
/// cannot read it.
#[test]
fn on_windows_the_status_line_needs_git_bash() {
    let disk = Disk::new();
    disk.write("git/bin/bash.exe", "");
    let bash = disk.path("git/bin/bash.exe").to_string_lossy().into_owned();
    let none = || None;
    let installed = || Some(bash.clone());
    assert!(runs_posix_commands("linux", None, none));
    assert!(runs_posix_commands("macos", None, none));
    assert!(!runs_posix_commands("windows", None, none));
    assert!(runs_posix_commands("windows", None, installed));
    assert!(runs_posix_commands("windows", Some(&bash), none));
    assert!(runs_posix_commands("windows", Some(""), installed));
    assert!(
        !runs_posix_commands("windows", Some("/made/up/bash.exe"), installed),
        "the one Claude Code is told to use is not there"
    );
}
