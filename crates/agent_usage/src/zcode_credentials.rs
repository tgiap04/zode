//! Where a GLM Coding Plan key is found when none is saved in Zode: the files
//! ZCode keeps, which are only ever read. Ported from Orca's
//! `zcode-usage-credentials.ts` (MIT).

use std::{
    collections::HashMap,
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use http_client::Url;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    usage_machine::{Machine, one_line},
    usage_secrets::Secret,
    zcode_app_files,
};

pub(crate) const ZAI_ORIGIN: &str = "https://api.z.ai";
pub(crate) const BIGMODEL_ORIGIN: &str = "https://open.bigmodel.cn";

/// The hosts that serve a Coding Plan, each with where its key is sent.
const PLAN_HOSTS: [(&str, &str); 3] = [
    ("api.z.ai", ZAI_ORIGIN),
    ("open.bigmodel.cn", BIGMODEL_ORIGIN),
    ("dev.bigmodel.cn", "https://dev.bigmodel.cn"),
];

pub(crate) const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// A key and the one host it may be sent to.
pub(crate) struct Plan {
    pub(crate) key: Secret,
    pub(crate) origin: &'static str,
    /// Tells one account and key from another without holding either.
    pub(crate) identity: [u8; 32],
}

/// What ZCode's files gave.
pub(crate) enum Found {
    /// No Coding Plan in them, or no files.
    Nothing,
    /// Sealed with the OS keychain, which only ZCode can open.
    OsKeychain,
    Unreadable,
    Plan(Plan),
}

impl std::fmt::Debug for Found {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Nothing => formatter.write_str("Nothing"),
            Self::OsKeychain => formatter.write_str("OsKeychain"),
            Self::Unreadable => formatter.write_str("Unreadable"),
            Self::Plan(plan) => write!(formatter, "Plan({})", plan.origin),
        }
    }
}

/// The plan `key` opens at `base_url`. The address comes from a file, so only a
/// host that serves a Coding Plan is believed, and only over HTTPS.
pub(crate) fn plan_for(key: &str, base_url: &str, account: &str) -> Option<Plan> {
    let key = one_line(key)?;
    let url = Url::parse(base_url).ok()?;
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let (_, origin) = PLAN_HOSTS.iter().find(|(known, _)| *known == host)?;
    let mut identity = Sha256::new();
    for part in [account, origin, key.as_str()] {
        identity.update(part.as_bytes());
        identity.update([0]);
    }
    Some(Plan {
        identity: identity.finalize().into(),
        key,
        origin,
    })
}

/// The app's files are asked first. What they hold settles the matter, so that
/// another account's quota never stands for the chosen one's.
pub(crate) fn from_files(machine: &Machine) -> Found {
    zcode_app_files::from_app(machine).unwrap_or_else(|| {
        let path = machine.home.join(".zcode").join("cli").join("config.json");
        terminal_plan(&path).map_or(Found::Nothing, Found::Plan)
    })
}

#[derive(Deserialize)]
struct TerminalConfig<'a> {
    model: Model,
    /// Left as written, so that only the chosen entry is read and none of the
    /// others' keys is copied.
    #[serde(borrow)]
    provider: HashMap<String, &'a RawValue>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Model {
    Name(String),
    Roles { main: String },
}

#[derive(Deserialize)]
struct Provider {
    options: Option<Options>,
}

#[derive(Deserialize)]
struct Options {
    #[serde(rename = "apiKey")]
    api_key: Option<Secret>,
    #[serde(rename = "baseURL")]
    base_url: Option<String>,
}

/// The plan of the provider `zcode`'s main model is asked of.
fn terminal_plan(path: &Path) -> Option<Plan> {
    let content = read_capped(path, MAX_FILE_BYTES).ok()?;
    let config: TerminalConfig = serde_json::from_slice(&content).ok()?;
    let (Model::Name(name) | Model::Roles { main: name }) = &config.model;
    let (provider, model) = name.split_once('/')?;
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    let chosen: Provider = serde_json::from_str(config.provider.get(provider)?.get()).ok()?;
    let options = chosen.options?;
    plan_for(
        options.api_key.as_ref()?,
        options.base_url.as_deref()?,
        provider,
    )
}

/// The file at `path`, refused when it is no file or holds more than `limit`.
pub(crate) fn read_capped(path: &Path, limit: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    // Asked before opening, so that a pipe in its place cannot hold the reader.
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut content = Zeroizing::new(Vec::new());
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut content)?;
    if content.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(content)
}

/// A path as a user writes it in a variable. `None` for a relative one, which
/// would name a file of whatever project Zode was started in.
pub(crate) fn user_path(value: &str, home: &Path) -> Option<PathBuf> {
    let path = match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if value == "~" => home.to_path_buf(),
        None => PathBuf::from(value),
    };
    path.is_absolute().then_some(path)
}

#[cfg(test)]
#[path = "zcode_credentials_tests.rs"]
pub(crate) mod tests;
