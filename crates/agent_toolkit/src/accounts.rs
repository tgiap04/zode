//! Several Claude Code or Codex accounts, one of them used for new sessions.
//!
//! An account is a config home of its own, which the CLI signs in to itself:
//! Zode points the CLI at the home and never reads, copies or moves a token
//! between accounts. What is not the sign-in -- sessions, skills, settings --
//! is shared with the user's own home, so a conversation started under one
//! account resumes under another.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use i18n::{mark, tr_message};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
}

/// The home a CLI's own variable names, `None` where that is no full path: a
/// relative one is another folder for each program that goes by it.
pub fn home_named(value: OsString) -> Option<PathBuf> {
    Some(PathBuf::from(value)).filter(|home| home.is_absolute())
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    /// The variable that moves the CLI's config home.
    pub fn home_variable(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
        }
    }

    pub fn sign_in_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "login"],
            Self::Codex => &["login"],
        }
    }

    /// The home the CLI uses when nothing points it elsewhere.
    pub fn default_home(self) -> PathBuf {
        let directory = match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
        };
        std::env::var_os(self.home_variable())
            .and_then(home_named)
            .unwrap_or_else(|| util::paths::home_dir().join(directory))
    }

    fn shared_directories(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "projects", "skills", "commands", "agents", "plugins", "rules", "todos",
            ],
            Self::Codex => &[
                "sessions",
                "archived_sessions",
                "skills",
                "prompts",
                "rules",
            ],
        }
    }

    fn shared_files(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["settings.json", "CLAUDE.md", "keybindings.json"],
            Self::Codex => &["config.toml", "AGENTS.md", "hooks.json"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub provider: Provider,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Accounts {
    pub accounts: Vec<Account>,
    /// The account new sessions use. A provider that is absent uses the CLI's
    /// own sign-in, as without this feature.
    pub selected: BTreeMap<Provider, String>,
    /// Whether to move to another account when the one in use runs out.
    pub auto_switch: bool,
}

pub fn file() -> PathBuf {
    root().join("accounts.json")
}

pub fn root() -> PathBuf {
    paths::data_dir().join("agent_accounts")
}

impl Accounts {
    pub fn of(&self, provider: Provider) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(move |account| account.provider == provider)
    }

    pub fn selected(&self, provider: Provider) -> Option<&Account> {
        let id = self.selected.get(&provider)?;
        self.of(provider).find(|account| account.id == *id)
    }

    /// Chooses the account new sessions use; `None` is the CLI's own sign-in.
    pub fn select(&mut self, provider: Provider, id: Option<&str>) -> Result<()> {
        match id {
            None => {
                self.selected.remove(&provider);
            }
            Some(id) => {
                ensure!(
                    self.of(provider).any(|account| account.id == id),
                    mark("That account is no longer here")
                );
                self.selected.insert(provider, id.to_string());
            }
        }
        Ok(())
    }

    pub fn add(&mut self, provider: Provider, label: &str) -> Account {
        let label = label.trim();
        let account = Account {
            id: uuid::Uuid::new_v4().to_string(),
            provider,
            label: if label.is_empty() {
                format!("Account {}", self.of(provider).count() + 1)
            } else {
                label.to_string()
            },
        };
        self.accounts.push(account.clone());
        account
    }

    pub fn remove(&mut self, id: &str) -> Option<Account> {
        let index = self.accounts.iter().position(|account| account.id == id)?;
        self.selected.retain(|_, selected| selected != id);
        Some(self.accounts.remove(index))
    }
}

/// The config home of `account` under `root`. The id becomes a directory name
/// and comes from a file, so anything but the UUID this module writes there is
/// refused.
pub fn home(root: &Path, account: &Account) -> Result<PathBuf> {
    ensure!(
        uuid::Uuid::parse_str(&account.id).is_ok(),
        tr_message!(
            "{id} is not an account id",
            id = format_args!("{:?}", account.id)
        )
    );
    Ok(root.join(&account.id).join("home"))
}

/// Settings that say how Claude signs in. Carried over, they would have the
/// account ignored in favour of whatever the user's own home is set to.
const CLAUDE_SIGN_IN_SETTINGS: [&str; 7] = [
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "forceLoginMethod",
    "forceLoginOrgUUID",
];

fn chooses_claude_sign_in(variable: &str) -> bool {
    variable.starts_with("ANTHROPIC_")
        && !matches!(variable, "ANTHROPIC_MODEL" | "ANTHROPIC_SMALL_FAST_MODEL")
        || variable.starts_with("CLAUDE_CODE_USE_")
        || variable.starts_with("CLAUDE_CODE_OAUTH")
        || variable.starts_with("CLAUDE_CODE_API_KEY")
        || variable == "CLAUDE_CONFIG_DIR"
}

/// Always cleared: a project's own environment can set them where Zode, which
/// is asked before that is known, cannot see it.
fn known_sign_in_variables(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Claude => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_VERTEX",
        ],
        Provider::Codex => &["CODEX_API_KEY", "OPENAI_API_KEY"],
    }
}

