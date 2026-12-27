//! What kind of failure each of Codex's answers is. The app-server says most
//! of it in words, so the words are what there is to go by.

use crate::{Failure, FailureKind, UNAVAILABLE_FOR_CONNECTION, codex::Unavailable};
use i18n::mark;

/// What the app-server says when the sign-in has to be made again, as Orca's
/// list has it.
const SIGN_IN_AGAIN: &[&str] = &[
    "access token could not be refreshed",
    "authentication session could not be refreshed",
    "refresh token has expired",
    "refresh token was already used",
    "refresh token was revoked",
    "you have since logged out or signed in to another account",
    "please sign in again",
    "please log out and sign in again",
    "please reauthenticate",
    "not logged in",
    "sign in with chatgpt",
    "token data is not available",
    "auth is missing",
    "auth tokens are missing",
    "auth does not expose",
    "chatgpt authentication required",
];

/// What the usage endpoint's refusals say of a token, which the file may
/// still be able to better.
const REFUSED_TOKEN: &[&str] = &[
    "token_revoked",
    "token_expired",
    "token_invalidated",
    "invalidated oauth token",
];

/// The app-server's words for a login by API key or Bedrock, which has no plan
/// quota.
const NOT_A_CHATGPT_LOGIN: &str = "chatgpt authentication required to read rate limits";

impl Unavailable {
    pub(crate) fn failure(self) -> Failure {
        match self {
            Self::NotInstalled => {
                Failure::new(FailureKind::CliUnavailable, mark("Codex CLI not found."))
                    .unavailable()
            }
            Self::HostUnavailable => Failure::new(FailureKind::Network, UNAVAILABLE_FOR_CONNECTION),
            Self::Unreadable(reason) => Failure::new(FailureKind::Parse, reason),
            Self::NotSignedIn => {
                Failure::new(FailureKind::MissingCredentials, mark("Codex not signed in"))
            }
            Self::Answered(failure) => failure,
            Self::Failed(reason) => {
                let words = reason.to_lowercase();
                if words.contains(NOT_A_CHATGPT_LOGIN) {
                    return Failure::new(FailureKind::UsageUnavailable, reason)
                        .billed_by_api_key()
                        .unavailable();
                }
                Failure::new(kind_of(&words), reason)
            }
        }
    }
}

impl Unavailable {
    /// The app-server's own words, in lower case.
    fn words(&self) -> Option<String> {
        match self {
            Self::Failed(reason) => Some(reason.to_lowercase()),
            _ => None,
        }
    }

    pub(crate) fn asks_to_sign_in(&self) -> bool {
        self.words()
            .is_some_and(|words| says_one_of(&words, SIGN_IN_AGAIN))
    }

    pub(crate) fn is_refused_as_a_key_login(&self) -> bool {
        self.words()
            .is_some_and(|words| words.contains(NOT_A_CHATGPT_LOGIN))
    }

    /// Whether the app-server's own request for the usage was refused.
    pub(crate) fn was_answered_401(&self) -> bool {
        self.words()
            .is_some_and(|words| upstream_status(&words) == Some(401))
    }
}

fn says_one_of(words: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| words.contains(phrase))
}

fn kind_of(words: &str) -> FailureKind {
    if says_one_of(words, SIGN_IN_AGAIN) || says_one_of(words, REFUSED_TOKEN) {
        return FailureKind::StaleToken;
    }
    // How the app-server's HTTP library words a request that never arrived.
    if words.contains("error sending request") || words.contains("request or response body error") {
        return FailureKind::Network;
    }
    match upstream_status(words) {
        Some(401) => FailureKind::StaleToken,
        Some(429) => FailureKind::RateLimited,
        Some(500..) => FailureKind::Server,
        _ => FailureKind::Unknown,
    }
}

/// The status in `failed to fetch codex rate limits: GET <url> failed: 503`.
fn upstream_status(words: &str) -> Option<u16> {
    let (_, request) = words.split_once("failed to fetch codex rate limits: get ")?;
    let (_, answer) = request.split_once(" failed: ")?;
    answer.get(..3)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, UsageWindow};

    #[test]
    fn a_missing_cli_and_an_api_key_login_are_settled() {
        assert!(outcome(Unavailable::NotInstalled).is_unavailable());
        let by_key = format!("error: {NOT_A_CHATGPT_LOGIN}");
        assert!(outcome(Unavailable::Failed(by_key.into())).is_unavailable());
        assert!(!outcome(Unavailable::HostUnavailable).is_unavailable());
        assert!(!outcome(Unavailable::Failed("it broke".into())).is_unavailable());
    }

    fn outcome(unavailable: Unavailable) -> Outcome {
        Outcome::from(Err::<Vec<UsageWindow>, _>(unavailable))
    }

    fn refused(message: &str) -> Outcome {
        outcome(Unavailable::Failed(
            format!("codex refused the request: {message}").into(),
        ))
    }

    #[test]
    fn a_missing_cli_clears_and_an_unreadable_reply_keeps() {
        assert_eq!(
            outcome(Unavailable::NotInstalled).cleared(),
            Some(FailureKind::CliUnavailable)
        );
        assert_eq!(
            outcome(Unavailable::Unreadable("x".into())).kept(),
            Some(FailureKind::Parse)
        );
        assert_eq!(
            outcome(Unavailable::HostUnavailable).kept(),
            Some(FailureKind::Network)
        );
    }

    #[test]
    fn a_refused_sign_in_clears_as_signed_out() {
        for message in [
            "Your access token could not be refreshed",
            "your refresh token was already used",
            "Please log out and sign in again",
            "Not logged in",
            "token_expired",
            "failed to fetch codex rate limits: GET https://x/backend-api/wham/usage failed: 401",
        ] {
            assert_eq!(
                refused(message).cleared(),
                Some(FailureKind::StaleToken),
                "{message}"
            );
        }
    }

    #[test]
    fn a_login_that_is_not_chatgpt_has_no_usage_to_read() {
        let outcome = refused("chatgpt authentication required to read rate limits");
        let Outcome::Clear(failure) = outcome else {
            panic!("expected a clear, got {outcome:?}");
        };
        assert_eq!(failure.kind, FailureKind::UsageUnavailable);
        assert!(failure.api_key_billing);
    }

    #[test]
    fn an_upstream_status_or_a_transport_error_names_its_kind() {
        let upstream = |status: u16| {
            refused(&format!(
                "failed to fetch codex rate limits: GET https://x/usage failed: {status} no"
            ))
            .kept()
        };
        assert_eq!(upstream(429), Some(FailureKind::RateLimited));
        assert_eq!(upstream(503), Some(FailureKind::Server));
        assert_eq!(upstream(418), Some(FailureKind::Unknown));
        assert_eq!(
            refused("error sending request for url (https://x)").kept(),
            Some(FailureKind::Network)
        );
    }

    #[test]
    fn anything_else_keeps_and_carries_codex_s_words() {
        let Outcome::Keep(failure) = refused("Not initialized") else {
            panic!("an unnamed refusal keeps the numbers");
        };
        assert_eq!(failure.kind, FailureKind::Unknown);
        assert_eq!(
            failure.message.as_str(),
            "codex refused the request: Not initialized"
        );
    }
}
