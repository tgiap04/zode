//! Claude's reset grants: what the account holds, when it is worth asking, and
//! which of them would lift the limit that is spent. Ported from Orca's
//! `claude-reset-grants.ts` and `claude-usage-holds.ts` (MIT).

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Reading, UsageWindow, WindowKind, usage_resets::ResetCredits, usage_resets::Resets};

const MAX_GRANTS: usize = 64;
const MAX_LIMITS: usize = 32;
/// From this use on the grants are asked for, so that they are known once the
/// limit is reached.
const WORTH_ASKING_FROM: u8 = 90;
/// Two reads may state one reset a little apart.
const SAME_RESET: TimeDelta = TimeDelta::minutes(1);

/// A limit of an account, by the server's name for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    FiveHour,
    SevenDay,
    /// The Fable week.
    Overage,
    Opus,
    Sonnet,
    Cowork,
    Omelette,
    OauthApps,
}

impl Limit {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "five_hour" => Self::FiveHour,
            "seven_day" => Self::SevenDay,
            "seven_day_overage_included" => Self::Overage,
            "seven_day_opus" => Self::Opus,
            "seven_day_sonnet" => Self::Sonnet,
            "seven_day_cowork" => Self::Cowork,
            "seven_day_omelette" => Self::Omelette,
            "seven_day_oauth_apps" => Self::OauthApps,
            _ => return None,
        })
    }

    /// The window that shows it, for the three that have one.
    fn window(self, windows: &[UsageWindow]) -> Option<&UsageWindow> {
        windows.iter().find(|window| match self {
            Self::FiveHour => window.kind == WindowKind::Session && window.label.is_none(),
            Self::SevenDay => window.kind == WindowKind::Weekly && window.label.is_none(),
            Self::Overage => {
                window.kind == WindowKind::Weekly
                    && window
                        .label
                        .as_ref()
                        .is_some_and(|label| label.trim().eq_ignore_ascii_case("fable"))
            }
            _ => false,
        })
    }

    const SHOWN: [Self; 3] = [Self::FiveHour, Self::SevenDay, Self::Overage];
}

/// What a grant gives back. In the order they are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Session,
    Weekly,
    Fable,
    Full,
}

impl Kind {
    /// Whether a reset of this kind is for some of what is `spent`, told without
    /// its grant. Empty where the server does not say what is.
    fn is_for(self, spent: &[Limit]) -> bool {
        match self {
            _ if spent.is_empty() => true,
            Self::Session => spent.contains(&Limit::FiveHour),
            Self::Weekly | Self::Fable => spent.iter().any(|limit| *limit != Limit::FiveHour),
            Self::Full => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    id: String,
    kind: Kind,
    left: u32,
    ends_at: Option<DateTime<Utc>>,
    clears: Vec<Limit>,
}

/// The grants an account holds, and what the server says is spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeResets {
    grants: Vec<Grant>,
    /// Held, and not to be used now.
    waiting: Vec<Grant>,
    exhausted: Vec<Limit>,
    at_limit: bool,
    next: Option<String>,
}

/// One kind of reset that would lift a limit that is spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) kind: Kind,
    pub(crate) grant: String,
    /// 0 where the only one is a reset not heard of whose grant is gone.
    pub(crate) left: u32,
    pub(crate) ends_at: Option<DateTime<Utc>>,
    /// Every limit it would lift is a window at 100 %, so that the windows alone
    /// tell when it is lifted.
    pub(crate) shown_full: bool,
}

/// The grant a reset that was not heard of was asked for with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenGrant {
    pub(crate) id: String,
    pub(crate) kind: Option<Kind>,
}

/// What is spent when a reset is offered, and every grant the account holds,
/// those that cannot be used now among them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Standing {
    spent: Vec<Limit>,
    held: Vec<Grant>,
}

impl Standing {
    pub(crate) fn lists(&self, grant: &str) -> bool {
        self.held.iter().any(|held| held.id == grant)
    }

    /// Whether the limit a reset with `grant` was asked for may stand yet.
    pub(crate) fn may_need(&self, grant: &str, kind: Option<Kind>) -> bool {
        match self.held.iter().find(|held| held.id == grant) {
            Some(held) => held.lifts_some(&self.spent),
            None => kind.is_none_or(|kind| kind.is_for(&self.spent)),
        }
    }
}