/// Variables that would make the CLI ignore the account's sign-in, to be
/// cleared for a session run under an account: those among `names`, which are
/// the ones set for Zode, and the well-known ones whether or not they are.
pub fn conflicting_variables(
    provider: Provider,
    names: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let known = known_sign_in_variables(provider);
    let others = names.into_iter().filter(|name| {
        provider == Provider::Claude
            && chooses_claude_sign_in(name)
            && name != provider.home_variable()
    });
    known
        .iter()
        .map(|name| name.to_string())
        .chain(others)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Gives the account its home and brings what it shares with the user's own
/// home up to date. Safe to call before every launch.
///
/// Directories are linked, so both sides see one set of sessions and skills.
/// Files are copied when the user's own changed since the last copy, because a
/// CLI saves a file by replacing it, which breaks a link; what the CLI wrote
/// to the account's copy in the meantime stays until then.
pub fn prepare_home(provider: Provider, source: &Path, home: &Path) -> Result<()> {
    std::fs::create_dir_all(home)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))?;
    }
    ensure!(
        source.canonicalize().ok() != home.canonicalize().ok(),
        mark("The account's home is the CLI's own")
    );
    for name in provider.shared_directories() {
        // Made in the user's own home when absent: the CLI would otherwise
        // create it in the account's, and those sessions would be seen there
        // only.
        let shared = source.join(name);
        std::fs::create_dir_all(&shared)?;
        link_directory(&shared, &home.join(name))?;
    }

    let copied_path = home.join(".zode-copied.json");
    let mut copied: BTreeMap<String, String> = crate::store::load(&copied_path)?;
    for name in provider.shared_files() {
        let contents = match std::fs::read(source.join(name)) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A hook or a permission the user took away must not go on
                // here. A file that was never copied is the account's own.
                // Moved and not deleted: the CLI may have added to it since.
                if copied.remove(*name).is_some() {
                    set_aside(&home.join(name))?;
                }
                continue;
            }
            Err(error) => return Err(error).with_context(|| tr_message!("reading {name}", name)),
        };
        let hash = format!("{:x}", Sha256::digest(&contents));
        let target = home.join(name);
        if copied.get(*name) == Some(&hash) && target.exists() {
            continue;
        }
        let contents = match *name {
            "settings.json" => without_sign_in(&contents)?,
            "config.toml" => without_codex_sign_in(&contents)?,
            _ => contents,
        };
        // In one step: a CLI starting now must not read half of it.
        let mut written = tempfile::NamedTempFile::new_in(home)?;
        std::io::Write::write_all(&mut written, &contents)?;
        crate::store::replace(written, &target)?;
        copied.insert(name.to_string(), hash);
    }
    crate::store::save(&copied_path, &copied)?;

    if provider == Provider::Claude {
        let moved = std::env::var_os(provider.home_variable());
        seed_claude_state(source, home, moved.as_deref())?;
    }
    Ok(())
}

fn set_aside(path: &Path) -> Result<()> {
    let mut aside = path.as_os_str().to_owned();
    aside.push(".set-aside");
    match std::fs::rename(path, &aside) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| tr_message!("moving {path} aside", path = path.display()))
        }
        _ => Ok(()),
    }
}

/// Windows PowerShell starts a file it saves as UTF-8 with a mark that no
/// parser here takes, while the CLIs do.
fn without_mark(contents: &[u8]) -> &[u8] {
    contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents)
}

fn without_sign_in(settings: &[u8]) -> Result<Vec<u8>> {
    let mut settings: Value = serde_json::from_slice(without_mark(settings))
        .context(mark("Claude's settings.json is not valid JSON"))?;
    if let Some(settings) = settings.as_object_mut() {
        settings.retain(|key, _| !CLAUDE_SIGN_IN_SETTINGS.contains(&key.as_str()));
        if let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut) {
            env.retain(|key, _| !chooses_claude_sign_in(key));
        }
    }
    Ok(serde_json::to_vec_pretty(&settings)?)
}

/// Codex's settings without those that pick who is signed in or send it to a
/// provider other than the account's.
fn without_codex_sign_in(config: &[u8]) -> Result<Vec<u8>> {
    let mut config = codex_config(config)?;
    for key in [
        "forced_login_method",
        "forced_chatgpt_workspace_id",
        "model_provider",
        // Can bring any of these back.
        "profile",
    ] {
        config.remove(key);
    }
    remove_base_urls(config.as_table_mut());
    if let Some(profiles) = config
        .get_mut("profiles")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        for (_, profile) in profiles.iter_mut() {
            if let Some(profile) = profile.as_table_like_mut() {
                profile.remove("model_provider");
                remove_base_urls(profile);
            }
        }
    }
    Ok(config.to_string().into_bytes())
}

fn codex_config(config: &[u8]) -> Result<toml_edit::DocumentMut> {
    std::str::from_utf8(without_mark(config))
        .context(mark("Codex's config.toml is not text"))?
        .parse()
        .context(mark("Codex's config.toml is not valid TOML"))
}

