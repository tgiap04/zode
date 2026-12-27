//! The accounts of the CLIs that keep sessions beside the sign-in. An agent can
//! carry a session on only under the account that holds it.

use std::path::{Path, PathBuf};

use agent_sessions::{AccountStore, AgentCommand, AgentKind, SessionHolder, SessionSummary};
use agent_toolkit::{
    accounts::root,
    separate_accounts::{self, Account, Accounts, Cli},
};
use anyhow::{Context as _, Result, bail};
use i18n::{mark, tr_message};
use project::agent_server_store::{AgentId, OPENCODE_AGENT_ID};

use super::{AccountLaunch, set_variables};

const DEVIN_AGENT_ID: &str = "devin";
const KIMI_AGENT_ID: &str = "kimi";

pub(crate) fn cli(agent: &AgentId) -> Option<Cli> {
    Cli::ALL
        .into_iter()
        .filter(|cli| cli.has_accounts_here())
        .find(|cli| agent_of(*cli) == agent.as_ref())
}

pub(crate) fn agent_of(cli: Cli) -> &'static str {
    match cli {
        Cli::OpenCode => OPENCODE_AGENT_ID,
        Cli::Devin => DEVIN_AGENT_ID,
        Cli::Kimi => KIMI_AGENT_ID,
    }
}

pub(crate) fn name(cli: Cli) -> &'static str {
    match cli {
        Cli::OpenCode => "OpenCode",
        Cli::Devin => "Devin",
        Cli::Kimi => "Kimi Code",
    }
}

/// `None` for a CLI whose sessions Zode does not list.
fn kind(cli: Cli) -> Option<AgentKind> {
    match cli {
        Cli::OpenCode => Some(AgentKind::OpenCode),
        Cli::Devin => None,
        Cli::Kimi => Some(AgentKind::Kimi),
    }
}

fn load() -> Result<Accounts> {
    agent_toolkit::store::load(&separate_accounts::file())
}

/// Has the session history read the accounts' stores too.
pub(crate) fn list_their_sessions() {
    agent_sessions::set_account_stores(|| stores(&load()?, &root()));
}

fn stores(accounts: &Accounts, root: &Path) -> Result<Vec<AccountStore>> {
    accounts
        .accounts
        .iter()
        .filter_map(|account| Some((account, kind(account.cli)?)))
        .map(|(account, agent)| {
            let home = separate_accounts::home(root, account)?;
            Ok(AccountStore {
                agent,
                label: account.label.clone(),
                store: account.cli.session_store(&home),
                home,
            })
        })
        .collect()
}

/// For a new session: under the account in use, `None` for the CLI's own
/// sign-in. Blocking.
pub(super) fn prepare(cli: Cli) -> Result<Option<AccountLaunch>> {
    load()?.selected(cli).map(prepare_account).transpose()
}

/// Under the account whose home is `home`. Blocking.
pub(super) fn prepare_home(cli: Cli, home: &Path) -> Result<AccountLaunch> {
    prepare_account(account_at(&load()?, &root(), cli, home)?)
}

fn account_at<'a>(
    accounts: &'a Accounts,
    root: &Path,
    cli: Cli,
    home: &Path,
) -> Result<&'a Account> {
    accounts
        .of(cli)
        .find(|account| separate_accounts::home(root, account).is_ok_and(|other| other == home))
        .context(mark("That account was removed"))
}

/// Whether or not it is the one in use. Blocking.
pub(crate) fn prepare_account(account: &Account) -> Result<AccountLaunch> {
    launch_under(account, &root(), set_variables())
}

fn launch_under(account: &Account, root: &Path, set: Vec<String>) -> Result<AccountLaunch> {
    let home = separate_accounts::prepare_home(root, account)?;
    let env = separate_accounts::environment(account.cli, &home, set);
    Ok(AccountLaunch { home, env })
}

/// The home of the account that holds the session `id` of `agent`, `None` for
/// the CLI's own. A session that is in neither is refused: run elsewhere, it
/// would be another conversation on another account. Blocking.
pub(super) fn home_holding(cli: Cli, id: &str) -> Result<Option<PathBuf>> {
    let Some(kind) = kind(cli) else {
        return Ok(None);
    };
    // Without accounts there is one place it can be, and the CLI looks there.
    if load()?.of(cli).next().is_none() {
        return Ok(None);
    }
    home_of(cli, agent_sessions::find_session_holder(kind, id)?)
}

fn home_of(cli: Cli, holder: Option<SessionHolder>) -> Result<Option<PathBuf>> {
    match holder {
        Some(SessionHolder::Own) => Ok(None),
        Some(SessionHolder::Account(account)) => Ok(Some(account.home)),
        None => bail!(tr_message!(
            "This session is in none of your {cli} accounts. The one it ran under may have been \
             removed",
            cli = name(cli)
        )),
    }
}

/// `command` as a line for a shell, which has to say as well which account the
/// session is of. The variables name folders and hold no key.
pub(crate) fn shell_line(session: &SessionSummary, command: &AgentCommand) -> String {
    let line = command.to_shell_string();
    let holder = agent_sessions::session_holder(session.agent, &session.id);
    let Some(SessionHolder::Account(account)) = holder else {
        return line;
    };
    line_under(&account, line)
}

fn line_under(account: &AccountStore, line: String) -> String {
    let Some(cli) = Cli::ALL
        .into_iter()
        .find(|cli| kind(*cli) == Some(account.agent))
    else {
        return line;
    };
    let environment = separate_accounts::environment(cli, &account.home, []);
    format!("{}{line}", super::posix_variables(&environment))
}

#[cfg(test)]
#[path = "separate_tests.rs"]
mod tests;