impl Grant {
    fn lifts(&self, limit: Limit) -> bool {
        self.clears.contains(&limit) || (limit == Limit::SevenDay && self.kind == Kind::Fable)
    }

    /// Whether it would free some of what is `spent`, empty where the server
    /// does not say what is.
    fn frees(&self, spent: &[Limit], now: DateTime<Utc>) -> bool {
        self.ends_at.is_none_or(|at| at > now) && self.lifts_some(spent)
    }

    fn lifts_some(&self, spent: &[Limit]) -> bool {
        spent.is_empty() || spent.iter().any(|limit| self.lifts(*limit))
    }

    fn lifts_only_full(&self, spent: &[Limit], windows: &[UsageWindow]) -> bool {
        let mut lifted = spent.iter().filter(|limit| self.lifts(**limit)).peekable();
        lifted.peek().is_some()
            && lifted.all(|limit| {
                limit
                    .window(windows)
                    .is_some_and(|window| window.percent >= 100)
            })
    }
}

/// Whether `id` is one that may go into a request.
pub(crate) fn is_grant_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn limits(raw: Option<&Value>) -> Vec<Limit> {
    let mut found = Vec::new();
    for limit in raw
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_LIMITS)
        .filter_map(|name| Limit::named(name.as_str()?))
    {
        if !found.contains(&limit) {
            found.push(limit);
        }
    }
    found
}

/// A grant the account holds, and whether it can be used now.
fn grant(raw: &Value, now: DateTime<Utc>) -> Option<(Grant, bool)> {
    let is = |name: &str| raw.get(name).and_then(Value::as_bool) == Some(true);
    let id = raw.get("id")?.as_str().filter(|id| is_grant_id(id))?;
    let left = raw.get("resets_left")?.as_f64()?;
    if left.fract() != 0.0 || left <= 0.0 {
        return None;
    }
    let ends_at = raw
        .get("ends_at")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    if ends_at.is_some_and(|at| at <= now) {
        return None;
    }
    let clears = limits(raw.get("clears"));
    let session = clears.contains(&Limit::FiveHour);
    let others = clears.iter().any(|limit| *limit != Limit::FiveHour);
    let kind = match raw.get("type").and_then(Value::as_str) {
        _ if is("gives_back_weekly") => Kind::Fable,
        Some("session") => Kind::Session,
        Some("weekly") => Kind::Weekly,
        Some("full") => Kind::Full,
        _ if session && !others => Kind::Session,
        _ if others && !session => Kind::Weekly,
        _ => Kind::Full,
    };
    let grant = Grant {
        id: id.to_string(),
        kind,
        left: left.min(f64::from(u32::MAX)) as u32,
        ends_at,
        clears,
    };
    Some((grant, is("usable_now") && !is("paused")))
}

/// The grants in a reply's `cedar_ember`, `None` where it tells of none.
pub(crate) fn parse(reply: &Value, now: DateTime<Utc>) -> Option<ClaudeResets> {
    let block = reply.get("cedar_ember")?;
    if block.get("eligible").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let (usable, waiting): (Vec<_>, Vec<_>) = block
        .get("grants")?
        .as_array()?
        .iter()
        .take(MAX_GRANTS)
        .filter_map(|raw| grant(raw, now))
        .partition(|(_, usable)| *usable);
    let only_grants =
        |held: Vec<(Grant, bool)>| held.into_iter().map(|(grant, _)| grant).collect::<Vec<_>>();
    let (grants, waiting) = (only_grants(usable), only_grants(waiting));
    if grants.is_empty() && waiting.is_empty() {
        return None;
    }
    let next = block
        .get("next_grant_id")
        .and_then(Value::as_str)
        .filter(|next| grants.iter().any(|grant| grant.id == *next))
        .map(str::to_string);
    Some(ClaudeResets {
        exhausted: limits(block.get("exhausted")),
        at_limit: block.get("at_limit").and_then(Value::as_bool) == Some(true),
        grants,
        waiting,
        next,
    })
}

