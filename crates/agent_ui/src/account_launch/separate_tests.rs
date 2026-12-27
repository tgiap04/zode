use super::*;
use std::sync::Arc;

fn account_in(root: &Path, accounts: &mut Accounts, cli: Cli) -> (Account, PathBuf) {
    let account = accounts.add(cli, "Work");
    let home = separate_accounts::home(root, &account).unwrap();
    (account, home)
}

fn summary(id: &str) -> SessionSummary {
    SessionSummary {
        id: Arc::from(id),
        agent: AgentKind::OpenCode,
        title: id.to_string(),
        preview: String::new(),
        preview_speaker: None,
        cwd: "/repo".into(),
        branch: None,
        model: None,
        updated_at: std::time::UNIX_EPOCH,
        log_path: None,
        log_bytes: 0,
    }
}

/// What follows usage, limits and switching goes by `provider`, and is written
/// for Claude Code and Codex.
#[test]
fn these_agents_have_accounts_and_no_usage() {
    for cli in Cli::ALL {
        let agent = AgentId::new(agent_of(cli));
        assert_eq!(super::super::provider(&agent), None);
        assert_eq!(
            super::super::has_accounts(&agent),
            cli.has_accounts_here(),
            "{cli:?}"
        );
    }
    for agent in [
        "claude-acp",
        "gemini",
        "github-copilot-cli",
        "antigravity-acp",
    ] {
        assert_eq!(self::cli(&AgentId::new(agent)), None, "{agent}");
    }
}

#[test]
fn each_account_starts_the_cli_in_its_own_home() {
    let directory = tempfile::tempdir().unwrap();
    let mut accounts = Accounts::default();
    let (first, first_home) = account_in(directory.path(), &mut accounts, Cli::OpenCode);
    let (second, second_home) = account_in(directory.path(), &mut accounts, Cli::OpenCode);
    for (account, home) in [(first, first_home), (second, second_home)] {
        let launch = launch_under(&account, directory.path(), vec!["PATH".into()]).unwrap();
        assert_eq!(launch.home, home);
        let data = launch
            .env
            .iter()
            .find(|(name, _)| name == "XDG_DATA_HOME")
            .map(|(_, value)| PathBuf::from(value));
        assert_eq!(data, Some(home.join("data")));
        assert!(launch.env.iter().all(|(name, _)| name != "PATH"));
    }
}

#[test]
fn a_removed_account_is_refused_and_not_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let mut accounts = Accounts::default();
    let (account, home) = account_in(directory.path(), &mut accounts, Cli::OpenCode);
    let (other, _) = account_in(directory.path(), &mut accounts, Cli::OpenCode);
    let at = |accounts: &Accounts, cli| {
        account_at(accounts, directory.path(), cli, &home).map(|account| account.id.clone())
    };
    assert_eq!(at(&accounts, Cli::OpenCode).unwrap(), account.id);
    assert!(at(&accounts, Cli::Kimi).is_err(), "it is another CLI's");

    accounts
        .select(Cli::OpenCode, Some(&other.id))
        .expect("listed");
    accounts.remove(&account.id);
    let refused = at(&accounts, Cli::OpenCode).unwrap_err().to_string();
    assert!(refused.contains("removed"), "{refused}");
}

#[test]
fn a_session_resumes_where_it_is_held_and_nowhere_else() {
    let held = AccountStore {
        agent: AgentKind::OpenCode,
        label: "Work".into(),
        home: "/accounts/work".into(),
        store: "/accounts/work/data/opencode".into(),
    };
    let home = |holder| home_of(Cli::OpenCode, holder);
    assert_eq!(home(Some(SessionHolder::Own)).unwrap(), None);
    assert_eq!(
        home(Some(SessionHolder::Account(held))).unwrap(),
        Some("/accounts/work".into())
    );
    let refused = home(None).unwrap_err().to_string();
    assert!(refused.contains("removed"), "{refused}");
}

#[test]
fn the_history_reads_the_stores_of_the_clis_it_knows() {
    let directory = tempfile::tempdir().unwrap();
    let mut accounts = Accounts::default();
    let (_, opencode) = account_in(directory.path(), &mut accounts, Cli::OpenCode);
    account_in(directory.path(), &mut accounts, Cli::Devin);
    let (_, kimi) = account_in(directory.path(), &mut accounts, Cli::Kimi);
    let read = stores(&accounts, directory.path()).unwrap();
    let read: Vec<_> = read
        .into_iter()
        .map(|store| (store.agent, store.store))
        .collect();
    assert_eq!(
        read,
        [
            (AgentKind::OpenCode, opencode.join("data").join("opencode")),
            (AgentKind::Kimi, kimi),
        ]
    );
}

/// Pasted elsewhere, the line must not look for the session in the user's own
/// store, nor carry anything of a sign-in.
#[test]
fn a_copied_line_names_the_account_s_folders() {
    let account = AccountStore {
        agent: AgentKind::OpenCode,
        label: "Work".into(),
        home: "/a b/work".into(),
        store: "/a b/work/data/opencode".into(),
    };
    let line = line_under(&account, "opencode -s ses_1".into());
    assert!(line.ends_with(" opencode -s ses_1"), "{line}");
    let data = Path::new("/a b/work").join("data");
    assert!(
        line.contains(&format!("XDG_DATA_HOME='{}' ", data.display())),
        "{line}"
    );

    let command = AgentCommand {
        program: "opencode".into(),
        args: vec!["-s".into(), "ses_own".into()],
        cwd: "/repo".into(),
    };
    assert_eq!(
        shell_line(&summary("ses_own"), &command),
        "opencode -s ses_own"
    );
}
