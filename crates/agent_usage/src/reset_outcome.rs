//! How a reset that was asked for ended, what is said of it and whether the
//! same one may be asked for again.

/// Ported from the outcomes of Orca's `claude-reset-grant-client.ts` and
/// `codex-reset-credit-client.ts` (MIT), with those of a request never sent.
use i18n::t;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetOutcome {
    /// The limit is lifted.
    Reset,
    /// This very request had lifted it before.
    AlreadyUsed,
    NotLimited,
    Cooldown,
    Ineligible,
    NotNext,
    Expired,
    Unavailable,
    NoCredit,
    /// Refused, with nothing done.
    RateLimited,
    SignInRefused,
    Failed,
    /// It may have been done: nothing that came back says so either way.
    Unconfirmed,
    /// Not sent, as are the ones below: what was offered is no longer.
    StaleOffer,
    /// Another of the account's resets may be used yet.
    AnotherIsOpen,
    AccountChanged,
    /// One was asked for so lately that the numbers may not show it.
    TooSoon,
    /// Another Zode is at it.
    Busy,
    /// The note that keeps a retry from being a second reset cannot be kept.
    NotRecorded,
    SwitchedOff,
}

/// What an outcome proves about the reset it was asked for with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Proves {
    /// The provider looked at the request and said how it stands.
    Settled,
    /// This one sending spent nothing. An earlier one still may have.
    NotSpentNow,
    Nothing,
}

impl ResetOutcome {
    pub(crate) fn proves(self) -> Proves {
        match self {
            Self::Reset
            | Self::AlreadyUsed
            | Self::NotLimited
            | Self::Cooldown
            | Self::Ineligible
            | Self::NotNext
            | Self::Expired
            | Self::Unavailable
            | Self::NoCredit => Proves::Settled,
            Self::RateLimited
            | Self::SignInRefused
            | Self::Failed
            | Self::StaleOffer
            | Self::AnotherIsOpen
            | Self::AccountChanged
            | Self::TooSoon
            | Self::Busy
            | Self::NotRecorded
            | Self::SwitchedOff => Proves::NotSpentNow,
            Self::Unconfirmed => Proves::Nothing,
        }
    }

    pub(crate) fn spent_one(self) -> bool {
        matches!(self, Self::Reset | Self::AlreadyUsed)
    }

    /// Whether the button offers the same reset again.
    pub(crate) fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Unconfirmed | Self::RateLimited | Self::AnotherIsOpen
        )
    }

    /// What is said of it, `None` where the numbers say it.
    pub(crate) fn message(self) -> Option<&'static str> {
        Some(match self {
            Self::Reset => return None,
            Self::AlreadyUsed => t("This reset was already used."),
            Self::NotLimited => t("Nothing was used: the limit is not reached."),
            Self::Cooldown => t("Nothing was used: another reset is not possible yet."),
            Self::Ineligible => t("Nothing was used: this account cannot use a reset."),
            Self::NotNext => t("Nothing was used: another reset has to be used first."),
            Self::Expired => t("Nothing was used: the reset has expired."),
            Self::Unavailable => t("Nothing was used: the reset is not available now."),
            Self::NoCredit => t("Nothing was used: no reset is left."),
            Self::RateLimited => t("The reset was refused for too many requests. Try again later."),
            Self::SignInRefused => t("The reset was refused: this sign-in was not accepted."),
            Self::Failed => t("The reset did not go through. Retry won't use a second one."),
            Self::Unconfirmed => t(
                "The reset could not be confirmed. It may have been used; Retry won't use a \
                 second one.",
            ),
            Self::StaleOffer => t("No reset was used: what the account holds has changed."),
            Self::AnotherIsOpen => {
                t("No reset was used: an earlier one is not confirmed yet. Choose that one again.")
            }
            Self::AccountChanged => t("No reset was used: another account is in use now."),
            Self::TooSoon => {
                t("No reset was used: one was asked for moments ago. Try again in a minute or two.")
            }
            Self::Busy => t("No reset was used: another Zode window is using one."),
            Self::NotRecorded => t(
                "No reset was used: Zode cannot go by agent_usage_resets.json, the note that \
                 keeps a retry from using a second one.",
            ),
            Self::SwitchedOff => t("No reset was used: checking Claude usage is switched off."),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Proves, ResetOutcome as Outcome};

    const ALL: [(Outcome, bool, Proves); 20] = [
        (Outcome::Reset, false, Proves::Settled),
        (Outcome::AlreadyUsed, false, Proves::Settled),
        (Outcome::NotLimited, false, Proves::Settled),
        (Outcome::Cooldown, false, Proves::Settled),
        (Outcome::Ineligible, false, Proves::Settled),
        (Outcome::NotNext, false, Proves::Settled),
        (Outcome::Expired, false, Proves::Settled),
        (Outcome::Unavailable, false, Proves::Settled),
        (Outcome::NoCredit, false, Proves::Settled),
        (Outcome::RateLimited, true, Proves::NotSpentNow),
        (Outcome::SignInRefused, false, Proves::NotSpentNow),
        (Outcome::Failed, true, Proves::NotSpentNow),
        (Outcome::Unconfirmed, true, Proves::Nothing),
        (Outcome::StaleOffer, false, Proves::NotSpentNow),
        (Outcome::AnotherIsOpen, true, Proves::NotSpentNow),
        (Outcome::AccountChanged, false, Proves::NotSpentNow),
        (Outcome::TooSoon, false, Proves::NotSpentNow),
        (Outcome::Busy, false, Proves::NotSpentNow),
        (Outcome::NotRecorded, false, Proves::NotSpentNow),
        (Outcome::SwitchedOff, false, Proves::NotSpentNow),
    ];

    #[test]
    fn each_reset_outcome_has_its_words_and_says_whether_to_retry() {
        let mut said = Vec::new();
        for (outcome, retryable, proves) in ALL {
            assert_eq!(outcome.is_retryable(), retryable, "{outcome:?}");
            assert_eq!(outcome.proves(), proves, "{outcome:?}");
            let message = outcome.message();
            assert_eq!(message.is_none(), outcome == Outcome::Reset, "{outcome:?}");
            said.extend(message);
        }
        let count = said.len();
        said.sort_unstable();
        said.dedup();
        assert_eq!(said.len(), count, "each says something of its own");
    }
}
