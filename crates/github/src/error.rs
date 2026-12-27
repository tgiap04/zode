use std::time::{Duration, SystemTime};

use i18n::{Message, mark, tr_message};

/// Every message here is meant to be shown to the user as is. None of them
/// carries the token: the variants hold only what GitHub or the system said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GithubError {
    NotSignedIn,
    TokenRevoked,
    MissingScope {
        scope: String,
    },
    SsoRequired {
        authorize_url: String,
    },
    OrgRestricted {
        org: Option<String>,
    },
    RateLimited {
        reset_at: Option<SystemTime>,
        /// The wait GitHub named in `retry-after`, as sent. The write queue
        /// holds writes back for at most [`crate::MAX_WRITE_PAUSE`].
        retry_after: Option<Duration>,
    },
    NotFound,
    Forbidden {
        message: String,
    },
    Rejected {
        message: String,
    },
    Network {
        message: String,
    },
    /// A write whose answer never arrived whole: it may have reached GitHub
    /// and been applied. Unlike [`GithubError::Network`], sending it again
    /// can duplicate it.
    OutcomeUnknown {
        message: String,
    },
    UnexpectedResponse {
        message: String,
    },
    GhCli {
        message: String,
    },
    Keychain {
        message: String,
    },
}

fn restricted(organization: Option<&str>) -> Message {
    match organization {
        Some(organization) => tr_message!(
            "The organization {organization} restricts which apps can read its data. Ask an owner to approve the app, then reload.",
            organization
        ),
        None => mark(
            "The organization restricts which apps can read its data. Ask an owner to approve the app, then reload.",
        )
        .into(),
    }
}

fn rate_limited(retry_after: Option<Duration>) -> Message {
    match retry_after {
        Some(wait) => tr_message!(
            "GitHub's rate limit was reached. GitHub asked to wait {seconds} s.",
            seconds = wait.as_secs()
        ),
        None => mark("GitHub's rate limit was reached. Try again once it resets.").into(),
    }
}

/// `{}` is English, for logs and a paired phone. `{:#}` is in the language of the
/// interface, as in [`Message`].
impl std::fmt::Display for GithubError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(formatter)
    }
}

impl std::error::Error for GithubError {}

impl GithubError {
    /// In both languages, for a value that outlives this error.
    pub fn message(&self) -> Message {
        match self {
            Self::NotSignedIn => mark("Not signed in to GitHub. Sign in with the GitHub CLI (`gh auth login`) or connect an account.").into(),
            Self::TokenRevoked => mark("GitHub no longer accepts this token. Connect the account again.").into(),
            Self::MissingScope { scope } => tr_message!("The GitHub token lacks the `{scope}` scope. Grant it with `gh auth refresh -s {scope}` or connect the account again.", scope),
            Self::SsoRequired { .. } => mark("This organization uses SAML single sign-on. Authorize the token for it on GitHub, then reload.").into(),
            Self::OrgRestricted { org } => restricted(org.as_deref()),
            Self::RateLimited { retry_after, .. } => rate_limited(*retry_after),
            Self::NotFound => mark("GitHub could not find this, or the token cannot see it.").into(),
            Self::Forbidden { message } => tr_message!("GitHub refused the request: {message}", message),
            Self::Rejected { message } => tr_message!("GitHub rejected the change: {message}", message),
            Self::Network { message } => tr_message!("Could not reach GitHub: {message}", message),
            Self::OutcomeUnknown { message } => tr_message!("GitHub may already have applied this change ({message}). Reload and check before trying again.", message),
            Self::UnexpectedResponse { message } => tr_message!("GitHub sent an answer Zode could not read: {message}", message),
            Self::GhCli { message } => tr_message!("The GitHub CLI failed: {message}", message),
            Self::Keychain { message } => tr_message!("Could not read the GitHub token from the system keychain: {message}", message),
        }
    }

    /// For a write that failed: `false` only when it is certain nothing was
    /// changed. A server error or an answer that does not read can come
    /// after the change was made.
    pub fn may_have_been_applied(&self) -> bool {
        matches!(
            self,
            Self::OutcomeUnknown { .. } | Self::UnexpectedResponse { .. }
        )
    }
}

pub type GithubResult<T> = Result<T, GithubError>;

/// Longest service message passed on to the user.
const MAX_MESSAGE_CHARACTERS: usize = 300;

/// A message from GitHub, trimmed and cut short so a huge body cannot flood a
/// toast.
pub(crate) fn shorten_message(message: &str) -> String {
    let message = message.trim();
    if message.is_empty() {
        return "no details given".to_string();
    }
    match message.char_indices().nth(MAX_MESSAGE_CHARACTERS) {
        Some((cut, _)) => format!("{}…", &message[..cut]),
        None => message.to_string(),
    }
}

pub(crate) fn unexpected(message: impl std::fmt::Display) -> GithubError {
    GithubError::UnexpectedResponse {
        message: shorten_message(&message.to_string()),
    }
}

/// GitHub explains an organization's OAuth App restriction in prose, naming
/// the organization between backticks.
pub(crate) fn org_restriction(message: &str) -> Option<GithubError> {
    if !message.contains("OAuth App access restrictions") {
        return None;
    }
    let org = message
        .split('`')
        .nth(1)
        .filter(|org| crate::model::is_valid_path_part(org))
        .map(str::to_string);
    Some(GithubError::OrgRestricted { org })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_english_outside_the_window() {
        let _language = i18n::set_language_for_test("vi");
        let errors = [
            GithubError::NotSignedIn,
            GithubError::OrgRestricted { org: None },
            GithubError::RateLimited {
                reset_at: None,
                retry_after: Some(Duration::from_secs(5)),
            },
            GithubError::Rejected {
                message: "no".to_string(),
            },
        ];
        for error in errors {
            let english = error.to_string();
            let shown = format!("{error:#}");
            assert!(english.is_ascii(), "{english}");
            assert!(!shown.is_ascii(), "{shown}");
        }
    }
}