/// Whether `reply` says that the account has no reset left, which is more than
/// saying nothing of them: an entry that makes no sense may be one, and an
/// account that is not eligible now, as after a reset, may still hold some.
pub(crate) fn says_none_is_held(reply: &Value, now: DateTime<Utc>) -> bool {
    let is_readable = |raw: &Value| {
        raw.get("id")
            .and_then(Value::as_str)
            .is_some_and(is_grant_id)
            && raw
                .get("resets_left")
                .and_then(Value::as_f64)
                .is_some_and(|left| left.fract() == 0.0)
    };
    reply
        .get("cedar_ember")
        .filter(|block| block.get("eligible").and_then(Value::as_bool) == Some(true))
        .and_then(|block| block.get("grants"))
        .and_then(Value::as_array)
        .is_some_and(|grants| {
            grants
                .iter()
                .all(|raw| is_readable(raw) && grant(raw, now).is_none())
        })
}

fn is_live(window: &UsageWindow, now: DateTime<Utc>) -> bool {
    window.resets_at.is_none_or(|at| at > now)
}

impl ClaudeResets {
    /// Of an account that was asked and has none left. What the server may say
    /// beside that is no longer a limit a reset could be for.
    pub(crate) fn none_held() -> Self {
        Self {
            grants: Vec::new(),
            waiting: Vec::new(),
            exhausted: Vec::new(),
            at_limit: false,
            next: None,
        }
    }

    pub(crate) fn left(&self) -> ResetCredits {
        ResetCredits {
            count: self
                .grants
                .iter()
                .fold(0, |sum: u32, grant| sum.saturating_add(grant.left)),
            next_expires_at: self.grants.iter().filter_map(|grant| grant.ends_at).min(),
        }
    }

    /// The limits that are spent: those the server names, but for one whose
    /// window has clearly begun again, and those the windows show.
    fn spent(&self, windows: &[UsageWindow], now: DateTime<Utc>) -> Vec<Limit> {
        let mut spent = self.exhausted.clone();
        spent.retain(|limit| {
            limit
                .window(windows)
                .is_none_or(|window| window.percent > 0 && is_live(window, now))
        });
        for limit in Limit::SHOWN {
            let full = limit
                .window(windows)
                .is_some_and(|window| window.percent >= 100 && is_live(window, now));
            if full && !spent.contains(&limit) {
                spent.push(limit);
            }
        }
        spent
    }

    /// The limits that stand, and `None` where none does. Empty where the
    /// server says that one does and not which.
    fn standing(&self, windows: &[UsageWindow], now: DateTime<Utc>) -> Option<Vec<Limit>> {
        let spent = self.spent(windows, now);
        let only_says_so = self.at_limit && self.exhausted.is_empty();
        (!spent.is_empty() || only_says_so).then_some(spent)
    }

    /// Whether a limit stands, by `windows` or by the server's own list.
    pub(crate) fn is_limited(&self, windows: &[UsageWindow], now: DateTime<Utc>) -> bool {
        self.standing(windows, now).is_some()
    }

    fn held(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter().chain(&self.waiting)
    }

    pub(crate) fn standing_for(&self, windows: &[UsageWindow], now: DateTime<Utc>) -> Standing {
        Standing {
            spent: self.spent(windows, now),
            held: self.held().cloned().collect(),
        }
    }

