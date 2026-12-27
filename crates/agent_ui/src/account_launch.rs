//! Pointing an agent about to launch at the account the user chose for it.

use std::{
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use agent_toolkit::accounts::{self, Account, Accounts, Provider};
use anyhow::{Context as _, Result};
use collections::HashMap;
use gpui::{App, Global};
use i18n::{mark, tr};
use project::agent_server_store::{AgentId, CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID};
use task::{Shell, SpawnInTerminal, TaskId};

pub(crate) mod separate;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AccountLaunch {
    pub(crate) home: PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

/// `None` for an agent with no accounts, and for one whose accounts have no
/// usage or limits to follow: those are [`separate`].
pub(crate) fn provider(agent: &AgentId) -> Option<Provider> {
    match agent.as_ref() {
        CLAUDE_CODE_AGENT_ID => Some(Provider::Claude),
        CODEX_AGENT_ID => Some(Provider::Codex),
        _ => None,
    }
}

/// Whether an agent of this kind may run under another account than its CLI's
/// own.
pub(crate) fn has_accounts(agent: &AgentId) -> bool {
    provider(agent).is_some() || separate::cli(agent).is_some()
}

/// What an agent about to start runs under. `chosen` is the account of its last
/// launch when it is to stay there, and `resumes` the session it carries on or
/// branches off, which some CLIs find under one account only. Blocking.
pub(crate) fn prepare_launch(
    agent: &AgentId,
    chosen: Option<Option<PathBuf>>,
    resumes: Option<&str>,
) -> Result<Option<AccountLaunch>> {
    match account_for(agent, chosen, resumes) {
        AccountFor::NewSession => prepare(agent),
        AccountFor::Home(home) => prepare_home(agent, home),
        AccountFor::Session(session) => account_of_session(agent, session),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AccountFor<'a> {
    /// The one in use.
    NewSession,
    Home(Option<PathBuf>),
    /// The one that holds it.
    Session(&'a str),
}

fn account_for<'a>(
    agent: &AgentId,
    chosen: Option<Option<PathBuf>>,
    resumes: Option<&'a str>,
) -> AccountFor<'a> {
    match (separate::cli(agent), resumes, chosen) {
        (Some(_), Some(session), _) => AccountFor::Session(session),
        (_, _, Some(home)) => AccountFor::Home(home),
        (_, _, None) => AccountFor::NewSession,
    }
}

/// The account to run a command about the session `id` under, `None` when that
/// is the CLI's own. Blocking.
pub(crate) fn account_of_session(agent: &AgentId, id: &str) -> Result<Option<AccountLaunch>> {
    let Some(cli) = separate::cli(agent) else {
        return Ok(None);
    };
    prepare_home(agent, separate::home_holding(cli, id)?)
}

/// `None` when the agent runs under its CLI's own sign-in. Blocking.
fn prepare(agent: &AgentId) -> Result<Option<AccountLaunch>> {
    if let Some(cli) = separate::cli(agent) {
        return separate::prepare(cli);
    }
    let Some(provider) = provider(agent) else {
        return Ok(None);
    };
    let accounts: Accounts = agent_toolkit::store::load(&accounts::file())?;
    prepare_in(
        provider,
        &accounts,
        &accounts::root(),
        &provider.default_home(),
        set_variables(),
    )
}

/// A Codex session that ran under one of the accounts, each of which lists only
/// its own. Blocking.
pub(crate) fn find_codex_session(id: &str) -> Result<Option<agent_sessions::SessionSummary>> {
    use agent_sessions::SessionProvider as _;

    let accounts: Accounts = agent_toolkit::store::load(&accounts::file())?;
    let root = accounts::root();
    for account in &accounts.accounts {
        if account.provider != Provider::Codex {
            continue;
        }
        let home = accounts::home(&root, account)?;
        // One that was not used yet has no list.
        let found = agent_sessions::CodexProvider::new(home).find(id);
        if let Ok(Some(session)) = found {
            return Ok(Some(session));
        }
    }
    Ok(None)
}

/// Under the account whose config home is `home` whether or not it is the one
/// in use. For `None` the launch is left as it is, which is the CLI's own
/// sign-in whatever is in use now. Blocking.
pub(crate) fn prepare_home(
    agent: &AgentId,
    home: Option<std::path::PathBuf>,
) -> Result<Option<AccountLaunch>> {
    let Some(home) = home else {
        return Ok(None);
    };
    if let Some(cli) = separate::cli(agent) {
        return separate::prepare_home(cli, &home).map(Some);
    }
    let Some(provider) = provider(agent) else {
        return Ok(None);
    };
    let accounts: Accounts = agent_toolkit::store::load(&accounts::file())?;
    let root = accounts::root();
    let account = accounts
        .accounts
        .iter()
        .filter(|account| account.provider == provider)
        .find(|account| accounts::home(&root, account).is_ok_and(|other| other == home))
        .context(mark("That account was removed"))?;
    prepare_account(account).map(Some)
}

fn prepare_in(
    provider: Provider,
    accounts: &Accounts,
    root: &Path,
    own_home: &Path,
    set_variables: Vec<String>,
) -> Result<Option<AccountLaunch>> {
    let Some(account) = accounts.selected(provider) else {
        return Ok(None);
    };
    launch_under(account, root, own_home, set_variables).map(Some)
}

/// For `account` whether or not it is the one in use. Blocking.
pub(crate) fn prepare_account(account: &Account) -> Result<AccountLaunch> {
    launch_under(
        account,
        &accounts::root(),
        &account.provider.default_home(),
        set_variables(),
    )
}

fn set_variables() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect()
}

fn launch_under(
    account: &Account,
    root: &Path,
    own_home: &Path,
    set_variables: Vec<String>,
) -> Result<AccountLaunch> {
    let provider = account.provider;
    let home = accounts::home(root, account)?;
    accounts::prepare_home(provider, own_home, &home)?;
    // A task's environment can set a variable and not unset one; these CLIs
    // take an empty one as absent.
    let mut env: Vec<(String, String)> = accounts::conflicting_variables(provider, set_variables)
        .into_iter()
        .map(|name| (name, String::new()))
        .collect();
    env.push((
        provider.home_variable().to_string(),
        home.to_string_lossy().into_owned(),
    ));
    Ok(AccountLaunch { home, env })
}

/// Has `program`, the account's CLI, sign in under it.
///
/// A terminal task goes through a shell, and one in a project with a Python
/// environment through a second, both of which can read the user's profile.
/// One that exports `CLAUDE_CONFIG_DIR` or a key would have the CLI replace
/// another sign-in than the account's. So the variables are set again on the
/// command line itself, after any profile. The shell is a plain one whatever
/// the user's is, so that what is quoted here is quoted for the right one.
pub(crate) fn sign_in_task(
    id: &str,
    label: &str,
    program: &Path,
    args: &[&str],
    launch: AccountLaunch,
) -> SpawnInTerminal {
    let label = tr!("Sign in: {label}", label);
    let (shell, command) = if cfg!(windows) {
        let shell = Shell::WithArguments {
            program: "powershell.exe".into(),
            args: vec!["-NoProfile".into()],
            title_override: None,
        };
        (shell, powershell_line(program, args, &launch.env))
    } else {
        let shell = Shell::Program("/bin/sh".into());
        (shell, posix_line(program, args, &launch.env))
    };
    SpawnInTerminal {
        id: TaskId(format!("agent-sign-in:{id}")),
        full_label: label.clone(),
        command_label: label.clone(),
        label,
        command: Some(command),
        env: launch.env.into_iter().collect(),
        shell,
        show_summary: true,
        ..SpawnInTerminal::default()
    }
}

/// A name neither shell reads as anything else. The names come from the
/// environment, which can hold any.
fn is_variable_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn powershell_line(program: &Path, args: &[&str], env: &[(String, String)]) -> String {
    let quote = |text: &str| {
        let mut quoted = String::from("'");
        for character in text.chars() {
            // It takes the curly ones for quotes too.
            if matches!(character, '\'' | '\u{2018}'..='\u{201b}') {
                quoted.push(character);
            }
            quoted.push(character);
        }
        quoted.push('\'');
        quoted
    };
    let mut line: String = env
        .iter()
        .filter(|(name, _)| is_variable_name(name))
        .map(|(name, value)| format!("$env:{name}={}; ", quote(value)))
        .collect();
    line.push_str(&format!("& {}", quote(&program.to_string_lossy())));
    for arg in args {
        line.push_str(&format!(" {}", quote(arg)));
    }
    line
}

fn posix_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// What to put before a command for it alone to have these set.
fn posix_variables(env: &[(String, String)]) -> String {
    env.iter()
        .filter(|(name, _)| is_variable_name(name))
        .map(|(name, value)| format!("{name}={} ", posix_quote(value)))
        .collect()
}

fn posix_line(program: &Path, args: &[&str], env: &[(String, String)]) -> String {
    let mut line = posix_variables(env);
    line.push_str(&posix_quote(&program.to_string_lossy()));
    for arg in args {
        line.push_str(&format!(" {}", posix_quote(arg)));
    }
    line
}

/// The accounts a terminal is signing in to now, by id. An entry lasts as long
/// as what [`signing_in`] gave for it, however the terminal ends.
#[derive(Default)]
struct SignIns(HashMap<String, Weak<()>>);

impl Global for SignIns {}

pub(crate) fn signing_in(id: &str, cx: &mut App) -> Rc<()> {
    let sign_ins = &mut cx.default_global::<SignIns>().0;
    sign_ins.retain(|_, sign_in| sign_in.strong_count() > 0);
    if let Some(sign_in) = sign_ins.get(id).and_then(Weak::upgrade) {
        return sign_in;
    }
    let sign_in = Rc::new(());
    sign_ins.insert(id.to_string(), Rc::downgrade(&sign_in));
    sign_in
}

/// Why the account cannot be taken away now, as far as this Zode's tabs and
/// terminals go.
pub(crate) fn in_use(id: &str, label: &str, home: &Path, cx: &App) -> Option<String> {
    let signing_in = cx
        .try_global::<SignIns>()
        .and_then(|sign_ins| sign_ins.0.get(id))
        .is_some_and(|sign_in| sign_in.strong_count() > 0);
    if signing_in {
        return Some(tr!(
            "A terminal is signing in to {label}. Finish or close it first.",
            label
        ));
    }
    crate::all_agent_tabs(cx)
        .iter()
        .any(|tab| tab.read(cx).runs_under(home, cx))
        .then(|| {
            tr!(
                "An open agent is running under {label}. Close it first.",
                label
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chosen_account_changes_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        let mut accounts = Accounts::default();
        let account = accounts.add(Provider::Claude, "Work");
        let prepare = |accounts: &Accounts, provider| {
            prepare_in(
                provider,
                accounts,
                &dir.path().join("accounts"),
                &own,
                vec!["ANTHROPIC_API_KEY".into(), "PATH".into()],
            )
            .unwrap()
        };
        assert_eq!(prepare(&accounts, Provider::Claude), None);

        accounts
            .select(Provider::Claude, Some(&account.id))
            .unwrap();
        assert_eq!(prepare(&accounts, Provider::Codex), None);
        let launch = prepare(&accounts, Provider::Claude).unwrap();
        assert!(launch.home.join("projects").exists());
        let value = |name: &str| {
            launch
                .env
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(value("ANTHROPIC_API_KEY"), Some(String::new()));
        assert_eq!(value("CLAUDE_CODE_OAUTH_TOKEN"), Some(String::new()));
        assert_eq!(
            value("CLAUDE_CONFIG_DIR"),
            Some(launch.home.display().to_string())
        );
        assert_eq!(value("PATH"), None);
    }

    #[test]
    fn no_home_is_the_clis_own_sign_in_whatever_is_in_use() {
        for agent in [CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID] {
            assert_eq!(prepare_home(&AgentId::new(agent), None).unwrap(), None);
        }
    }

    /// Claude Code's and Codex's accounts share their sessions, so there the
    /// account in use may take one over. The others' hold their own.
    #[test]
    fn a_resumed_session_goes_to_the_account_that_holds_it() {
        let work = Some(PathBuf::from("/accounts/work"));
        let opencode = AgentId::new(project::OPENCODE_AGENT_ID);
        let claude = AgentId::new(CLAUDE_CODE_AGENT_ID);
        for chosen in [None, Some(None), Some(work.clone())] {
            assert_eq!(
                account_for(&opencode, chosen, Some("ses_1")),
                AccountFor::Session("ses_1")
            );
        }
        assert_eq!(
            account_for(&opencode, None, None),
            AccountFor::NewSession,
            "a new one is under the account in use"
        );
        assert_eq!(
            account_for(&opencode, Some(work.clone()), None),
            AccountFor::Home(work.clone())
        );
        assert_eq!(
            account_for(&claude, None, Some("0b1c")),
            AccountFor::NewSession
        );
        assert_eq!(
            account_for(&claude, Some(work.clone()), Some("0b1c")),
            AccountFor::Home(work)
        );
    }

    #[gpui::test]
    fn an_account_is_in_use_while_a_terminal_signs_in_to_it(cx: &mut gpui::TestAppContext) {
        let mut accounts = Accounts::default();
        let account = accounts.add(Provider::Claude, "Work");
        let other = accounts.add(Provider::Claude, "Home");
        let home = Path::new("/nowhere");
        cx.update(|cx| {
            let in_use =
                |account: &Account, cx: &App| in_use(&account.id, &account.label, home, cx);
            assert_eq!(in_use(&account, cx), None);
            let first = signing_in(&account.id, cx);
            let second = signing_in(&account.id, cx);
            drop(first);
            assert!(in_use(&account, cx).is_some_and(|why| why.contains("Work")));
            assert_eq!(in_use(&other, cx), None);
            drop(second);
            assert_eq!(in_use(&account, cx), None);
        });
    }

    /// Run the way the terminal panel runs a task, with variables a profile
    /// would have set in the way.
    #[test]
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn a_sign_in_runs_under_its_account_from_any_path() {
        let dir = tempfile::tempdir().unwrap();
        let place = dir.path().join("it's & odd $HOME (x86)");
        std::fs::create_dir_all(&place).unwrap();
        let (name, script) = if cfg!(windows) {
            (
                "claude.cmd",
                "@echo %1 %2 [%CLAUDE_CONFIG_DIR%] [%ANTHROPIC_API_KEY%]>\"%~dp0seen.txt\"\r\n",
            )
        } else {
            (
                "claude",
                "#!/bin/sh\necho \"$1 $2 [$CLAUDE_CONFIG_DIR] [$ANTHROPIC_API_KEY]\" \
                 > \"$(dirname \"$0\")/seen.txt\"\n",
            )
        };
        let program = place.join(name);
        std::fs::write(&program, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let account = Accounts::default().add(Provider::Claude, "Work");
        let launch = AccountLaunch {
            home: "the account's".into(),
            env: vec![
                ("ANTHROPIC_API_KEY".into(), String::new()),
                ("CLAUDE_CONFIG_DIR".into(), "the account's".into()),
            ],
        };
        let args = account.provider.sign_in_args();
        let task = sign_in_task(&account.id, &account.label, &program, args, launch);
        let prepared = terminal_view::terminal_panel::prepare_task_for_spawn(
            &task,
            &task.shell,
            cfg!(windows),
        );
        let status = util::command::new_std_command(prepared.command.unwrap())
            .args(prepared.args)
            .env("CLAUDE_CONFIG_DIR", "the profile's")
            .env("ANTHROPIC_API_KEY", "the profile's")
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(place.join("seen.txt"))
                .unwrap()
                .trim(),
            "auth login [the account's] []"
        );
    }

    #[test]
    fn a_line_is_quoted_for_the_shell_that_reads_it() {
        let program = Path::new("/a b/it's");
        let env = [
            ("HOME_DIR".to_string(), "/x y".to_string()),
            ("BAD NAME;x".to_string(), "1".to_string()),
        ];
        assert_eq!(
            posix_line(program, &["login"], &env),
            r"HOME_DIR='/x y' '/a b/it'\''s' 'login'"
        );
        assert_eq!(
            powershell_line(Path::new("C:/it\u{2019}s"), &["login"], &env),
            "$env:HOME_DIR='/x y'; & 'C:/it\u{2019}\u{2019}s' 'login'"
        );
    }
}
