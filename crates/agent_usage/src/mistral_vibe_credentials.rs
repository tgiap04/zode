//! The sign-in Mistral Vibe would use, found in the order it looks: the
//! environment, its `.env`, then the system's keyring. Read only.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    usage_keyring::{Item, Keyring, Lookup, Through, Unreadable},
    usage_machine::Machine,
    usage_secrets::Secret,
    zcode_credentials::read_capped,
};

const API_KEY_VARIABLE: &str = "MISTRAL_API_KEY";
const API_KEY_ITEMS: [Item; 2] = [
    Item {
        service: "ai.mistral.vibe",
        account: API_KEY_VARIABLE,
    },
    Item {
        service: "vibe",
        account: API_KEY_VARIABLE,
    },
];
/// Where the browser sign-in is kept.
const OIDC_ITEM: Item = Item {
    service: "ai.mistral.vibe.oidc",
    account: "cli-oidc:v1:tokens",
};
/// How long a keyring found empty is left alone.
const MISS_KEPT: Duration = Duration::from_secs(10 * 60);
const FILE_LIMIT: usize = 64 * 1024;

pub(crate) enum Credential {
    ApiKey(Secret),
    Oidc {
        id_token: Secret,
        /// In seconds since 1970.
        expires_at: Option<f64>,
        organization_id: String,
        workspace_id: String,
    },
    /// Signed in, with the workspace the token acts in not yet stored.
    OidcWithoutTenant,
    /// macOS holds the sign-in for Vibe alone.
    OidcUnreadable,
}

enum Probe {
    Found(Credential),
    Nothing,
    /// No program to ask with, which says nothing of being signed in.
    ToolMissing,
}

#[derive(Default)]
struct Held {
    /// Asked for by a person, whatever was found before.
    forced: bool,
    /// What the keyring of one Vibe home last held.
    looked: Option<(PathBuf, Looked)>,
}

enum Looked {
    Found,
    Nothing {
        fingerprint: Option<String>,
        at: Instant,
        found_before: bool,
    },
}

#[derive(Clone, Default)]
pub(crate) struct Memory(Arc<Mutex<Held>>);

