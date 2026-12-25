use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use base64::Engine as _;
use util::{
    command::{Command, CommandHost},
    paths::PathStyle,
};

use super::*;

pub(crate) const ACCOUNT: &str = "made-up-account-id";
const REFRESH: &str = "made-up-refresh-token";

/// A made-up access token shaped as a JWT, told from others by `name`.
pub(crate) fn token(name: &str, expires_at: Option<i64>) -> String {
    let claims = match expires_at {
        Some(expires_at) => format!(r#"{{"exp":{expires_at},"made_up":"{name}"}}"#),
        None => format!(r#"{{"made_up":"{name}"}}"#),
    };
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
    format!("made-up-header.{claims}.made-up-signature")
}

pub(crate) fn signed_in(token: &str) -> String {
    format!(
        r#"{{"OPENAI_API_KEY":null,"tokens":{{"access_token":"{token}","refresh_token":"{REFRESH}","account_id":"{ACCOUNT}"}}}}"#
    )
}

/// A Codex home in a temp dir, with `contents` as its sign-in.
pub(crate) fn home_with(contents: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("a temp dir");
    std::fs::write(home.path().join("auth.json"), contents).expect("a temp file");
    home
}

/// A remote host whose Codex home is a folder of this machine's: it answers
/// the two sign-in scripts from there, and has no `codex` of its own unless
/// it is given one that fails.
pub(crate) struct FileHost {
    pub(crate) home: PathBuf,
    /// What running `codex` there exits with: 127 is the shell's "not found".
    codex_exit: i32,
    /// The variable handed to each command, in the order they were asked.
    pub(crate) asked: Mutex<Vec<(String, Vec<(String, String)>)>>,
    /// The host's home is there and cannot be entered.
    pub(crate) locked: bool,
    /// The host takes its time over a script for longer than anyone waits.
    pub(crate) hangs: bool,
}

impl FileHost {
    pub(crate) fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            codex_exit: 127,
            asked: Mutex::default(),
            locked: false,
            hangs: false,
        }
    }

    /// The host has a `codex`, and it closes without answering.
    pub(crate) fn with_a_codex_that_fails(mut self) -> Self {
        self.codex_exit = 1;
        self
    }
}

/// A command that is still running half a minute from now.
fn sleeper() -> Command {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("ping");
        command.args(["-n", "30", "127.0.0.1"]);
        command
    } else {
        let mut command = Command::new("sleep");
        command.arg("30");
        command
    };
    command.kill_on_drop(true);
    command
}

fn exit(code: i32) -> Command {
    let mut command = if cfg!(windows) {
        Command::new("cmd")
    } else {
        Command::new("/bin/sh")
    };
    if cfg!(windows) {
        command.args(["/D", "/C", &format!("exit /b {code}")]);
    } else {
        command.args(["-c", &format!("exit {code}")]);
    }
    command
}

/// What the presence script does where there is no sign-in file and there is
/// a config.
fn print_and_report_no_file(file: &Path) -> Command {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/D", "/C", "type"]);
        command.arg(file);
        command.args(["&", "exit", "3"]);
        command
    } else {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "cat -- \"$1\"; exit 3", "sh"]);
        command.arg(file);
        command
    };
    command.kill_on_drop(true);
    command
}

fn print(file: &Path) -> Command {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/D", "/C", "type"]);
        command
    } else {
        Command::new("cat")
    };
    command.arg(file);
    command
}

impl CommandHost for FileHost {
    fn command(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        _cwd: Option<&Path>,
    ) -> anyhow::Result<Command> {
        let script = args.last().copied().unwrap_or_default();
        self.asked.lock().expect("not poisoned").push((
            program.to_string(),
            env.iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        ));
        let file = self.home.join("auth.json");
        let config = self.home.join("config.toml");
        Ok(match program {
            "sh" if self.hangs => sleeper(),
            "sh" if self.locked => exit(4),
            "sh" if !file.exists() && script == HOST_PRESENCE_SCRIPT && config.exists() => {
                print_and_report_no_file(&config)
            }
            "sh" if !file.exists() => exit(3),
            "sh" if script == HOST_READ_SCRIPT => print(&file),
            "sh" => exit(0),
            _ => exit(self.codex_exit),
        })
    }

