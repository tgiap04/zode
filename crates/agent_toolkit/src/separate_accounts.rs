//! Several accounts of the CLIs that keep their sessions beside their sign-in:
//! OpenCode, Devin and Kimi Code.
//!
//! As with [`crate::accounts`], an account is a home the CLI signs in to
//! itself, and Zode never reads, copies or moves what signs it in. What differs
//! is that such a home holds the sessions too, in one store or even one
//! database with the sign-in, so nothing is shared: a session belongs to the
//! account it was started under and is only found there.
//!
//! These are a type and a file of their own. An older Zode fails to read an
//! `accounts.json` that names a provider it does not know, and with it the
//! Claude Code and Codex accounts; and what follows usage and limits is written
//! for those two and must not be handed another.

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use i18n::{mark, tr_message};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cli {
    OpenCode,
    Devin,
    Kimi,
}

impl Cli {
    pub const ALL: [Self; 3] = [Self::OpenCode, Self::Devin, Self::Kimi];

    /// Whether the CLI can be given a home here. Devin's goes by `%APPDATA%` on
    /// Windows, which other programs the agent runs go by as well.
    pub fn has_accounts_here(self) -> bool {
        self != Self::Devin || !cfg!(windows)
    }

    pub fn sign_in_args(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode | Self::Devin => &["auth", "login"],
            Self::Kimi => &["login"],
        }
    }

    /// The folders the CLI is pointed at, under the account's home.
    fn directories(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode | Self::Devin => &["data", "state"],
            Self::Kimi => &[],
        }
    }

    /// Where the account at `home` keeps its sessions.
    pub fn session_store(self, home: &Path) -> PathBuf {
        match self {
            Self::OpenCode => home.join("data").join("opencode"),
            Self::Devin => home.join("data").join("devin").join("cli"),
            Self::Kimi => home.to_path_buf(),
        }
    }

    /// Variables that would have the CLI use another sign-in than the
    /// account's, and that it takes for absent when empty.
    fn conflicting_variables(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode => &["OPENCODE_API_KEY", "OPENCODE_AUTH_CONTENT"],
            Self::Devin => &[],
            Self::Kimi => &[
                "KIMI_CODE_BASE_URL",
                "KIMI_CODE_OAUTH_HOST",
                "KIMI_OAUTH_HOST",
            ],
        }
    }

    /// Keys by their names alone: nothing says how the CLI takes an empty one,
    /// so they are touched only when they are set and would win.
    fn conflicting_when_set(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode => &[],
            Self::Devin => &["DEVIN_API_KEY", "WINDSURF_API_KEY"],
            Self::Kimi => &["KIMI_API_KEY"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub cli: Cli,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Accounts {
    pub accounts: Vec<Account>,
    /// The account new sessions use. A CLI that is absent uses its own sign-in.
    pub selected: BTreeMap<Cli, String>,
}

pub fn file() -> PathBuf {
    crate::accounts::root().join("separate_accounts.json")
}

impl Accounts {
    pub fn of(&self, cli: Cli) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(move |account| account.cli == cli)
    }

    pub fn selected(&self, cli: Cli) -> Option<&Account> {
        let id = self.selected.get(&cli)?;
        self.of(cli).find(|account| account.id == *id)
    }

    /// Chooses the account new sessions use; `None` is the CLI's own sign-in.
    pub fn select(&mut self, cli: Cli, id: Option<&str>) -> Result<()> {
        match id {
            None => {
                self.selected.remove(&cli);
            }
            Some(id) => {
                ensure!(
                    self.of(cli).any(|account| account.id == id),
                    mark("That account is no longer here")
                );
                self.selected.insert(cli, id.to_string());
            }
        }
        Ok(())
    }

    pub fn add(&mut self, cli: Cli, label: &str) -> Account {
        let label = label.trim();
        let account = Account {
            id: uuid::Uuid::new_v4().to_string(),
            cli,
            label: if label.is_empty() {
                format!("Account {}", self.of(cli).count() + 1)
            } else {
                label.to_string()
            },
        };
        self.accounts.push(account.clone());
        account
    }

    pub fn remove(&mut self, id: &str) {
        self.accounts.retain(|account| account.id != id);
        self.selected.retain(|_, selected| selected != id);
    }
}

/// The home of `account` under `root`. The id becomes a directory name and
/// comes from a file, so anything but the UUID this module writes there is
/// refused.
pub fn home(root: &Path, account: &Account) -> Result<PathBuf> {
    Ok(directory(root, account)?.join("home"))
}

fn directory(root: &Path, account: &Account) -> Result<PathBuf> {
    ensure!(
        uuid::Uuid::parse_str(&account.id).is_ok(),
        tr_message!(
            "{id} is not an account id",
            id = format_args!("{:?}", account.id)
        )
    );
    Ok(root.join(&account.id))
}

/// Gives the account its home, readable by the user alone. Safe to call before
/// every launch. Blocking.
pub fn prepare_home(root: &Path, account: &Account) -> Result<PathBuf> {
    let home = home(root, account)?;
    std::fs::create_dir_all(root)?;
    // Refused here too, or an account could be made that cannot be removed.
    is_folder(root)?;
    make_private(&directory(root, account)?)?;
    make_private(&home)?;
    for name in account.cli.directories() {
        make_private(&home.join(name))?;
    }
    Ok(home)
}

/// A link is refused rather than followed: a sign-in would be written to
/// wherever it leads.
fn make_private(directory: &Path) -> Result<()> {
    match std::fs::create_dir(directory) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| {
                tr_message!("making {directory}", directory = directory.display())
            });
        }
        _ => {}
    }
    ensure!(
        is_folder(directory)?,
        tr_message!(
            "{directory} is not a folder",
            directory = directory.display()
        )
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Whether there is a folder at `path`; a link to one is an error.
fn is_folder(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(tr_message!(
                "{path} is a link, which Zode did not make and will not follow",
                path = path.display()
            ))
        }
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| tr_message!("looking at {path}", path = path.display()))
        }
    }
}

