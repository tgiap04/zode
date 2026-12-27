use i18n::{Message, mark, tr_message, tr_plural};
use std::time::Duration;

/// Which service an error came from, as the user knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Jira,
    Linear,
    GitLab,
    Bitbucket,
    AzureDevOps,
    Gitea,
}

impl std::fmt::Display for Service {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Jira => "Jira",
            Self::Linear => "Linear",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::AzureDevOps => "Azure DevOps",
            Self::Gitea => "Gitea",
        })
    }
}

/// Every message here is meant to be shown to the user as is. None of them
/// carries a secret: whatever a server or the system said is scrubbed of it
/// first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackerError {
    SecretRejected {
        service: Service,
    },
    Forbidden {
        service: Service,
        message: String,
    },
    NotFound {
        service: Service,
    },
    Rejected {
        service: Service,
        message: String,
    },
    RateLimited {
        service: Service,
        retry_after: Option<Duration>,
    },
    Network {
        service: Service,
        message: String,
    },
    /// A write whose answer never arrived whole: it may have been applied, so
    /// sending it again can duplicate it.
    OutcomeUnknown {
        service: Service,
        message: String,
    },
    UnexpectedResponse {
        service: Service,
        message: String,
    },
    Redirected {
        location: String,
    },
    OtherOrigin {
        saved_for: String,
        configured: String,
    },
    NoSecret,
    Keychain {
        message: String,
    },
    InvalidInput {
        message: String,
    },
}

/// `{}` is English, for logs and a paired phone. `{:#}` is in the language of the
/// interface, as in [`Message`].
impl std::fmt::Display for TrackerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(formatter)
    }
}

impl std::error::Error for TrackerError {}

impl TrackerError {
    /// In both languages, for a value that outlives this error.
    pub fn message(&self) -> Message {
        match self {
            Self::SecretRejected { service } => tr_message!(
                "{service} no longer accepts this secret. Disconnect and connect again with a new one.",
                service
            ),
            Self::Forbidden { service, message } => {
                tr_message!("{service} refused the request: {message}", service, message)
            }
            Self::NotFound { service } => tr_message!(
                "{service} could not find this, or your account cannot see it.",
                service
            ),
            Self::Rejected { service, message } => tr_message!(
                "{service} rejected the request: {message}",
                service,
                message
            ),
            Self::RateLimited {
                service,
                retry_after,
            } => rate_limited(*service, *retry_after),
            Self::Network { service, message } => {
                tr_message!("Could not reach {service}: {message}", service, message)
            }
            Self::OutcomeUnknown { service, message } => tr_message!(
                "{service} may already have applied this change ({message}). Reload and check before trying again.",
                service,
                message
            ),
            Self::UnexpectedResponse { service, message } => tr_message!(
                "{service} sent an answer Zode could not read: {message}",
                service,
                message
            ),
            Self::Redirected { location } => tr_message!(
                "The server answered with a redirect to {location}, which Zode does not follow. Check the site address.",
                location
            ),
            Self::OtherOrigin {
                saved_for,
                configured,
            } => tr_message!(
                "The saved secret belongs to {saved_for}, not to {configured}. Disconnect and connect again.",
                saved_for,
                configured
            ),
            Self::NoSecret => {
                mark("No secret is saved for this connection. Disconnect and connect again.").into()
            }
            Self::Keychain { message } => {
                tr_message!("Could not use the system keychain: {message}", message)
            }
            Self::InvalidInput { message } => message.as_str().into(),
        }
    }

    /// For a write that failed: `false` only when it is certain nothing was
    /// changed.
    pub fn may_have_been_applied(&self) -> bool {
        matches!(
            self,
            Self::OutcomeUnknown { .. } | Self::UnexpectedResponse { .. }
        )
    }
}

pub type TrackerResult<T> = Result<T, TrackerError>;

fn rate_limited(service: Service, retry_after: Option<Duration>) -> Message {
    let Some(wait) = retry_after else {
        return tr_message!(
            "{service}'s rate limit was reached. Try again later.",
            service
        );
    };
    let seconds = wait.as_secs().max(1);
    if seconds >= 120 {
        return tr_message!(
            "{service}'s rate limit was reached. Try again in {minutes} minutes.",
            service,
            minutes = seconds.div_ceil(60)
        );
    }
    let unit = if seconds == 1 { "second" } else { "seconds" };
    let english = format!("{service}'s rate limit was reached. Try again in {seconds} {unit}.");
    let shown = tr_plural!(
        seconds,
        "{service}'s rate limit was reached. Try again in {count} second.",
        "{service}'s rate limit was reached. Try again in {count} seconds.",
        service
    );
    Message::new(english, shown)
}

/// Longest server message passed on to the user.
const MAX_MESSAGE_CHARACTERS: usize = 300;

/// A message trimmed and cut short, so a huge body cannot flood the tab.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_english_outside_the_window() {
        let _language = i18n::set_language_for_test("vi");
        let errors = [
            TrackerError::NoSecret,
            TrackerError::RateLimited {
                service: Service::Jira,
                retry_after: Some(Duration::from_secs(5)),
            },
            TrackerError::NotFound {
                service: Service::Linear,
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
