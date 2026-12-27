//! What a person is asked before a reset is used, and the one place where the
//! word to use it comes from: nothing that sends one can be called without the
//! [`Confirmed`] made here. Copy from Orca's `CodexResetCredits.tsx` and
//! `claude-reset-copy.ts` (MIT).

use i18n::{t, tr, tr_plural};
use std::path::PathBuf;

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Local, Utc};
use futures::channel::oneshot;
use gpui::{App, PromptButton, PromptLevel, SharedString, Window};

use crate::{
    claude_resets::{Kind, Offer, Standing},
    usage_sign_in::SignIn,
};

/// The resets an account in use could spend now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResetOffer {
    pub(crate) provider: Provider,
    /// Whose resets they are, and where that account signs in, `None` for the
    /// CLI's own sign-in.
    pub(crate) sign_in: SignIn,
    pub(crate) home: Option<PathBuf>,
    /// When they were read.
    pub(crate) read_at: DateTime<Utc>,
    pub(crate) kinds: Kinds,
    /// What is spent of Claude's, and every grant held, offered or not.
    pub(crate) standing: Standing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kinds {
    /// How many credits there are.
    Codex(u32),
    /// Never empty.
    Claude(Vec<Offer>),
}

/// A person's word to use one reset.
#[derive(Debug)]
pub(crate) struct Confirmed {
    offer: ResetOffer,
    grant: Option<String>,
}

impl Confirmed {
    pub(crate) fn offer(&self) -> &ResetOffer {
        &self.offer
    }

    /// What was chosen of Claude's.
    pub(crate) fn chosen(&self) -> Option<&Offer> {
        match &self.offer.kinds {
            Kinds::Claude(offers) => offers
                .iter()
                .find(|offer| Some(&offer.grant) == self.grant.as_ref()),
            Kinds::Codex(_) => None,
        }
    }
}

struct Words {
    title: &'static str,
    detail: String,
    /// Cancel and then each reset there is to choose. Cancel is first, so that it is
    /// the default button and has the focus.
    answers: Vec<String>,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Session => t("5-hour reset"),
            Self::Weekly => t("Weekly reset"),
            Self::Fable => t("Fable reset"),
            Self::Full => t("Full reset"),
        }
    }

    fn effect(self) -> &'static str {
        match self {
            Self::Session => t("refills its 5-hour limit now"),
            Self::Weekly => t("refills its weekly limit now"),
            Self::Fable => t("returns what Fable used to its weekly limit"),
            Self::Full => t("refills its 5-hour and weekly limit now"),
        }
    }

    /// What the question says of using the only reset there is a choice of.
    fn question(self, left: u32, account: &str) -> String {
        // One that is not confirmed yet counts as none left.
        let left = left.max(1);
        match self {
            Self::Session => tr_plural!(
                left,
                "This uses one 5-hour reset for {account} and refills its 5-hour limit now.",
                "This uses one of {count} 5-hour resets for {account} and refills its 5-hour limit now.",
                account
            ),
            Self::Weekly => tr_plural!(
                left,
                "This uses one weekly reset for {account} and refills its weekly limit now.",
                "This uses one of {count} weekly resets for {account} and refills its weekly limit now.",
                account
            ),
            Self::Fable => tr_plural!(
                left,
                "This uses one Fable reset for {account} and returns what Fable used to its weekly limit.",
                "This uses one of {count} Fable resets for {account} and returns what Fable used to its weekly limit.",
                account
            ),
            Self::Full => tr_plural!(
                left,
                "This uses one full reset for {account} and refills its 5-hour and weekly limit now.",
                "This uses one of {count} full resets for {account} and refills its 5-hour and weekly limit now.",
                account
            ),
        }
    }

    fn uses_one_of(self, left: u32) -> String {
        match self {
            Self::Session => tr_plural!(
                left,
                "Uses 1 of {count} 5-hour reset",
                "Uses 1 of {count} 5-hour resets"
            ),
            Self::Weekly => tr_plural!(
                left,
                "Uses 1 of {count} weekly reset",
                "Uses 1 of {count} weekly resets"
            ),
            Self::Fable => tr_plural!(
                left,
                "Uses 1 of {count} Fable reset",
                "Uses 1 of {count} Fable resets"
            ),
            Self::Full => tr_plural!(
                left,
                "Uses 1 of {count} full reset",
                "Uses 1 of {count} full resets"
            ),
        }
    }
}

