//! What in the settings a launch reads rules Zode's status line out: someone
//! else's status line, which Zode's would displace (it goes in the tab's own
//! `--settings` file, above the user's and the project's settings), or a
//! sign-in of the settings' own, whose numbers would not be the account's.

use std::{
    ffi::OsString,
    io::Read as _,
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::agent_hooks::status_line_launch::sign_in_variables;

/// Far more than a settings file holds. A larger one is not read, and so
/// counts as one with a status line.
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// Where a launch's Claude reads its settings from.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    /// The config home the CLI runs under.
    pub(crate) config_home: PathBuf,
    /// Where the CLI runs.
    pub(crate) cwd: PathBuf,
    /// Where the organization's managed settings are.
    pub(crate) managed: PathBuf,
    /// What the launch already passes the CLI.
    pub(crate) arguments: Vec<String>,
}

impl Places {
    /// Whether this launch is to go without Zode's status line, saying why in
    /// the log. Blocking.
    pub(crate) fn holds_a_status_line(&self) -> bool {
        self.refusal()
            .inspect(|reason| log::info!("no status line for Claude: {reason}"))
            .is_some()
    }

    /// Why this launch goes without: the user or their organization set a
    /// status line or a sign-in of its own, or may have, since a file that
    /// cannot be read says nothing either way. It names the place and never the
    /// path, which holds the user's name and their project's. Blocking.
    pub(crate) fn refusal(&self) -> Option<String> {
        let refused = |place: &str, reason: &str| Some(format!("{place} {reason}"));
        let files = match self.settings_files() {
            Ok(files) => files,
            Err(error) => return Some(format!("the settings cannot be looked for: {error:#}")),
        };
        for (place, file) in files {
            match read_settings(&file) {
                Ok(None) => {}
                Ok(Some(contents)) => {
                    if let Some(reason) = reason_in(&contents) {
                        return refused(place, reason);
                    }
                }
                Err(error) => {
                    return refused(place, &format!("cannot be read: {error:#}"));
                }
            }
        }
        let place = "the `--settings` the command passes";
        for value in passed_settings(&self.arguments) {
            let Some(value) = value else {
                return refused(place, "names nothing");
            };
            let reason = if value.trim_start().starts_with('{') {
                reason_in(value.as_bytes())
            } else {
                match read_settings(&self.cwd.join(value)) {
                    Ok(Some(contents)) => reason_in(&contents),
                    Ok(None) => Some("is not there"),
                    Err(_) => Some("cannot be read"),
                }
            };
            if let Some(reason) = reason {
                return refused(place, reason);
            }
        }
        None
    }

    /// Each settings file Claude reads, with what it is called.
    fn settings_files(&self) -> anyhow::Result<Vec<(&'static str, PathBuf)>> {
        let mut files = vec![
            ("user settings", self.config_home.join("settings.json")),
            // What Claude last fetched of the settings its server manages.
            (
                "server-managed settings",
                self.config_home.join("remote-settings.json"),
            ),
            (
                "managed settings",
                self.managed.join("managed-settings.json"),
            ),
        ];
        match std::fs::read_dir(self.managed.join("managed-settings.d")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path
                        .extension()
                        .is_some_and(|extension| extension == "json")
                    {
                        files.push(("managed settings", path));
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        for directory in project_directories(&self.cwd)? {
            let claude = directory.join(".claude");
            files.push(("project settings", claude.join("settings.json")));
            files.push(("project local settings", claude.join("settings.local.json")));
        }
        Ok(files)
    }
}

/// The value of each `--settings` among `arguments`, `None` for one with none.
fn passed_settings(arguments: &[String]) -> impl Iterator<Item = Option<&str>> {
    arguments.iter().enumerate().filter_map(|(at, argument)| {
        if argument == "--settings" {
            Some(arguments.get(at + 1).map(String::as_str))
        } else {
            argument.strip_prefix("--settings=").map(Some)
        }
    })
}

/// What in the settings `contents` rules the status line out.
fn reason_in(contents: &[u8]) -> Option<&'static str> {
    // Claude takes a file Windows PowerShell saved, mark and all.
    let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
    let Ok(settings) = serde_json::from_slice::<serde_json::Map<String, Value>>(contents) else {
        return Some("cannot be read as settings");
    };
    let set = |value: &Value| !value.is_null() && value.as_str() != Some("");
    if settings.contains_key("statusLine") {
        return Some("sets a status line");
    }
    if settings.get("apiKeyHelper").is_some_and(set) {
        return Some("sets `apiKeyHelper`");
    }
    // Claude puts these over the environment it was started in.
    let environment = settings.get("env")?;
    sign_in_variables()
        .any(|name| environment.get(name).is_some_and(set))
        .then_some("sets another sign-in under `env`")
}

/// Where Claude looks for the project's settings: the directory it runs in,
/// the top of its repository, and for a worktree the top of the main checkout.
fn project_directories(cwd: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let cwd = dunce::canonicalize(cwd)?;
    let repository = cwd
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf);
    let mut directories = vec![cwd];
    if let Some(repository) = repository {
        let git = repository.join(".git");
        if git.is_file() {
            let pointer = std::fs::read_to_string(&git)?;
            let target = pointer
                .trim()
                .strip_prefix("gitdir:")
                .ok_or_else(|| anyhow::anyhow!("a `.git` file names no repository"))?;
            let target = dunce::canonicalize(repository.join(target.trim()))?;
            // A bare repository's worktrees have no main checkout.
            let main = target
                .ancestors()
                .find(|directory| directory.file_name().is_some_and(|name| name == ".git"))
                .and_then(Path::parent);
            directories.extend(main.map(Path::to_path_buf));
        }
        directories.push(repository);
    }
    Ok(directories)
}

/// `None` when there is no such file.
fn read_settings(file: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let metadata = match std::fs::metadata(file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // Opening a pipe would wait for a writer.
    anyhow::ensure!(metadata.is_file(), "it is not a file");
    anyhow::ensure!(metadata.len() <= MAX_SETTINGS_BYTES, "it is too large");
    let mut contents = Vec::new();
    std::fs::File::open(file)?
        .take(MAX_SETTINGS_BYTES)
        .read_to_end(&mut contents)?;
    Ok(Some(contents))
}

/// Where Claude Code looks for managed settings on `operating_system`. Those an
/// organization sets through MDM or the registry are not looked for: they are
/// above `--settings`, so Zode's status line cannot take their place.
pub(super) fn managed_directory(
    operating_system: &str,
    program_files: Option<OsString>,
) -> PathBuf {
    match operating_system {
        "macos" => PathBuf::from("/Library/Application Support/ClaudeCode"),
        "windows" => program_files
            .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from)
            .join("ClaudeCode"),
        _ => PathBuf::from("/etc/claude-code"),
    }
}
