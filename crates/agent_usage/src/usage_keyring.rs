//! Reading another tool's secret from the system's keyring: Windows Credential
//! Manager, macOS `security` or `secret-tool`. Nothing is written or deleted,
//! and a test build reads only what a test stood in.

use std::time::Duration;

use gpui::BackgroundExecutor;
use zeroize::Zeroizing;

use crate::{
    usage_cli::{Call, Programs},
    usage_keychain::KeychainPrompts,
    usage_parts::READS_THIS_MACHINE,
    usage_secrets::Secret,
    usage_session_bus::secret_service_environment,
};

/// An entry as Python's `keyring` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) service: &'static str,
    pub(crate) account: &'static str,
}

/// Not `Debug`, for the secret it may hold.
pub(crate) enum Lookup {
    Found(Secret),
    Missing,
    /// There is nothing to ask the keyring with, as only Linux can find.
    #[cfg_attr(
        not(any(test, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    ToolMissing,
}

/// Locked, refused or no answer in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unreadable;

pub(crate) type Answer = Result<Lookup, Unreadable>;

/// What a lookup goes through.
pub(crate) struct Through<'a> {
    pub(crate) programs: &'a Programs,
    pub(crate) prompts: &'a KeychainPrompts,
    pub(crate) executor: &'a BackgroundExecutor,
}

/// How long a tool may take to answer for a keyring.
const TOOL_DEADLINE: Duration = Duration::from_secs(5);
pub(crate) const SECURITY: &str = "/usr/bin/security";
/// What `security` exits with where there is no such entry.
const SECURITY_NOT_FOUND: i32 = 44;

#[derive(Clone, Default)]
pub(crate) struct Keyring {
    #[cfg(test)]
    pub(crate) stand_in: Option<std::sync::Arc<crate::usage_test_cli::FakeKeyring>>,
}

impl Keyring {
    pub(crate) async fn read(&self, through: &Through<'_>, item: Item) -> Answer {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.read(item);
        }
        // The keyring is the person's own: never read by a test.
        if !READS_THIS_MACHINE {
            return Ok(Lookup::Missing);
        }
        system(through, item).await
    }

    /// Whether this is macOS, where an entry made by another program can be
    /// seen and not read without asking the user.
    pub(crate) fn hides_another_s_secret(&self) -> bool {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.macos;
        }
        cfg!(target_os = "macos")
    }

    /// Whether macOS has the entry, asked without its secret.
    pub(crate) async fn holds(
        &self,
        through: &Through<'_>,
        item: Item,
    ) -> Result<bool, Unreadable> {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.holds(item);
        }
        if !READS_THIS_MACHINE {
            return Ok(false);
        }
        Ok(matches!(
            security(through, item, false).await?,
            Lookup::Found(_)
        ))
    }
}

#[cfg(target_os = "macos")]
async fn system(through: &Through<'_>, item: Item) -> Answer {
    security(through, item, true).await
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
async fn system(through: &Through<'_>, item: Item) -> Answer {
    secret_tool(through, item).await
}

/// Credential Manager, where Python's `keyring` names an entry `account@service`
/// or, the first one for a service, `service` alone.
#[cfg(target_os = "windows")]
async fn system(_through: &Through<'_>, item: Item) -> Answer {
    let qualified = format!("{}@{}", item.account, item.service);
    // Another program may own the plain name `vibe`, and the entry's user
    // cannot be checked.
    let targets: &[&str] = if item.service == "vibe" {
        &[qualified.as_str()]
    } else {
        &[qualified.as_str(), item.service]
    };
    for target in targets {
        if let Some(secret) = credential(target)? {
            return Ok(Lookup::Found(secret));
        }
    }
    Ok(Lookup::Missing)
}

#[cfg(target_os = "windows")]
fn credential(target: &str) -> Result<Option<Secret>, Unreadable> {
    use windows::{
        Win32::{
            Foundation::ERROR_NOT_FOUND,
            Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW},
        },
        core::PCWSTR,
    };

    let name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `name` ends in a nul and outlives the call, which writes only
    // `found`.
    let read = unsafe { CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None, &mut found) };
    if let Err(error) = read {
        return if error.code() == ERROR_NOT_FOUND.to_hresult() {
            Ok(None)
        } else {
            Err(Unreadable)
        };
    }
    if found.is_null() {
        return Ok(None);
    }
    // SAFETY: a read that succeeded hands back one credential, whose blob is as
    // long as it says; it is freed here and nothing borrowed from it leaves.
    unsafe {
        let blob = (*found).CredentialBlob;
        let secret = if blob.is_null() {
            None
        } else {
            from_utf16le(std::slice::from_raw_parts(
                blob,
                (*found).CredentialBlobSize as usize,
            ))
        };
        CredFree(found as *const _ as _);
        Ok(secret)
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
)))]
async fn system(_through: &Through<'_>, _item: Item) -> Answer {
    Ok(Lookup::Missing)
}