impl Memory {
    pub(crate) fn ask_again(&self) {
        self.held().forced = true;
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The sign-in to use, `None` where there is none.
pub(crate) async fn read(
    machine: &Machine,
    memory: &Memory,
    through: &Through<'_>,
) -> Result<Option<Credential>, Unreadable> {
    let forced = std::mem::take(&mut memory.held().forced);
    let trimmed = |name: &str| {
        machine
            .variable(name)
            .map(|value| Zeroizing::new(value.trim().to_string()))
            .filter(|value| !value.is_empty())
    };
    if let Some(key) = trimmed(API_KEY_VARIABLE) {
        return Ok(Some(Credential::ApiKey(key)));
    }
    let home = trimmed("VIBE_HOME")
        .map(|home| PathBuf::from(home.as_str()))
        // A relative one would name a folder of whatever Zode was started in.
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| machine.home.join(".vibe"));
    if let Ok(content) = read_capped(&home.join(".env"), FILE_LIMIT)
        && let Ok(content) = std::str::from_utf8(&content)
        && let Some(key) = dotenv_key(content)
    {
        return Ok(Some(Credential::ApiKey(key)));
    }

    let fingerprint = fingerprint(&home);
    let now = through.executor.now();
    let found_before = {
        let held = memory.held();
        let looked = held
            .looked
            .as_ref()
            .filter(|(of, _)| *of == home)
            .map(|(_, looked)| looked);
        let found_before = matches!(
            looked,
            Some(
                Looked::Found
                    | Looked::Nothing {
                        found_before: true,
                        ..
                    }
            )
        );
        if !forced {
            // Where Vibe was never set up, no program is run to say so.
            if fingerprint.is_none() && !found_before {
                return Ok(None);
            }
            if let Some(Looked::Nothing {
                fingerprint: then,
                at,
                ..
            }) = looked
                && *then == fingerprint
                && now.saturating_duration_since(*at) < MISS_KEPT
            {
                return Ok(None);
            }
        }
        found_before
    };

    // A keyring that could not be read is not remembered either way.
    let probe = probe(&machine.keyring, through).await?;
    let (looked, credential) = match probe {
        Probe::Found(credential) => (Looked::Found, Some(credential)),
        Probe::Nothing => (
            Looked::Nothing {
                fingerprint,
                at: now,
                found_before,
            },
            None,
        ),
        Probe::ToolMissing => return Ok(None),
    };
    memory.held().looked = Some((home, looked));
    Ok(credential)
}

async fn probe(keyring: &Keyring, through: &Through<'_>) -> Result<Probe, Unreadable> {
    for item in API_KEY_ITEMS {
        match keyring.read(through, item).await? {
            Lookup::Found(secret) => {
                let key = secret.trim();
                if looks_like_a_key(key) {
                    let key = Zeroizing::new(key.to_string());
                    return Ok(Probe::Found(Credential::ApiKey(key)));
                }
            }
            Lookup::Missing => {}
            Lookup::ToolMissing => return Ok(Probe::ToolMissing),
        }
    }
    // Reading it there would raise a prompt at every poll.
    if keyring.hides_another_s_secret() {
        return Ok(if keyring.holds(through, OIDC_ITEM).await? {
            Probe::Found(Credential::OidcUnreadable)
        } else {
            Probe::Nothing
        });
    }
    Ok(match keyring.read(through, OIDC_ITEM).await? {
        Lookup::Found(tokens) => oidc(&tokens).map_or(Probe::Nothing, Probe::Found),
        Lookup::Missing => Probe::Nothing,
        Lookup::ToolMissing => Probe::ToolMissing,
    })
}

/// A Mistral key is letters and digits; an entry of some other program under
/// the same name is not one.
fn looks_like_a_key(text: &str) -> bool {
    (20..=200).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn oidc(tokens: &str) -> Option<Credential> {
    let tokens: Value = serde_json::from_str(tokens).ok()?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
    };
    let id_token = Zeroizing::new(text(tokens.get("id_token"))?);
    let tenant = tokens.get("tenant");
    let organization_id = text(tenant.and_then(|tenant| tenant.get("organization_id")));
    let workspace_id = text(tenant.and_then(|tenant| tenant.get("workspace_id")));
    Some(match (organization_id, workspace_id) {
        (Some(organization_id), Some(workspace_id)) => Credential::Oidc {
            id_token,
            expires_at: tokens.get("id_token_expires_at").and_then(Value::as_f64),
            organization_id,
            workspace_id,
        },
        _ => Credential::OidcWithoutTenant,
    })
}

/// What changes in a Vibe home when somebody signs in, `None` where there is
/// no home.
fn fingerprint(home: &Path) -> Option<String> {
    let of_home = match std::fs::metadata(home) {
        Ok(of_home) if of_home.is_dir() => of_home,
        Ok(_) => return None,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(_) => return Some("unreadable".to_string()),
    };
    let config = std::fs::metadata(home.join("config.toml"))
        .map(|config| (config.modified().ok(), config.len()))
        .map_err(|error| error.kind());
    Some(format!("{:?}|{config:?}", of_home.modified().ok()))
}

/// `MISTRAL_API_KEY` as a `.env` file sets it, read the way Node reads one:
/// nothing is expanded, quotes may span lines and the last line wins.
pub(crate) fn dotenv_key(content: &str) -> Option<Secret> {
    // How far the next line starts.
    let after_line = |text: &str| text.find('\n').map_or(text.len(), |end| end + 1);
    let mut key = "";
    let mut rest = content;
    loop {
        rest = rest.trim_start();
        let Some(split) = rest.find(['=', '\n']) else {
            break;
        };
        if rest.starts_with('#') || rest[split..].starts_with('\n') {
            rest = &rest[after_line(rest)..];
            continue;
        }
        let name = rest[..split].trim();
        let name = name.strip_prefix("export ").unwrap_or(name).trim();
        let value = rest[split + 1..].trim_start_matches([' ', '\t']);
        let quoted = value
            .chars()
            .next()
            .filter(|quote| matches!(quote, '"' | '\'' | '`'))
            .and_then(|quote| value[1..].split_once(quote));
        let (value, next) = match quoted {
            Some((inside, after)) => (inside, &after[after_line(after)..]),
            None => {
                let (line, next) = value.split_once('\n').unwrap_or((value, ""));
                (line.split('#').next().unwrap_or_default(), next)
            }
        };
        if name == API_KEY_VARIABLE {
            key = value.trim();
        }
        rest = next;
    }
    (!key.is_empty()).then(|| Zeroizing::new(key.to_string()))
}
