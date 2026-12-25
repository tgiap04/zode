//! What a person is asked before a reset is used, and the one place where the
//! word to use it comes from: nothing that sends one can be called without the
//! [`Confirmed`] made here. Copy from Orca's `CodexResetCredits.tsx` and
//! `claude-reset-copy.ts` (MIT).

use std::path::PathBuf;

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Local, Utc};
use futures::channel::oneshot;
use gpui::{App, PromptLevel, SharedString, Window};

use crate::{
    claude_resets::{Kind, Offer, Standing},
    usage_sign_in::SignIn,
};

/// First, so that it is the default button and has the focus.
const CANCEL: &str = "Cancel";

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
    /// [`CANCEL`] and then each reset there is to choose.
    answers: Vec<String>,
}

fn several(count: u32, one: &str) -> String {
    if count == 1 {
        one.to_string()
    } else {
        format!("{one}s")
    }
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Session => "5-hour reset",
            Self::Weekly => "Weekly reset",
            Self::Fable => "Fable reset",
            Self::Full => "Full reset",
        }
    }

    fn inline(self) -> &'static str {
        match self {
            Self::Session => "5-hour reset",
            Self::Weekly => "weekly reset",
            Self::Fable => "Fable reset",
            Self::Full => "full reset",
        }
    }

    fn effect(self) -> &'static str {
        match self {
            Self::Session => "refills its 5-hour limit now",
            Self::Weekly => "refills its weekly limit now",
            Self::Fable => "returns what Fable used to its weekly limit",
            Self::Full => "refills its 5-hour and weekly limit now",
        }
    }
}

/// `2 left · use by Dec 30`
fn left(offer: &Offer) -> String {
    match offer.ends_at {
        _ if offer.left == 0 => "not confirmed yet".to_string(),
        Some(at) => format!(
            "{} left · use by {}",
            offer.left,
            at.with_timezone(&Local).format("%b %-d")
        ),
        None => format!("{} left", offer.left),
    }
}

/// `Uses 1 of 2 resets`, said of the button.
pub(crate) fn uses_one_of(kinds: &Kinds) -> String {
    let (count, name) = match kinds {
        Kinds::Codex(count) => (*count, "reset"),
        Kinds::Claude(offers) => match offers.as_slice() {
            [only] => (only.left, only.kind.inline()),
            offers => (
                offers
                    .iter()
                    .fold(0, |sum: u32, offer| sum.saturating_add(offer.left)),
                "reset",
            ),
        },
    };
    format!("Uses 1 of {count} {}", several(count, name))
}

fn words(offer: &ResetOffer, account: Option<&str>) -> Words {
    let account = account.unwrap_or("the active account");
    let (title, detail, choices) = match &offer.kinds {
        Kinds::Codex(_) => (
            "Reset Codex limit?",
            format!(
                "This uses one Codex rate-limit reset credit for {account} and resets its \
                 current usage limit immediately."
            ),
            vec!["Use reset".to_string()],
        ),
        Kinds::Claude(offers) => {
            let detail =
                match offers.as_slice() {
                    [only] => {
                        let kind = only.kind.inline();
                        let which = if only.left > 1 {
                            format!("one of {} {}", only.left, several(only.left, kind))
                        } else {
                            format!("one {kind}")
                        };
                        format!(
                            "This uses {which} for {account} and {}.",
                            only.kind.effect()
                        )
                    }
                    offers => {
                        let mut lines = vec![format!("Choose the reset to use for {account}.")];
                        lines.extend(offers.iter().map(|offer| {
                            format!("{}: {}", offer.kind.title(), offer.kind.effect())
                        }));
                        lines.join("\n")
                    }
                };
            let choices = match offers.as_slice() {
                [_] => vec!["Use reset".to_string()],
                offers => offers
                    .iter()
                    .map(|offer| format!("{} · {}", offer.kind.title(), left(offer)))
                    .collect(),
            };
            ("Reset Claude limit?", detail, choices)
        }
    };
    Words {
        title,
        detail,
        answers: std::iter::once(CANCEL.to_string()).chain(choices).collect(),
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
    let answers: Vec<&str> = words.answers.iter().map(String::as_str).collect();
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