/// macOS's `security`, which may stand a prompt in front of the user: an entry
/// nobody answered for is not asked about again until a person asks.
pub(crate) async fn security(through: &Through<'_>, item: Item, secret: bool) -> Answer {
    if through.prompts.is_left(item.service, item.account) {
        return Err(Unreadable);
    }
    let mut args = vec![
        "find-generic-password",
        "-s",
        item.service,
        "-a",
        item.account,
    ];
    if secret {
        args.push("-w");
    }
    let call = Call {
        program: SECURITY.into(),
        args: args.into_iter().map(Into::into).collect(),
        env: Vec::new(),
        deadline: TOOL_DEADLINE,
        limit: crate::usage_cli::OUTPUT_LIMIT,
    };
    match through.programs.run(through.executor, call).await {
        Ok(ran) if ran.code == Some(SECURITY_NOT_FOUND) => Ok(Lookup::Missing),
        Ok(ran) if ran.code == Some(0) => Ok(printed_secret(
            std::str::from_utf8(&ran.stdout).unwrap_or_default().trim(),
        )),
        _ => {
            through.prompts.leave(item.service, item.account);
            Err(Unreadable)
        }
    }
}

/// `secret-tool`, searched without unlocking anything, so that a read on the
/// timer asks nobody.
#[cfg_attr(
    not(any(test, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub(crate) async fn secret_tool(through: &Through<'_>, item: Item) -> Answer {
    let Some(program) = through.programs.find("secret-tool") else {
        return Ok(Lookup::ToolMissing);
    };
    let call = Call {
        program,
        args: ["search", "service", item.service, "username", item.account]
            .map(Into::into)
            .to_vec(),
        env: secret_service_environment(),
        deadline: TOOL_DEADLINE,
        limit: crate::usage_cli::OUTPUT_LIMIT,
    };
    let ran = through
        .programs
        .run(through.executor, call)
        .await
        .map_err(|_| Unreadable)?;
    if ran.code != Some(0) {
        return Err(Unreadable);
    }
    let printed = std::str::from_utf8(&ran.stdout).map_err(|_| Unreadable)?;
    let secret = printed
        .lines()
        .find_map(|line| line.strip_prefix("secret = "))
        .unwrap_or_default();
    // An entry listed without its secret is in a locked collection.
    if secret.is_empty() && printed.lines().any(|line| line.starts_with('[')) {
        return Err(Unreadable);
    }
    Ok(printed_secret(secret))
}

fn printed_secret(secret: &str) -> Lookup {
    if secret.is_empty() {
        Lookup::Missing
    } else {
        Lookup::Found(Zeroizing::new(secret.to_string()))
    }
}

/// The text of a secret kept in UTF-16, as Windows's `keyring` writes it.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn from_utf16le(bytes: &[u8]) -> Option<Secret> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = Zeroizing::new(
        bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>(),
    );
    String::from_utf16(&units).ok().map(Zeroizing::new)
}

#[cfg(test)]
#[path = "usage_keyring_tests.rs"]
mod tests;
