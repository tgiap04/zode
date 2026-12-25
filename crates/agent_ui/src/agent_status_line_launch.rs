//! Which launches can be given Zode's status line: those where it takes nobody's
//! place and would report the numbers of the account the tab runs under.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_toolkit::accounts::{Provider, home_named};
use agent_usage::SignIn;
use collections::HashMap;
use gpui::{AppContext as _, AsyncApp, Entity};
use project::Project;
use settings::{Settings as _, SettingsLocation};
use task::Shell;
use terminal::terminal_settings::TerminalSettings;
use util::rel_path::RelPath;
use workspace::StatusBarSettings;

use crate::agent_hooks::{
    HookedAgent,
    status_line::runs_posix_commands,
    status_line_ownership::{Places, managed_directory},
};

/// Each gives a session a credential or a bill of its own, under whichever
/// account Zode started it.
const OWN_CREDENTIALS: [&str; 8] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_GATEWAY",
];

/// Every variable that can have a session report another account's numbers.
pub(super) fn sign_in_variables() -> impl Iterator<Item = &'static str> {
    OWN_CREDENTIALS
        .into_iter()
        .chain(agent_usage::claude::RUNTIME_OVERRIDES)
        .chain([Provider::Claude.home_variable()])
}

/// What a launch needs to be given a status line.
pub(crate) struct Launch {
    /// The account the tab runs under, `None` for the CLI's own sign-in.
    pub(crate) account_home: Option<PathBuf>,
    pub(crate) places: Places,
    /// Who was signed into that account when the tab was started.
    pub(crate) sign_in: Option<SignIn>,
}

/// What a launch asks of the machine it is made on.
#[derive(Clone, Copy)]
pub(crate) struct Surroundings {
    /// This process's environment.
    pub(crate) variable: fn(&str) -> Option<String>,
    pub(crate) operating_system: &'static str,
    pub(crate) git_bash: fn() -> Option<String>,
}

impl Surroundings {
    fn of_this_process() -> Self {
        Self {
            variable: |name| std::env::var(name).ok(),
            operating_system: std::env::consts::OS,
            git_bash: util::shell::get_windows_bash,
        }
    }
}

/// The launch of a local tab a status line can be given to, or `None` where it
/// is not Claude's or is to go without.
pub(crate) async fn launch(
    agent: HookedAgent,
    project: &Entity<Project>,
    cwd: Option<&Path>,
    account_home: Option<&Path>,
    arguments: &[String],
    cx: &mut AsyncApp,
) -> Option<Launch> {
    let surroundings = Surroundings::of_this_process();
    launch_on(
        surroundings,
        agent,
        project,
        cwd,
        account_home,
        arguments,
        cx,
    )
    .await
}

pub(crate) async fn launch_on(
    surroundings: Surroundings,
    agent: HookedAgent,
    project: &Entity<Project>,
    cwd: Option<&Path>,
    account_home: Option<&Path>,
    arguments: &[String],
    cx: &mut AsyncApp,
) -> Option<Launch> {
    if agent != HookedAgent::Claude {
        return None;
    }
    let cwd: Arc<Path> = cwd?.into();
    // With nowhere to show the numbers there is nothing to take the CLI's
    // footer for, nor to ask it its version for.
    if !cx.update(|cx| StatusBarSettings::get_global(cx).claude_usage_button) {
        return None;
    }
    // What the terminal is started with, as far as the project says.
    let (directory, terminal) = project.update(cx, |project, cx| {
        let location = project
            .find_worktree(&cwd, cx)
            .map(|(worktree, _)| SettingsLocation {
                worktree_id: worktree.read(cx).id(),
                path: RelPath::empty(),
            });
        let terminal = TerminalSettings::get(location, cx).env.clone();
        let shell = Shell::Program(util::shell::get_system_shell());
        let directory = project.environment().update(cx, |environment, cx| {
            environment.local_directory_environment(&shell, cwd.clone(), cx)
        });
        (directory, terminal)
    });
    let mut environment = directory.await.unwrap_or_default();
    environment.extend(terminal);
    let mut launch = launch_in(
        &environment,
        surroundings.variable,
        util::paths::home_dir(),
        &cwd,
        account_home,
    )?;
    let configured = "CLAUDE_CODE_GIT_BASH_PATH";
    let configured = environment
        .get(configured)
        .cloned()
        .or_else(|| (surroundings.variable)(configured));
    let reads_the_command = cx
        .background_spawn(async move {
            runs_posix_commands(
                surroundings.operating_system,
                configured.as_deref(),
                surroundings.git_bash,
            )
        })
        .await;
    if !reads_the_command {
        log::info!("no status line for Claude: it runs commands without Git Bash");
        return None;
    }
    launch.places.arguments = arguments.to_vec();
    // Read before the CLI starts, so that a later `/login` shows as another.
    launch.sign_in = cx
        .update(|cx| agent_usage::claude_sign_in(launch.account_home.clone(), cx))
        .await;
    // Reports that could be checked against nothing would all be passed over.
    launch.sign_in.is_some().then_some(launch)
}

/// The launch a status line can be given to, or `None` where the tab's
/// environment has the CLI report numbers that are not the account's: another
/// config home, a token of its own, or a key or an endpoint instead of the plan.
pub(super) fn launch_in(
    environment: &HashMap<String, String>,
    own: impl Fn(&str) -> Option<String>,
    user_home: &Path,
    cwd: &Path,
    account_home: Option<&Path>,
) -> Option<Launch> {
    let set = |value: Option<String>| value.filter(|value| !value.is_empty());
    let variable = |name: &str| set(environment.get(name).cloned().or_else(|| own(name)));
    let home_variable = Provider::Claude.home_variable();
    let own_home = set(own(home_variable));
    let config_home = match (account_home, &own_home) {
        (Some(home), _) => home.to_path_buf(),
        // The CLI takes a relative one from the folder it runs in, while the
        // numbers on screen are those of the default home.
        (None, Some(home)) => home_named(home.into())?,
        (None, None) => user_home.join(".claude"),
    };
    // The shell the CLI starts in reads the user's profile, which has the last
    // word over what Zode sets for an account.
    let expected_home = account_home
        .map(|home| home.to_string_lossy().into_owned())
        .or(own_home);
    let elsewhere = set(environment.get(home_variable).cloned())
        .is_some_and(|home| Some(home) != expected_home);
    if elsewhere
        || OWN_CREDENTIALS.iter().any(|name| variable(name).is_some())
        // As the polling has it: a key or an endpoint moves the CLI's own
        // sign-in, while Zode clears them for an account it starts.
        || account_home.is_none() && agent_usage::claude::runtime_override_present(variable)
    {
        return None;
    }
    Some(Launch {
        account_home: account_home.map(Path::to_path_buf),
        places: Places {
            config_home,
            cwd: cwd.to_path_buf(),
            managed: managed_directory(std::env::consts::OS, std::env::var_os("ProgramFiles")),
            arguments: Vec::new(),
        },
        sign_in: None,
    })
}
