//! What a reader of a saved key is handed: the machine it may look at, the
//! secrets saved for its agent and the options in force.

use i18n::{Message, tr_message};
use std::{path::PathBuf, sync::Arc};

use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, grok_cli, mistral_vibe_credentials, muse,
    usage_cli::Programs,
    usage_keychain::KeychainPrompts,
    usage_keyring::Keyring,
    usage_parts::READS_THIS_MACHINE,
    usage_secrets::{COOKIE, Secret},
    usage_settings::AgentUsageSettings,
    zcode_team::TeamMemory,
};

const UNNAMED: &str = "unknown";

/// A home directory and an environment, this machine's or a test's.
#[derive(Clone)]
pub(crate) struct Machine {
    pub(crate) home: PathBuf,
    /// The signed-in user as the system names them, `unknown` where it cannot.
    pub(crate) user: Arc<str>,
    variables: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub(crate) programs: Programs,
    pub(crate) keyring: Keyring,
}

impl Machine {
    /// The one Zode runs on, `None` in a test build.
    pub(crate) fn this() -> Option<Self> {
        READS_THIS_MACHINE.then(|| Self {
            home: util::paths::home_dir().clone(),
            // As ZCode asks for it: the environment may not say, or say another.
            user: whoami::username()
                .inspect_err(|error| log::warn!("agent usage: no user name: {error}"))
                .map_or_else(|_| UNNAMED.into(), Into::into),
            variables: Arc::new(|name| std::env::var(name).ok()),
            programs: Programs::default(),
            keyring: Keyring::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn test(home: impl Into<PathBuf>, variables: &[(&str, &str)]) -> Self {
        let variables: std::collections::HashMap<String, String> = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Self {
            home: home.into(),
            user: UNNAMED.into(),
            variables: Arc::new(move |name| variables.get(name).cloned()),
            // Nothing installed and nothing in the keyring, until a test says.
            programs: Arc::new(crate::usage_test_cli::FakePrograms::default()).programs(),
            keyring: Arc::new(crate::usage_test_cli::FakeKeyring::default()).keyring(),
        }
    }

    /// Names the user the system says is signed in.
    #[cfg(test)]
    pub(crate) fn with_user(self, user: &str) -> Self {
        Self {
            user: user.into(),
            ..self
        }
    }

    #[cfg(test)]
    pub(crate) fn with_programs(self, programs: Programs) -> Self {
        Self { programs, ..self }
    }

    #[cfg(test)]
    pub(crate) fn with_keyring(self, keyring: Keyring) -> Self {
        Self { keyring, ..self }
    }

    /// The variable `name` as it is set, which may hold a key.
    pub(crate) fn variable(&self, name: &str) -> Option<Secret> {
        (self.variables)(name).map(Zeroizing::new)
    }
}

/// The secrets of one agent as the keychain answered for them.
#[derive(Default)]
pub(crate) struct Saved(pub(crate) Vec<(&'static str, Result<Option<Secret>, ()>)>);

impl Saved {
    /// The secret saved as `name`. `Err` where the keychain could not be read,
    /// which is not the same as having none saved.
    pub(crate) fn get(&self, name: &str) -> Result<Option<&Secret>, ()> {
        match self.0.iter().find(|(saved, _)| *saved == name) {
            Some((_, Ok(value))) => Ok(value.as_ref()),
            Some((_, Err(()))) => Err(()),
            None => Ok(None),
        }
    }
}

pub(crate) struct Handed {
    pub(crate) machine: Machine,
    pub(crate) saved: Saved,
    pub(crate) options: AgentUsageSettings,
    /// What ZCode's reader learned of a Team plan on earlier reads.
    pub(crate) team: TeamMemory,
    /// What the readers of other tools' sign-ins remember between reads.
    pub(crate) memory: ReaderMemory,
    /// The keyring entries nobody answered for, not asked about again.
    pub(crate) prompts: KeychainPrompts,
}

#[derive(Clone, Default)]
pub(crate) struct ReaderMemory {
    pub(crate) grok: grok_cli::Memory,
    pub(crate) vibe: mistral_vibe_credentials::Memory,
    pub(crate) muse: muse::Memory,
}

/// A key or cookie as one line, `None` where there is nothing in it.
pub(crate) fn one_line(value: &str) -> Option<Secret> {
    let value = value.trim();
    (!value.is_empty() && !value.contains(['\r', '\n'])).then(|| Secret::new(value.to_string()))
}

impl Handed {
    /// The secret saved as `name`. A keychain that cannot be read is a
    /// failure, so that nothing else stands in for the saved secret unsaid;
    /// `called` is what the failure calls it.
    pub(crate) fn secret(&self, name: &str, called: &str) -> Result<Option<Secret>, Failure> {
        let saved = self.saved.get(name).map_err(|()| {
            Failure::new(
                FailureKind::KeychainUnavailable,
                tr_message!(
                    "{called} could not be decrypted",
                    called = Message::from(called)
                ),
            )
        })?;
        let Some(value) = saved else {
            return Ok(None);
        };
        // A browser's export of its cookies runs over several lines.
        let usable = if name == COOKIE {
            Some(Secret::new(value.trim().to_string())).filter(|value| !value.is_empty())
        } else {
            one_line(value)
        };
        usable.map(Some).ok_or_else(|| {
            Failure::new(
                FailureKind::Parse,
                tr_message!(
                    "The saved {called} is unusable",
                    called = Message::from(called)
                ),
            )
        })
    }
}