    fn path_style(&self) -> PathStyle {
        PathStyle::Posix
    }

    fn remote_name(&self) -> Option<String> {
        Some("Ubuntu-22.04".to_string())
    }

    fn environment_variable(&self, name: &str) -> Option<String> {
        (name == "CODEX_HOME").then(|| "/home/made-up/.codex-work".to_string())
    }
}

fn chatgpt(contents: &str) -> Tokens {
    match parse_login(contents.as_bytes()) {
        Some(Login::ChatGpt(tokens)) => tokens,
        other => panic!("expected a ChatGPT sign-in, got {other:?}"),
    }
}

#[test]
fn a_chatgpt_sign_in_gives_its_token_account_and_expiry() {
    let access = token("a", Some(1_800_000_000));
    let tokens = chatgpt(&signed_in(&access));
    assert_eq!(tokens.access_token.as_str(), access);
    assert_eq!(
        tokens.account_id.as_ref().map(|id| id.as_str()),
        Some(ACCOUNT)
    );
    assert_eq!(
        tokens.expires_at.map(|at| at.timestamp()),
        Some(1_800_000_000)
    );

    let opaque = chatgpt(r#"{"tokens":{"access_token":"made-up-opaque"}}"#);
    assert_eq!(opaque.expires_at, None);
    assert!(opaque.account_id.is_none());

    let external = chatgpt(r#"{"auth_mode":"chatgptAuthTokens","tokens":{"access_token":"x"}}"#);
    assert_eq!(external.access_token.as_str(), "x");
}

#[test]
fn a_login_with_no_plan_usage_has_no_token_to_send() {
    for contents in [
        r#"{"OPENAI_API_KEY":"made-up-key","tokens":{"access_token":"x"}}"#,
        r#"{"auth_mode":"apikey","tokens":{"access_token":"x"}}"#,
        r#"{"auth_mode":7,"tokens":{"access_token":"x"}}"#,
        r#"{"personal_access_token":"made-up","tokens":{"access_token":"x"}}"#,
        r#"{"bedrock_api_key":"made-up","tokens":{"access_token":"x"}}"#,
        r#"{"bedrock_access_keys":{},"tokens":{"access_token":"x"}}"#,
        r#"{"tokens":{"access_token":"  "}}"#,
        r#"{"tokens":null}"#,
        r#"{}"#,
    ] {
        assert!(
            matches!(parse_login(contents.as_bytes()), Some(Login::Other)),
            "{contents}"
        );
    }
    for contents in ["", "not json", "[1]", "{\"tokens\":{\"access_token\":"] {
        assert!(parse_login(contents.as_bytes()).is_none(), "{contents}");
    }
}

#[test]
fn a_sign_in_printed_for_a_bug_report_says_nothing_of_itself() {
    let access = token("secret", None);
    let printed = format!("{:?}", parse_login(signed_in(&access).as_bytes()));
    assert_eq!(printed, "Some(ChatGpt(Tokens(..)))");
}

#[gpui::test]
async fn the_file_is_told_present_absent_or_unreadable(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let executor = cx.executor();
    let home = home_with("{}");
    let presence = |source: Source| {
        let executor = executor.clone();
        async move { source.presence(&executor).await }
    };
    assert_eq!(
        presence(Source::Local(home.path().to_path_buf())).await,
        Presence::Present
    );
    assert_eq!(
        presence(Source::Local(home.path().join("nobody"))).await,
        Presence::Absent
    );
    assert_eq!(
        presence(Source::Local(home.path().join("auth.json"))).await,
        Presence::Absent,
        "a file where the home would be"
    );
    // No file system takes a path with a NUL in it.
    assert_eq!(
        presence(Source::Local(PathBuf::from("made\0up"))).await,
        Presence::Unreadable
    );
}

#[gpui::test]
async fn a_file_too_large_to_be_a_sign_in_is_not_read(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let padding = " ".repeat(MAX_AUTH_BYTES as usize);
    let home = home_with(&format!("{}{padding}", signed_in("made-up")));
    let source = Source::Local(home.path().to_path_buf());
    assert!(source.login(&cx.executor()).await.is_none());
}

#[gpui::test]
async fn a_host_s_sign_in_is_read_on_the_host(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let access = token("on-host", None);
    let home = home_with(&signed_in(&access));
    let host = Arc::new(FileHost::new(home.path()));
    let source = Source::Host(HostHome::of(host.clone()));

    assert_eq!(source.presence(&cx.executor()).await, Presence::Present);
    let Some(Login::ChatGpt(tokens)) = source.login(&cx.executor()).await else {
        panic!("the host's sign-in was not read");
    };
    assert_eq!(tokens.access_token.as_str(), access);
    let asked = host.asked.lock().expect("not poisoned").clone();
    assert_eq!(asked.len(), 2);
    for (program, env) in asked {
        assert_eq!(program, "sh");
        assert_eq!(
            env,
            [(
                "CODEX_HOME".to_string(),
                "/home/made-up/.codex-work".to_string()
            )]
        );
    }

    let empty = tempfile::tempdir().expect("a temp dir");
    let source = Source::Host(HostHome::of(Arc::new(FileHost::new(empty.path()))));
    assert_eq!(source.presence(&cx.executor()).await, Presence::Absent);
    assert!(source.login(&cx.executor()).await.is_none());
}

#[gpui::test]
async fn a_host_that_cannot_be_asked_is_not_called_signed_out(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let source = Source::Host(HostHome::of(Arc::new(
        crate::test_support::RecordingHost::disconnected(),
    )));
    assert_eq!(source.presence(&cx.executor()).await, Presence::Present);
    assert!(source.login(&cx.executor()).await.is_none());
}

/// One of the scripts run by a real shell, with `variables` as all it is told
/// of the two it reads.
#[cfg(unix)]
fn run_script(script: &str, variables: &[(&str, &Path)]) -> std::process::Output {
    let mut command = util::command::new_command("/bin/sh");
    command
        .args(["-c", script])
        .env_remove("CODEX_HOME")
        .env_remove("HOME");
    for (name, value) in variables {
        command.env(name, value);
    }
    smol::block_on(command.output()).expect("a shell")
}

#[cfg(unix)]
#[test]
fn the_host_scripts_follow_codex_home() {
    let home = home_with("made-up contents");
    let run = |script: &str, home: &Path| run_script(script, &[("CODEX_HOME", home)]);
    assert_eq!(
        run(HOST_PRESENCE_SCRIPT, home.path()).status.code(),
        Some(0)
    );
    assert_eq!(
        run(HOST_READ_SCRIPT, home.path()).stdout,
        b"made-up contents"
    );
    let empty = tempfile::tempdir().expect("a temp dir");
    for script in [HOST_PRESENCE_SCRIPT, HOST_READ_SCRIPT] {
        assert_eq!(run(script, empty.path()).status.code(), Some(3));
    }
}

/// L7
#[cfg(unix)]
#[test]
fn the_host_scripts_default_to_the_home_folder_and_take_any_path() {
    let base = tempfile::tempdir().expect("a temp dir");
    let spaced = base.path().join("a \"made up\" 'home' $HOME");
    let default = spaced.join(".codex");
    std::fs::create_dir_all(&default).expect("a temp dir");
    std::fs::write(default.join("auth.json"), "made-up contents").expect("a temp file");

    for variables in [
        ("HOME", spaced.as_path()),
        ("CODEX_HOME", default.as_path()),
    ] {
        assert_eq!(
            run_script(HOST_PRESENCE_SCRIPT, &[variables]).status.code(),
            Some(0),
            "{variables:?}"
        );
        assert_eq!(
            run_script(HOST_READ_SCRIPT, &[variables]).stdout,
            b"made-up contents",
            "{variables:?}"
        );
    }

    std::fs::remove_file(default.join("auth.json")).expect("a temp file");
    std::fs::write(default.join("config.toml"), "made-up config").expect("a temp file");
    let output = run_script(HOST_PRESENCE_SCRIPT, &[("HOME", &spaced)]);
    assert_eq!(
        (output.status.code(), output.stdout.as_slice()),
        (Some(3), b"made-up config".as_slice()),
        "with no sign-in file, the config says where it is kept"
    );
}

/// L6
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_entered_is_not_called_signed_out() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = tempfile::tempdir().expect("a temp dir");
    let parent = base.path().join("parent");
    let home = parent.join("codex");
    std::fs::create_dir_all(&home).expect("a temp dir");
    let lock = |folder: &Path, mode: u32| {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode))
            .expect("a temp dir");
    };
    for locked in [&home, &parent] {
        lock(locked, 0o000);
        // Root enters anything, and so has nothing to tell apart here.
        let enforced = std::fs::read_dir(locked).is_err();
        let code = run_script(HOST_PRESENCE_SCRIPT, &[("CODEX_HOME", &home)])
            .status
            .code();
        lock(locked, 0o755);
        if enforced {
            assert_eq!(code, Some(4), "{locked:?}");
        }
    }
    let code = run_script(HOST_PRESENCE_SCRIPT, &[("CODEX_HOME", &home)])
        .status
        .code();
    assert_eq!(code, Some(3));
}