/// `2 left · use by Dec 30`
fn left(offer: &Offer) -> String {
    match offer.ends_at {
        _ if offer.left == 0 => t("not confirmed yet").to_string(),
        Some(at) => tr!(
            "{count} left · use by {date}",
            count = offer.left,
            date = at.with_timezone(&Local).format("%b %-d")
        ),
        None => tr!("{count} left", count = offer.left),
    }
}

/// `Uses 1 of 2 resets`, said of the button.
pub(crate) fn uses_one_of(kinds: &Kinds) -> String {
    let count = match kinds {
        Kinds::Codex(count) => *count,
        Kinds::Claude(offers) => match offers.as_slice() {
            [only] => return only.kind.uses_one_of(only.left),
            offers => offers
                .iter()
                .fold(0, |sum: u32, offer| sum.saturating_add(offer.left)),
        },
    };
    tr_plural!(count, "Uses 1 of {count} reset", "Uses 1 of {count} resets")
}

fn words(offer: &ResetOffer, account: Option<&str>) -> Words {
    let account = account.unwrap_or_else(|| t("the active account"));
    let (title, detail, choices) = match &offer.kinds {
        Kinds::Codex(_) => (
            t("Reset Codex limit?"),
            tr!(
                "This uses one Codex rate-limit reset credit for {account} and resets its \
                 current usage limit immediately.",
                account
            ),
            vec![t("Use reset").to_string()],
        ),
        Kinds::Claude(offers) => {
            let detail = match offers.as_slice() {
                [only] => only.kind.question(only.left, account),
                offers => {
                    let mut lines = vec![tr!("Choose the reset to use for {account}.", account)];
                    lines.extend(
                        offers.iter().map(|offer| {
                            format!("{}: {}", offer.kind.title(), offer.kind.effect())
                        }),
                    );
                    lines.join("\n")
                }
            };
            let choices = match offers.as_slice() {
                [_] => vec![t("Use reset").to_string()],
                offers => offers
                    .iter()
                    .map(|offer| format!("{} · {}", offer.kind.title(), left(offer)))
                    .collect(),
            };
            (t("Reset Claude limit?"), detail, choices)
        }
    };
    Words {
        title,
        detail,
        answers: std::iter::once(t("Cancel").to_string())
            .chain(choices)
            .collect(),
    }
}

/// What the answer at `index` confirms: nothing for the first and for one that
/// is not there.
fn confirmed(offer: ResetOffer, index: usize) -> Option<Confirmed> {
    let choice = index.checked_sub(1)?;
    let grant = match &offer.kinds {
        Kinds::Codex(_) if choice == 0 => None,
        Kinds::Codex(_) => return None,
        Kinds::Claude(offers) => Some(offers.get(choice)?.grant.clone()),
    };
    Some(Confirmed { offer, grant })
}

/// Asks about `offer` in `window`. A window closed over it is a no.
pub(crate) fn ask(
    offer: ResetOffer,
    account: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<Confirmed>> + use<> {
    let words = words(&offer, account.as_ref().map(SharedString::as_str));
    let answers = words
        .answers
        .into_iter()
        .enumerate()
        .map(|(index, answer)| match index {
            0 => PromptButton::cancel(answer),
            _ => PromptButton::new(answer),
        })
        .collect::<Vec<_>>();
    let answer: oneshot::Receiver<usize> = window.prompt(
        PromptLevel::Warning,
        words.title,
        Some(&words.detail),
        &answers,
        cx,
    );
    async move { confirmed(offer, answer.await.ok()?) }
}

/// The word of a person who chose the reset at `choice`, for the tests of what
/// comes after.
#[cfg(test)]
pub(crate) fn said_yes(offer: ResetOffer, choice: usize) -> Confirmed {
    confirmed(offer, choice + 1).expect("a choice there is")
}

#[cfg(test)]
#[path = "usage_reset_prompt_tests.rs"]
mod tests;