/// What the CLI is started with to run under the account at `home`, for which
/// `set` are the variables Zode itself has. An environment given to a terminal
/// can set a variable and not take one away, so those that would win over the
/// account are emptied.
pub fn environment(
    cli: Cli,
    home: &Path,
    set: impl IntoIterator<Item = String>,
) -> Vec<(String, String)> {
    let named = |name: &str, value: &Path| (name.to_string(), value.to_string_lossy().into_owned());
    let mut environment: Vec<(String, String)> = cli
        .conflicting_variables()
        .iter()
        .map(|name| name.to_string())
        .chain(
            set.into_iter()
                .filter(|name| cli.conflicting_when_set().contains(&name.as_str())),
        )
        .map(|name| (name, String::new()))
        .collect();
    match cli {
        Cli::OpenCode | Cli::Devin => {
            environment.push(named("XDG_DATA_HOME", &home.join("data")));
            environment.push(named("XDG_STATE_HOME", &home.join("state")));
        }
        Cli::Kimi => environment.push(named("KIMI_CODE_HOME", home)),
    }
    match cli {
        // An empty one is taken for the data folder itself, so the name the CLI
        // would choose is spelled out.
        Cli::OpenCode => {
            environment.push(("OPENCODE_DB".to_string(), "opencode.db".to_string()));
        }
        // Wins over the data folder for the sessions, and nothing says how an
        // empty one is taken.
        Cli::Devin => environment.push(named("DEVIN_HOME", &cli.session_store(home))),
        Cli::Kimi => {}
    }
    environment
}

/// Deletes the account's home, its sign-in and its sessions with it. Only a
/// folder that is really inside `root` is, and a link anywhere on the way to it
/// stops this; one inside it is removed and not followed. Blocking.
pub fn delete_home(root: &Path, account: &Account) -> Result<()> {
    let directory = directory(root, account)?;
    if !is_folder(root)? || !is_folder(&directory)? {
        return Ok(());
    }
    is_folder(&directory.join("home"))?;
    ensure!(
        directory.canonicalize()?.parent() == Some(root.canonicalize()?.as_path()),
        tr_message!(
            "{directory} is not inside {root}",
            directory = directory.display(),
            root = root.display()
        )
    );
    std::fs::remove_dir_all(&directory)
        .with_context(|| tr_message!("deleting {directory}", directory = directory.display()))
}

#[cfg(test)]
#[path = "separate_accounts_tests.rs"]
mod tests;