    /// The kinds of reset that would lift what is spent, best first. `open` is
    /// the grant of a reset that was not heard of, which goes before any other
    /// of its kind, and is offered where the account holds it no longer: only
    /// asking again tells whether it was used.
    pub(crate) fn offers(
        &self,
        windows: &[UsageWindow],
        open: Option<&OpenGrant>,
        now: DateTime<Utc>,
    ) -> Vec<Offer> {
        let Some(spent) = self.standing(windows, now) else {
            return Vec::new();
        };
        let hit = spent
            .first()
            .or_else(|| self.grants.first()?.clears.first())
            .copied()
            .unwrap_or(Limit::SevenDay);
        let is_open = |grant: &Grant| open.is_some_and(|open| open.id == grant.id);
        let gone = open.and_then(|open| {
            let kind = open.kind.filter(|kind| kind.is_for(&spent))?;
            (!self.held().any(is_open)).then(|| Grant {
                id: open.id.clone(),
                kind,
                left: 0,
                ends_at: None,
                clears: Vec::new(),
            })
        });
        let rank = |grant: &Grant| {
            if is_open(grant) {
                2
            } else {
                u8::from(self.next.as_ref() == Some(&grant.id))
            }
        };
        let mut offers: Vec<(Offer, u8)> = Vec::new();
        let to_offer = self
            .grants
            .iter()
            .chain(self.waiting.iter().filter(|grant| is_open(grant)))
            .filter(|grant| {
                grant.frees(&spent, now) || (is_open(grant) && grant.lifts_some(&spent))
            })
            .chain(&gone);
        for grant in to_offer {
            let rank = rank(grant);
            let mut offer = Offer {
                kind: grant.kind,
                grant: grant.id.clone(),
                left: grant.left,
                ends_at: grant.ends_at,
                shown_full: grant.lifts_only_full(&spent, windows),
            };
            match offers.iter_mut().find(|(held, _)| held.kind == grant.kind) {
                Some((held, held_rank)) => {
                    let left = held.left.saturating_add(grant.left);
                    if rank > *held_rank {
                        offer.left = left;
                        *held = offer;
                        *held_rank = rank;
                    } else {
                        held.left = left;
                    }
                }
                None => offers.push((offer, rank)),
            }
        }
        // At a weekly limit a Fable reset frees only what Fable spent.
        offers.sort_by_key(|(offer, _)| match (hit, offer.kind) {
            (Limit::FiveHour, Kind::Session)
            | (Limit::SevenDay, Kind::Weekly)
            | (Limit::Overage, Kind::Fable) => (0, offer.kind),
            (Limit::SevenDay, Kind::Fable) => (2, offer.kind),
            (_, kind) => (1, kind),
        });
        offers.into_iter().map(|(offer, _)| offer).collect()
    }
}

/// Whether `now`'s window is the one `before` was, no less used than then.
fn has_not_moved(
    window: Option<&UsageWindow>,
    before: Option<&UsageWindow>,
    unused_too: bool,
    now: DateTime<Utc>,
) -> bool {
    let (Some(window), Some(before)) = (window, before) else {
        return false;
    };
    let (Some(resets_at), Some(reset_before)) = (window.resets_at, before.resets_at) else {
        return false;
    };
    resets_at > now
        && reset_before > now
        && (resets_at - reset_before).abs() <= SAME_RESET
        && window.percent >= before.percent
        && (window.percent > 0 || (unused_too && before.percent == 0))
}

/// Whether the grants are worth a request beside `windows`, just read:
/// `explicit` where a person asked, else near a limit, or where what `before`
/// said was spent has not moved since. `before` is the same account's.
pub(crate) fn worth_asking(
    windows: &[UsageWindow],
    before: Option<&Reading>,
    explicit: bool,
    now: DateTime<Utc>,
) -> bool {
    let near_a_limit = Limit::SHOWN
        .iter()
        .filter_map(|limit| limit.window(windows))
        .any(|window| window.percent >= WORTH_ASKING_FROM && is_live(window, now));
    if explicit || near_a_limit {
        return true;
    }
    let Some(before) = before else {
        return false;
    };
    let Some(Resets::Claude(resets)) = &before.resets else {
        return false;
    };
    let pair = |limit: &Limit| (limit.window(windows), limit.window(&before.windows));
    if resets.grants.is_empty() {
        return false;
    }
    if !resets.exhausted.is_empty() {
        return resets.exhausted.iter().any(|limit| {
            let (window, before) = pair(limit);
            has_not_moved(window, before, false, now)
        });
    }
    resets.at_limit
        && Limit::SHOWN.iter().any(|limit| {
            let (window, before) = pair(limit);
            has_not_moved(window, before, false, now)
        })
        && Limit::SHOWN.iter().all(|limit| match pair(limit) {
            (_, None) => true,
            (None, Some(before)) => before.resets_at.is_some_and(|at| at > now),
            (window, before) => has_not_moved(window, before, true, now),
        })
}

#[cfg(test)]
#[path = "claude_resets_tests.rs"]
pub(crate) mod tests;