/// L6, as far as the answer goes.
#[gpui::test]
async fn a_host_home_that_cannot_be_entered_is_unreadable(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let home = home_with("{}");
    let mut host = FileHost::new(home.path());
    host.locked = true;
    let source = Source::Host(HostHome::of(Arc::new(host)));
    assert_eq!(source.presence(&cx.executor()).await, Presence::Unreadable);
}

/// L5: a look that ran out of time says nothing of whether there is a sign-in,
/// so nothing is asked with one. A host that could not run the look at all is
/// still the app-server's to speak of.
#[gpui::test]
async fn a_look_at_a_host_that_ran_out_of_time_is_unreadable(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let executor = cx.executor();
    let home = home_with("{}");
    let mut host = FileHost::new(home.path());
    host.hangs = true;
    let source = Source::Host(HostHome::of(Arc::new(host)));

    let look = executor.spawn({
        let executor = executor.clone();
        async move { source.presence(&executor).await }
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(11));

    assert_eq!(look.await, Presence::Unreadable);
}

/// L4
#[gpui::test]
async fn a_look_still_running_is_shared_not_repeated(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let executor = cx.executor();
    let home = home_with("{}");
    let looks = Looks::default();
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (answer, answered) = futures::channel::oneshot::channel::<Presence>();
    let start = |answered: futures::channel::oneshot::Receiver<Presence>| {
        let started = started.clone();
        move || {
            started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { answered.await.unwrap_or(Presence::Unreadable) }
        }
    };
    let first = looks.join(home.path(), &executor, start(answered));

    // A read meanwhile waits on the same look, and gives up on its own time.
    let source = Source::Local(home.path().to_path_buf());
    assert_eq!(
        source.presence_through(&looks, &executor).await,
        Presence::Unreadable,
        "the file is there, but the look under way has not said so"
    );
    let (_again, unused) = futures::channel::oneshot::channel();
    let second = looks.join(home.path(), &executor, start(unused));
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);

    assert!(answer.send(Presence::Present).is_ok());
    assert_eq!(first.await, Presence::Present);
    assert_eq!(second.await, Presence::Present);
    assert_eq!(
        source.presence_through(&looks, &executor).await,
        Presence::Present,
        "over, so the next read looks afresh"
    );
}
