//! The resets an account holds: what lifts a spent limit before its time, as
//! Claude's reset grants and Codex's reset credits do, and what is said of them.

use chrono::{DateTime, Utc};

use crate::{claude_resets::ClaudeResets, usage_countdown::countdown};

/// What a read said an account holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resets {
    Claude(ClaudeResets),
    Codex(ResetCredits),
}

/// How many resets there are, and when the first of them lapses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetCredits {
    pub count: u32,
    pub next_expires_at: Option<DateTime<Utc>>,
}

impl ResetCredits {
    /// Whether nothing is left to ask about them.
    pub(crate) fn is_complete(&self) -> bool {
        self.count == 0 || self.next_expires_at.is_some()
    }
}

impl Resets {
    /// `None` where none is left.
    pub(crate) fn left(&self) -> Option<ResetCredits> {
        let left = match self {
            Self::Claude(resets) => resets.left(),
            Self::Codex(credits) => *credits,
        };
        (left.count > 0).then_some(left)
    }
}

/// `2 resets available`, and `Next expires in 3d 2h` where that is known.
pub(crate) fn lines(left: ResetCredits, now: DateTime<Utc>) -> (String, Option<String>) {
    let several = left.count > 1;
    let available = format!(
        "{} {} available",
        left.count,
        if several { "resets" } else { "reset" }
    );
    let expiry = left.next_expires_at.map(|at| {
        let expires = if several { "Next expires" } else { "Expires" };
        if at > now {
            format!("{expires} in {}", countdown(at - now))
        } else {
            format!("{expires} now")
        }
    });
    (available, expiry)
}

#[cfg(test)]
#[path = "usage_resets_tests.rs"]
mod tests;