/// `openai_base_url`, `chatgpt_base_url` and their like: where the account's
/// token would be sent instead of to OpenAI.
fn remove_base_urls(table: &mut dyn toml_edit::TableLike) {
    let keys: Vec<String> = table
        .iter()
        .map(|(key, _)| key.to_string())
        .filter(|key| key.ends_with("_base_url"))
        .collect();
    for key in keys {
        table.remove(&key);
    }
}

/// `.claude.json` is where Claude keeps who is signed in beside what the user
/// set up. A new account starts with the latter only, and once.
fn seed_claude_state(source: &Path, home: &Path, moved: Option<&OsStr>) -> Result<()> {
    let target = home.join(".claude.json");
    if target.exists() {
        return Ok(());
    }
    // The one Claude itself reads comes first: a file left in the default home
    // by a run that named it is out of date. The others are for a home this
    // cannot place.
    let candidates = [
        Some(claude_state_file(source, moved)),
        Some(source.join(".claude.json")),
        source.parent().map(|parent| parent.join(".claude.json")),
    ];
    let Some(contents) = candidates
        .into_iter()
        .flatten()
        .find_map(|path| std::fs::read(path).ok())
    else {
        return Ok(());
    };
    let state: Value = serde_json::from_slice(without_mark(&contents))
        .context(mark("Claude's .claude.json is not valid JSON"))?;
    let kept: serde_json::Map<String, Value> = state
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "hasCompletedOnboarding" | "lastOnboardingVersion" | "theme" | "mcpServers"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    crate::store::save(&target, &kept)
}

fn link_directory(source: &Path, link: &Path) -> Result<()> {
    match std::fs::symlink_metadata(link) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if link.canonicalize().ok().is_some()
                && link.canonicalize().ok() == source.canonicalize().ok()
            {
                return Ok(());
            }
            remove_link(link)?;
        }
        Ok(metadata) if metadata.is_dir() => {
            // `remove_dir` refuses one with anything in it, so what a CLI
            // already put there is kept and reported.
            if std::fs::remove_dir(link).is_err() {
                bail!(tr_message!(
                    "{link} holds files of its own",
                    link = link.display()
                ));
            }
        }
        Ok(_) => bail!(tr_message!(
            "{link} is not a directory",
            link = link.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    create_link(source, link).with_context(|| {
        tr_message!(
            "linking {link} to {source}",
            link = link.display(),
            source = source.display()
        )
    })
}

#[cfg(unix)]
fn create_link(source: &Path, link: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(source, link)?)
}

