//! Pointing an agent about to launch at the account the user chose for it.

use std::{
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use agent_toolkit::accounts::{self, Account, Accounts, Provider};
use anyhow::{Context as _, Result};
use collections::HashMap;
use gpui::{App, Global};
use project::agent_server_store::{AgentId, CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID};
use task::{Shell, SpawnInTerminal, TaskId};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AccountLaunch {
    pub(crate) home: PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

pub(crate) fn provider(agent: &AgentId) -> Option<Provider> {
    match agent.as_ref() {
        CLAUDE_CODE_AGENT_ID => Some(Provider::Claude),
        CODEX_AGENT_ID => Some(Provider::Codex),
        _ => None,
    }
}

/// `None` when the agent runs under its CLI's own sign-in. Blocking.
pub(crate) fn prepare(agent: &AgentId) -> Result<Option<AccountLaunch>> {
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
    let (Some(provider), Some(home)) = (provider(agent), home) else {
        return Ok(None);
    };
    let accounts: Accounts = agent_toolkit::store::load(&accounts::file())?;
    let root = accounts::root();
    let account = accounts
        .accounts
        .iter()
        .filter(|account| account.provider == provider)
        .find(|account| accounts::home(&root, account).is_ok_and(|other| other == home))
        .context("That account was removed")?;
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
    account: &Account,
    program: &Path,
    launch: AccountLaunch,
) -> SpawnInTerminal {
    let label = format!("Sign in: {}", account.label);
    let args = account.provider.sign_in_args();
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
        id: TaskId(format!("agent-sign-in:{}", account.id)),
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

fn posix_line(program: &Path, args: &[&str], env: &[(String, String)]) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let mut line: String = env
        .iter()
        .filter(|(name, _)| is_variable_name(name))
        .map(|(name, value)| format!("{name}={} ", quote(value)))
        .collect();
    line.push_str(&quote(&program.to_string_lossy()));
    for arg in args {
        line.push_str(&format!(" {}", quote(arg)));
    }
    line
}

/// The accounts a terminal is signing in to now, by id. An entry lasts as long
/// as what [`signing_in`] gave for it, however the terminal ends.
#[derive(Default)]
struct SignIns(HashMap<String, Weak<()>>);

impl Global for SignIns {}

pub(crate) fn signing_in(account: &Account, cx: &mut App) -> Rc<()> {
    let sign_ins = &mut cx.default_global::<SignIns>().0;
    sign_ins.retain(|_, sign_in| sign_in.strong_count() > 0);
    if let Some(sign_in) = sign_ins.get(&account.id).and_then(Weak::upgrade) {
        return sign_in;
    }
    let sign_in = Rc::new(());
    sign_ins.insert(account.id.clone(), Rc::downgrade(&sign_in));
    sign_in
}

/// Why the account cannot be taken away now, as far as this Zode's tabs and
/// terminals go.
pub(crate) fn in_use(account: &Account, home: &Path, cx: &App) -> Option<String> {
    let signing_in = cx
        .try_global::<SignIns>()
        .and_then(|sign_ins| sign_ins.0.get(&account.id))
        .is_some_and(|sign_in| sign_in.strong_count() > 0);
    if signing_in {
        return Some(format!(
            "A terminal is signing in to {}. Finish or close it first.",
            account.label
        ));
    }
    crate::all_agent_tabs(cx)
        .iter()
        .any(|tab| tab.read(cx).runs_under(home, cx))
        .then(|| {
            format!(
                "An open agent is running under {}. Close it first.",
                account.label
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

    #[gpui::test]
    fn an_account_is_in_use_while_a_terminal_signs_in_to_it(cx: &mut gpui::TestAppContext) {
        let mut accounts = Accounts::default();
        let account = accounts.add(Provider::Claude, "Work");
        let other = accounts.add(Provider::Claude, "Home");
        let home = Path::new("/nowhere");
        cx.update(|cx| {
            assert_eq!(in_use(&account, home, cx), None);
            let first = signing_in(&account, cx);
            let second = signing_in(&account, cx);
            drop(first);
            assert!(in_use(&account, home, cx).is_some_and(|why| why.contains("Work")));
            assert_eq!(in_use(&other, home, cx), None);
            drop(second);
            assert_eq!(in_use(&account, home, cx), None);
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
        let task = sign_in_task(&account, &program, launch);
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