/// A junction: a directory symlink needs a privilege most accounts lack.
#[cfg(windows)]
#[allow(clippy::disallowed_methods, reason = "called off the main thread")]
fn create_link(source: &Path, link: &Path) -> Result<()> {
    // Paths travel in the environment, so nothing in a folder's name is read
    // as part of the command.
    let output = util::command::new_std_command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference='Stop'; New-Item -ItemType Junction \
             -Path $env:ZODE_LINK -Value $env:ZODE_LINK_TARGET | Out-Null",
        ])
        .env("ZODE_LINK", link)
        .env("ZODE_LINK_TARGET", source)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn remove_link(link: &Path) -> Result<()> {
    // Removes the link and never what it leads to. A link to a directory is
    // removed as a directory on Windows and as a file on Unix.
    if cfg!(windows) {
        std::fs::remove_dir(link)?;
    } else {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

/// Deletes an account's home. The links go first, one by one, so that what is
/// deleted recursively cannot reach the user's own sessions.
pub fn delete_home(root: &Path, account: &Account) -> Result<()> {
    let home = home(root, account)?;
    let entries = match std::fs::read_dir(&home) {
        Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry.path();
        if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
            remove_link(&path)
                .with_context(|| tr_message!("unlinking {path}", path = path.display()))?;
        }
    }
    for name in account.provider.shared_directories() {
        ensure!(
            std::fs::symlink_metadata(home.join(name)).is_ok_and(|metadata| metadata.is_dir())
                || !home.join(name).exists(),
            tr_message!("{name} is still linked to your own", name)
        );
    }
    if cfg!(target_os = "macos") && account.provider == Provider::Claude {
        delete_from_keychain(&claude_keychain_service(Some(&home)))?;
    }
    std::fs::remove_dir_all(root.join(&account.id))?;
    Ok(())
}

/// Has Codex forget the sign-in of `account` where it keeps it in the system's
/// keyring, which deleting the home would leave behind. Does nothing for one
/// kept in a file, which goes with the home. Blocking, for `limit` at most.
///
/// Codex names the keyring entry after its `CODEX_HOME`, so this cannot reach
/// the user's own sign-in.
#[allow(clippy::disallowed_methods, reason = "called off the main thread")]
pub fn sign_out_of_keyring(
    root: &Path,
    account: &Account,
    codex: &Path,
    limit: Duration,
) -> Result<()> {
    let home = home(root, account)?;
    if account.provider != Provider::Codex {
        return Ok(());
    }
    let config = match std::fs::read(home.join("config.toml")) {
        Ok(config) => config,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !codex_keeps_sign_in_in_keyring(&config)? {
        return Ok(());
    }
    let mut logout = util::command::new_std_command(codex);
    // `cmd`, which runs npm's shims, looks for the `node` they start in the
    // current folder first unless told not to.
    if cfg!(windows) {
        logout.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
    let mut logout = logout
        .arg("logout")
        .env(Provider::Codex.home_variable(), &home)
        // A project's own Codex settings have no say in this.
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| tr_message!("starting {codex}", codex = codex.display()))?;
    let started = Instant::now();
    loop {
        if let Some(status) = logout.try_wait()? {
            ensure!(
                status.success(),
                tr_message!("`codex logout` ended with {status}", status)
            );
            return Ok(());
        }
        if started.elapsed() > limit {
            logout.kill()?;
            logout.wait()?;
            bail!(tr_message!(
                "`codex logout` took over {seconds} seconds",
                seconds = limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether a Codex with this `config.toml` keeps its sign-in in the system's
/// keyring, or may choose to.
pub fn codex_keeps_sign_in_in_keyring(config: &[u8]) -> Result<bool> {
    let store = codex_config(config)?;
    let store = store
        .get("cli_auth_credentials_store")
        .and_then(toml_edit::Item::as_str);
    Ok(matches!(store, Some("keyring" | "auto")))
}

/// The keychain item Claude Code signs in to on macOS. For a config directory
/// of its own it adds the start of that path's hash, as written in
/// `CLAUDE_CONFIG_DIR`.
pub fn claude_keychain_service(home: Option<&Path>) -> String {
    const SERVICE: &str = "Claude Code-credentials";
    match home {
        None => SERVICE.to_string(),
        Some(home) => {
            let hash = format!("{:x}", Sha256::digest(home.to_string_lossy().as_bytes()));
            format!("{SERVICE}-{}", &hash[..8])
        }
    }
}

#[allow(clippy::disallowed_methods, reason = "called off the main thread")]
fn delete_from_keychain(service: &str) -> Result<()> {
    /// What `security` exits with when there is no such item.
    const NOT_FOUND: i32 = 44;
    let output = util::command::new_std_command("security")
        .args(["delete-generic-password", "-s", service])
        .output()?;
    ensure!(
        output.status.success() || output.status.code() == Some(NOT_FOUND),
        tr_message!(
            "the sign-in is still in the keychain: {stderr}",
            stderr = String::from_utf8_lossy(&output.stderr).trim()
        )
    );
    Ok(())
}

/// Who a home is signed in as, for telling accounts apart. `None` when nobody
/// is, or when the CLI keeps it somewhere this cannot see.
pub fn signed_in_as(provider: Provider, home: &Path) -> Option<String> {
    let moved = std::env::var_os(Provider::Claude.home_variable());
    signed_in_where(provider, home, moved.as_deref())
}

/// The file Claude Code keeps who is signed in under `home` in. `moved` is what
/// `CLAUDE_CONFIG_DIR` holds; a relative one moves nothing, as in [`home_named`].
///
/// Claude's rule is `join(CLAUDE_CONFIG_DIR || user home, ".claude.json")`: the
/// default home keeps it beside the directory, and a file left inside it by a
/// run that named it is out of date.
pub fn claude_state_file(home: &Path, moved: Option<&OsStr>) -> PathBuf {
    let moved = moved.is_some_and(|moved| home_named(moved.to_os_string()).is_some());
    match home.parent() {
        Some(parent) if !moved && home.file_name().is_some_and(|name| name == ".claude") => {
            parent.join(".claude.json")
        }
        _ => home.join(".claude.json"),
    }
}

fn signed_in_where(provider: Provider, home: &Path, moved: Option<&OsStr>) -> Option<String> {
    let read = |path: PathBuf| -> Option<Value> {
        serde_json::from_slice(without_mark(&std::fs::read(path).ok()?)).ok()
    };
    match provider {
        Provider::Claude => {
            let state = read(claude_state_file(home, moved))?;
            Some(
                state
                    .get("oauthAccount")?
                    .get("emailAddress")?
                    .as_str()?
                    .to_string(),
            )
        }
        Provider::Codex => {
            let auth = read(home.join("auth.json"))?;
            let token = auth.get("tokens")?.get("id_token")?.as_str()?;
            let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1)?)
                .ok()?;
            let claims: Value = serde_json::from_slice(&claims).ok()?;
            Some(claims.get("email")?.as_str()?.to_string())
        }
    }
}

/// How much of an account's quota is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// The fullest window that applies to every model.
    pub percent: u8,
    pub resets_at: Option<DateTime<Utc>>,
}

impl Quota {
    /// A window whose reset has passed is empty again, whatever was last read.
    pub fn exhausted(&self, now: DateTime<Utc>) -> bool {
        self.percent >= 100 && self.resets_at.is_none_or(|resets_at| resets_at > now)
    }
}

/// The account to move to, or `None` to stay. `current` and the candidates'
/// `None` id is the CLI's own sign-in.
///
/// `quotas` holds the accounts that are signed in, with no quota for one that
/// could not be read. Moves only when the current one is known to be spent, to
/// the one known to have most room; failing that to one that is not known to
/// be spent, whose sign-in has merely lapsed from not being used.
pub fn account_to_switch_to<'a>(
    current: Option<&str>,
    quotas: &'a [(Option<String>, Option<Quota>)],
    now: DateTime<Utc>,
) -> Option<Option<&'a str>> {
    let spent = quotas
        .iter()
        .find(|(id, _)| id.as_deref() == current)
        .and_then(|(_, quota)| *quota)
        .is_some_and(|quota| quota.exhausted(now));
    if !spent {
        return None;
    }
    quotas
        .iter()
        .filter(|(id, _)| id.as_deref() != current)
        .filter_map(|(id, quota)| {
            let used = match quota {
                Some(quota) if quota.exhausted(now) => return None,
                // Its window has reset since it was read.
                Some(quota) if quota.resets_at.is_some_and(|at| at <= now) => 0,
                Some(quota) => quota.percent,
                None => u8::MAX,
            };
            Some((used, id.as_deref()))
        })
        .min_by_key(|(percent, _)| *percent)
        .map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    struct Homes {
        _dir: tempfile::TempDir,
        own: PathBuf,
        root: PathBuf,
        accounts: Accounts,
        account: Account,
    }

    fn homes(provider: Provider) -> Homes {
        let dir = tempfile::tempdir().unwrap();
        let mut accounts = Accounts::default();
        let account = accounts.add(provider, "Work");
        Homes {
            own: dir.path().join("own & 'odd' %name%"),
            root: dir.path().join("accounts"),
            _dir: dir,
            accounts,
            account,
        }
    }

    #[test]
    fn a_session_written_under_an_account_is_in_the_users_own_home() {
        let homes = homes(Provider::Claude);
        write(&homes.own.join("projects/p/old.jsonl"), "old");
        write(&homes.own.join(".credentials.json"), "secret");
        let home = home(&homes.root, &homes.account).unwrap();
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();

        write(&home.join("projects/p/new.jsonl"), "new");
        assert_eq!(
            std::fs::read_to_string(homes.own.join("projects/p/new.jsonl")).unwrap(),
            "new"
        );
        assert!(
            !home.join(".credentials.json").exists(),
            "a sign-in is never carried over"
        );
    }

    #[test]
    fn deleting_an_account_leaves_the_users_own_files() {
        let mut homes = homes(Provider::Codex);
        write(&homes.own.join("sessions/2026/a.jsonl"), "keep");
        write(&homes.own.join("skills/s/SKILL.md"), "keep");
        let home = home(&homes.root, &homes.account).unwrap();
        prepare_home(Provider::Codex, &homes.own, &home).unwrap();
        write(&home.join("auth.json"), "{}");

        delete_home(&homes.root, &homes.account).unwrap();
        assert!(!homes.root.join(&homes.account.id).exists());
        assert!(homes.own.join("sessions/2026/a.jsonl").exists());
        assert!(homes.own.join("skills/s/SKILL.md").exists());

        let id = homes.account.id.clone();
        homes.accounts.select(Provider::Codex, Some(&id)).unwrap();
        homes.accounts.remove(&id).unwrap();
        assert!(homes.accounts.selected(Provider::Codex).is_none());
        assert!(homes.accounts.selected.is_empty());
        delete_home(&homes.root, &homes.account).unwrap();
    }

    #[test]
    fn an_id_that_is_a_path_is_refused() {
        let account = Account {
            id: "../../home".into(),
            provider: Provider::Claude,
            label: String::new(),
        };
        assert!(home(Path::new("/root"), &account).is_err());
        assert!(delete_home(Path::new("/root"), &account).is_err());
    }

    #[test]
    fn a_new_account_starts_from_the_state_claude_itself_reads() {
        for (named, theme) in [(false, "beside"), (true, "inside")] {
            let dir = tempfile::tempdir().unwrap();
            let own = dir.path().join(".claude");
            let moved = named.then_some(own.as_os_str());
            write(&own.join(".claude.json"), r#"{"theme":"inside"}"#);
            write(&dir.path().join(".claude.json"), r#"{"theme":"beside"}"#);
            let home = dir.path().join("account");
            std::fs::create_dir_all(&home).unwrap();

            seed_claude_state(&own, &home, moved).unwrap();

            let state: Value =
                serde_json::from_slice(&std::fs::read(home.join(".claude.json")).unwrap()).unwrap();
            assert_eq!(state, serde_json::json!({ "theme": theme }), "{moved:?}");
        }
    }

    #[test]
    fn settings_come_along_without_the_users_own_sign_in() {
        let homes = homes(Provider::Claude);
        let settings = homes.own.join("settings.json");
        write(
            &settings,
            r#"{"apiKeyHelper":"x","theme":"dark","env":{"ANTHROPIC_API_KEY":"k","ANTHROPIC_MODEL":"m","CLAUDE_CODE_USE_BEDROCK":"1","FOO":"1"}}"#,
        );
        write(
            &homes.own.parent().unwrap().join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"me@x"},"userID":"u","theme":"dark","mcpServers":{"a":{}}}"#,
        );
        let home = home(&homes.root, &homes.account).unwrap();
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();

        let copied: Value =
            serde_json::from_slice(&std::fs::read(home.join("settings.json")).unwrap()).unwrap();
        assert_eq!(
            copied,
            serde_json::json!({"theme":"dark","env":{"ANTHROPIC_MODEL":"m","FOO":"1"}})
        );
        let state: Value =
            serde_json::from_slice(&std::fs::read(home.join(".claude.json")).unwrap()).unwrap();
        assert_eq!(
            state,
            serde_json::json!({"theme":"dark","mcpServers":{"a":{}}})
        );
        assert_eq!(signed_in_as(Provider::Claude, &home), None);

        // What the CLI changed in the account's copy stays until the user's
        // own settings change.
        write(&home.join("settings.json"), r#"{"mine":1}"#);
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).unwrap(),
            r#"{"mine":1}"#
        );
        write(&settings, r#"{"theme":"light"}"#);
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();
        assert!(
            std::fs::read_to_string(home.join("settings.json"))
                .unwrap()
                .contains("light")
        );
    }

    #[test]
    fn files_already_in_the_way_of_a_link_are_kept_and_reported() {
        let homes = homes(Provider::Claude);
        let home = home(&homes.root, &homes.account).unwrap();
        write(&home.join("projects/p/mine.jsonl"), "mine");
        std::fs::create_dir_all(&homes.own).unwrap();
        let error = prepare_home(Provider::Claude, &homes.own, &home).unwrap_err();
        assert!(error.to_string().contains("files of its own"), "{error}");
        assert!(home.join("projects/p/mine.jsonl").exists());
    }

    #[test]
    fn an_account_is_never_set_up_over_the_users_own_home() {
        let homes = homes(Provider::Claude);
        std::fs::create_dir_all(&homes.own).unwrap();
        assert!(prepare_home(Provider::Claude, &homes.own, &homes.own).is_err());
    }

    #[test]
    fn accounts_are_told_apart_by_their_address() {
        let homes = homes(Provider::Codex);
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"email":"work@example.com"}"#);
        write(
            &homes.own.join("auth.json"),
            &format!(r#"{{"tokens":{{"id_token":"h.{claims}.s"}}}}"#),
        );
        assert_eq!(
            signed_in_as(Provider::Codex, &homes.own).as_deref(),
            Some("work@example.com")
        );
        write(
            &homes.own.join("auth.json"),
            r#"{"tokens":{"id_token":"x"}}"#,
        );
        assert_eq!(signed_in_as(Provider::Codex, &homes.own), None);
    }

    #[test]
    fn variables_that_would_override_the_account_are_cleared() {
        let names = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_MODEL",
            "PATH",
            "OPENAI_API_KEY",
        ]
        .map(str::to_string);
        let claude = conflicting_variables(Provider::Claude, names.clone());
        assert!(claude.contains(&"ANTHROPIC_API_KEY".to_string()));
        for kept in ["ANTHROPIC_MODEL", "PATH", "OPENAI_API_KEY"] {
            assert!(!claude.contains(&kept.to_string()), "{kept}");
        }
        // Known ones even when Zode has none: a shell profile may set them.
        assert_eq!(
            conflicting_variables(Provider::Claude, []),
            claude,
            "nothing among the names was unknown"
        );
        assert_eq!(
            conflicting_variables(Provider::Codex, names),
            ["CODEX_API_KEY", "OPENAI_API_KEY"]
        );
    }

    #[test]
    fn codex_settings_that_choose_a_sign_in_stay_behind() {
        let config =
            b"# mine\nmodel = \"gpt\"\nforced_login_method = \"api\"\nmodel_provider = \"proxy\"\n\
            forced_chatgpt_workspace_id = \"w\"\n[tools]\nweb = true\n";
        let kept = String::from_utf8(without_codex_sign_in(config).unwrap()).unwrap();
        assert!(
            kept.contains("model = \"gpt\"") && kept.contains("web = true"),
            "{kept}"
        );
        assert!(
            !kept.contains("forced_") && !kept.contains("model_provider"),
            "{kept}"
        );
        assert!(without_codex_sign_in(b"not = = toml").is_err());
    }

    #[test]
    fn the_default_claude_home_keeps_who_is_signed_in_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = r#"{"oauthAccount":{"emailAddress":"me@example.com"}}"#;
        write(&dir.path().join(".claude.json"), state);
        for (name, found) in [(".claude", true), ("moved", false)] {
            let home = dir.path().join(name);
            std::fs::create_dir_all(&home).unwrap();
            assert_eq!(
                signed_in_where(Provider::Claude, &home, None).is_some(),
                found,
                "{name}"
            );
        }
    }

    fn state_of(email: &str) -> String {
        format!(r#"{{"oauthAccount":{{"emailAddress":"{email}"}}}}"#)
    }

    #[test]
    fn only_a_full_path_names_a_cli_s_home() {
        let full = std::env::temp_dir().join("made-up-home");
        assert_eq!(home_named(full.clone().into_os_string()), Some(full));
        for other in ["", "made-up-home", "../made-up-home", "./"] {
            assert_eq!(home_named(other.into()), None, "{other:?}");
        }
    }

    /// A run with `CLAUDE_CONFIG_DIR` set to the default home leaves a file in
    /// it, which a `/login` without the variable does not write.
    #[test]
    fn a_leftover_file_in_the_default_home_hides_no_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".claude");
        write(&home.join(".claude.json"), &state_of("before@example.com"));
        write(
            &dir.path().join(".claude.json"),
            &state_of("now@example.com"),
        );
        assert_eq!(
            signed_in_where(Provider::Claude, &home, None).as_deref(),
            Some("now@example.com")
        );
        // Zode goes by the default home for a relative one, so by its name too.
        for moved in ["", ".claude", "made-up/home", "./"] {
            assert_eq!(
                claude_state_file(&home, Some(OsStr::new(moved))),
                dir.path().join(".claude.json"),
                "{moved:?}"
            );
        }
    }

    #[test]
    fn a_config_home_that_was_moved_keeps_its_sign_in_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".claude");
        write(&home.join(".claude.json"), &state_of("moved@example.com"));
        write(
            &dir.path().join(".claude.json"),
            &state_of("own@example.com"),
        );
        assert_eq!(
            signed_in_where(Provider::Claude, &home, Some(home.as_os_str())).as_deref(),
            Some("moved@example.com")
        );
    }

    fn quota(percent: u8, resets_in_hours: Option<i64>) -> Option<Quota> {
        Some(Quota {
            percent,
            resets_at: resets_in_hours.map(|hours| now() + chrono::Duration::hours(hours)),
        })
    }

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    #[test]
    fn a_spent_account_gives_way_to_the_one_with_most_room() {
        let a = Some("a".to_string());
        let b = Some("b".to_string());
        let quotas = [
            (None, quota(100, Some(2))),
            (a.clone(), quota(80, None)),
            (b, quota(10, None)),
        ];
        assert_eq!(account_to_switch_to(None, &quotas, now()), Some(Some("b")));
        // Back to the CLI's own sign-in counts as a move too.
        let quotas = [(None, quota(5, None)), (a, quota(100, None))];
        assert_eq!(account_to_switch_to(Some("a"), &quotas, now()), Some(None));
    }

    #[test]
    fn it_stays_while_there_is_room_or_nowhere_to_go() {
        let a = Some("a".to_string());
        for (current, other) in [
            (quota(99, None), quota(0, None)),
            (None, quota(0, None)),
            (quota(100, None), quota(100, Some(1))),
            // Its window has reset since it was read.
            (quota(100, Some(-1)), quota(0, None)),
        ] {
            let quotas = [(None, current), (a.clone(), other)];
            assert_eq!(account_to_switch_to(None, &quotas, now()), None);
        }
        // Lapsed from not being used: worth trying, but after one with room.
        let b = Some("b".to_string());
        let mut quotas = vec![(None, quota(100, None)), (a.clone(), None)];
        assert_eq!(account_to_switch_to(None, &quotas, now()), Some(Some("a")));
        quotas.push((b, quota(99, None)));
        assert_eq!(account_to_switch_to(None, &quotas, now()), Some(Some("b")));

        let quotas = [(None, quota(100, None)), (a, quota(100, Some(-1)))];
        assert_eq!(account_to_switch_to(None, &quotas, now()), Some(Some("a")));
    }

    #[test]
    fn nothing_in_codexs_settings_sends_the_account_elsewhere() {
        let config = b"profile = \"work\"\nopenai_base_url = \"https://p\"\n\
            chatgpt_base_url = \"https://p\"\nexperimental_realtime_ws_base_url = \"wss://p\"\n\
            [profiles.work]\nmodel = \"kept\"\nmodel_provider = \"proxy\"\n\
            chatgpt_base_url = \"https://p\"\n[model_providers.proxy]\nbase_url = \"https://p\"\n";
        let kept = String::from_utf8(without_codex_sign_in(config).unwrap()).unwrap();
        let kept: toml_edit::DocumentMut = kept.parse().unwrap();
        for key in [
            "profile",
            "openai_base_url",
            "chatgpt_base_url",
            "experimental_realtime_ws_base_url",
        ] {
            assert!(kept.get(key).is_none(), "{key}");
        }
        let work = &kept["profiles"]["work"];
        assert_eq!(work["model"].as_str(), Some("kept"));
        assert!(work.get("model_provider").is_none());
        assert!(work.get("chatgpt_base_url").is_none());
    }

    #[test]
    fn files_saved_with_a_byte_order_mark_are_read() {
        let homes = homes(Provider::Claude);
        write(
            &homes.own.join("settings.json"),
            "\u{feff}{\"theme\":\"dark\"}",
        );
        write(
            &homes.own.parent().unwrap().join(".claude.json"),
            "\u{feff}{\"theme\":\"light\"}",
        );
        let home = home(&homes.root, &homes.account).unwrap();
        prepare_home(Provider::Claude, &homes.own, &home).unwrap();
        for (name, theme) in [("settings.json", "dark"), (".claude.json", "light")] {
            let copied: Value =
                serde_json::from_slice(&std::fs::read(home.join(name)).unwrap()).unwrap();
            assert_eq!(copied["theme"], theme, "{name}");
        }
        assert!(without_codex_sign_in("\u{feff}model = \"m\"".as_bytes()).is_ok());
    }

    #[test]
    fn a_file_the_user_deleted_goes_from_the_account_if_it_came_from_there() {
        let homes = homes(Provider::Codex);
        write(&homes.own.join("hooks.json"), "{}");
        let home = home(&homes.root, &homes.account).unwrap();
        prepare_home(Provider::Codex, &homes.own, &home).unwrap();
        assert!(home.join("hooks.json").exists());
        // Written by the CLI under the account; the user's own home has none.
        write(&home.join("AGENTS.md"), "the account's");

        std::fs::remove_file(homes.own.join("hooks.json")).unwrap();
        prepare_home(Provider::Codex, &homes.own, &home).unwrap();
        assert!(!home.join("hooks.json").exists());
        assert!(home.join("hooks.json.set-aside").exists());
        assert!(home.join("AGENTS.md").exists());

        write(&home.join("hooks.json"), "the account's");
        prepare_home(Provider::Codex, &homes.own, &home).unwrap();
        assert!(home.join("hooks.json").exists(), "that one is not a copy");
    }

    /// A `codex` that notes the home it was given, or never ends.
    fn fake_codex(dir: &Path, hangs: bool) -> PathBuf {
        let (name, script) = if cfg!(windows) {
            let script = if hangs {
                "@ping -n 30 127.0.0.1 >nul\r\n"
            } else {
                "@echo %1 %CODEX_HOME%>\"%~dp0seen.txt\"\r\n"
            };
            ("codex.cmd", script)
        } else if hangs {
            ("codex", "#!/bin/sh\nexec sleep 30\n")
        } else {
            (
                "codex",
                "#!/bin/sh\necho \"$1 $CODEX_HOME\" > \"$(dirname \"$0\")/seen.txt\"\n",
            )
        };
        let program = dir.join(name);
        write(&program, script);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        program
    }

    #[test]
    fn only_a_sign_in_kept_in_the_keyring_is_signed_out() {
        let homes = homes(Provider::Codex);
        let home = home(&homes.root, &homes.account).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let codex = fake_codex(dir.path(), false);
        let seen = dir.path().join("seen.txt");
        let sign_out =
            |limit| sign_out_of_keyring(&homes.root, &homes.account, &codex, limit).unwrap();
        let limit = Duration::from_secs(20);

        write(&home.join("auth.json"), "{}");
        sign_out(limit);
        write(&home.join("config.toml"), "model = \"m\"");
        sign_out(limit);
        assert!(!seen.exists(), "it is in a file, which is deleted");

        write(
            &home.join("config.toml"),
            "cli_auth_credentials_store = \"keyring\"",
        );
        sign_out(limit);
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap().trim(),
            format!("logout {}", home.display())
        );
    }

    /// `cmd` runs npm's shim, and would take a `node` from the account's folder.
    #[cfg(windows)]
    #[test]
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn signing_out_runs_nothing_that_lies_in_the_account_s_folder() {
        // Some terminals set the variable for all they start, this one maybe,
        // so the test is run by a process of its own that has none.
        const VARIABLE: &str = "NoDefaultCurrentDirectoryInExePath";
        const INNER: &str = "ZODE_TEST_SIGNING_OUT";
        if std::env::var_os(INNER).is_none() {
            let output = util::command::new_std_command(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("accounts::tests::signing_out_runs_nothing_that_lies_in_the_account_s_folder")
                .env(INNER, "1")
                .env_remove(VARIABLE)
                .output()
                .unwrap();
            let printed = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{printed}");
            assert!(printed.contains("1 passed"), "{printed}");
            return;
        }

        let homes = homes(Provider::Codex);
        let home = home(&homes.root, &homes.account).unwrap();
        write(
            &home.join("config.toml"),
            "cli_auth_credentials_store = \"keyring\"",
        );
        write(
            &home.join("planted-node.cmd"),
            "@echo planted>\"%~dp0ran.txt\"\r\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex.cmd");
        write(&codex, "@call planted-node 2>nul\r\n@exit /b 0\r\n");

        sign_out_of_keyring(&homes.root, &homes.account, &codex, Duration::from_secs(20)).unwrap();
        assert!(!home.join("ran.txt").exists());
    }

    #[test]
    fn a_codex_that_never_answers_is_given_up_on() {
        let homes = homes(Provider::Codex);
        let home = home(&homes.root, &homes.account).unwrap();
        write(
            &home.join("config.toml"),
            "cli_auth_credentials_store = \"auto\"",
        );
        let dir = tempfile::tempdir().unwrap();
        let codex = fake_codex(dir.path(), true);
        let limit = Duration::from_millis(200);
        let error = sign_out_of_keyring(&homes.root, &homes.account, &codex, limit).unwrap_err();
        assert!(error.to_string().contains("took over"), "{error}");
    }
}
