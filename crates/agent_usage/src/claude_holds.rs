//! What keeps a request for Claude's usage from going out: the wait after a
//! rate limit, a token the endpoint refused, an answer only seconds old, and
//! the user's switch. Held for the whole app, since every request goes out
//! under the same few tokens whoever asks.

use i18n::mark;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use futures::channel::oneshot;

use crate::{
    Failure, FailureKind, Reading,
    claude::{TokenFingerprint, Unavailable},
    usage_schedule::Wait,
};

/// Said in place of numbers while the user has the requests switched off.
pub(crate) const POLLING_OFF: &str = mark("Usage appears when a Claude session runs.");

/// The waits after one, two, three and more rate limits in a row.
const RATE_LIMIT_FLOORS: [Duration; 4] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];
const MAX_HOLD: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_SPREAD: Duration = Duration::from_secs(2 * 60);
/// An answer this young is given again rather than asked for again.
const REUSE_AGE: TimeDelta = TimeDelta::seconds(10);
const MAX_REFUSED_TOKENS: usize = 64;

/// What one config home is held by.
#[derive(Default)]
struct Home {
    strikes: usize,
    wait: Option<Wait>,
    /// Counts the rate limits, so that a success sent before one does not take
    /// its strike off.
    refusals: u64,
    /// The tokens the endpoint refused, oldest first, and what it said.
    refused: VecDeque<(TokenFingerprint, Unavailable)>,
    answered: Option<Answered>,
    /// The last good reading and the token it was read with.
    last: Option<(TokenFingerprint, Reading)>,
    /// A token the reset grants were refused to. It reads the usage still.
    grants_refused: Option<TokenFingerprint>,
}

impl Home {
    /// Until when the home is held, as of `now`.
    fn held_until(&mut self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.wait = self.wait.and_then(|wait| wait.as_of(now));
        self.wait.map(Wait::ends)
    }
}

struct Answered {
    token: TokenFingerprint,
    reading: Reading,
    at: DateTime<Utc>,
    /// The reset grants were asked for beside it.
    with_grants: bool,
}

#[derive(Default)]
struct State {
    switched_off: bool,
    /// Dropping one cancels the request that waits on it.
    in_flight: Vec<oneshot::Sender<()>>,
    homes: HashMap<String, Home>,
    /// After any rate limit the accounts not in use are left alone too: one
    /// address asked for them all.
    others_stopped: Option<Wait>,
    /// Counts the answers that refused a token or a burst, so that a pass over
    /// the other accounts ends on one that came from elsewhere.
    denials: u64,
}

#[derive(Clone, Default)]
pub(crate) struct ClaudeHolds(Arc<Mutex<State>>);

/// The wait after the `strikes`-th rate limit in a row. `random`, in `0..=1`,
/// spreads the machines refused at once.
pub(crate) fn rate_limit_hold(
    strikes: usize,
    retry_after: Option<Duration>,
    random: f64,
) -> Duration {
    let floor = RATE_LIMIT_FLOORS[strikes.clamp(1, RATE_LIMIT_FLOORS.len()) - 1];
    let wait = retry_after.unwrap_or_default().min(MAX_HOLD).max(floor);
    let spread = (wait / 5).min(MAX_SPREAD).mul_f64(random.clamp(0.0, 1.0));
    (wait + spread).min(MAX_HOLD)
}

/// A number in `0..1` that differs from call to call, for spreading waits.
fn random_fraction() -> f64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    let bits = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// What a request answers with while the user has them switched off.
pub(crate) fn switched_off() -> Unavailable {
    Unavailable::Request(Failure::new(FailureKind::UsageUnavailable, POLLING_OFF).unavailable())
}

impl ClaudeHolds {
    /// The holds every read of this app goes by. A test gets its own, so that
    /// one test's refusal holds nothing of another's.
    pub(crate) fn of_the_app() -> Self {
        static APP: LazyLock<ClaudeHolds> = LazyLock::new(ClaudeHolds::default);
        if cfg!(test) {
            Self::default()
        } else {
            APP.clone()
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user's switch. Turning it off drops the requests that are out.
    pub(crate) fn set_polling(&self, on: bool) {
        let mut state = self.state();
        state.switched_off = !on;
        if !on {
            state.in_flight.clear();
        }
    }

    pub(crate) fn is_switched_off(&self) -> bool {
        self.state().switched_off
    }

    #[cfg(test)]
    pub(crate) fn held(
        &self,
        home: &str,
        token: TokenFingerprint,
        now: DateTime<Utc>,
    ) -> Option<Result<Reading, Unavailable>> {
        self.held_for(home, token, false, now)
    }

    /// What stands in for a request with `token` under `home`, when one is not
    /// to be sent. With `grants` the read asks for the reset grants too, and an
    /// answer read without them does not stand for it.
    fn held_for(
        &self,
        home: &str,
        token: TokenFingerprint,
        grants: bool,
        now: DateTime<Utc>,
    ) -> Option<Result<Reading, Unavailable>> {
        let mut state = self.state();
        if state.switched_off {
            return Some(Err(switched_off()));
        }
        let home = state.homes.get_mut(home)?;
        if let Some(wait) = home
            .held_until(now)
            .and_then(|until| (until - now).to_std().ok())
            .filter(|wait| !wait.is_zero())
        {
            return Some(Err(Unavailable::RateLimited {
                retry_after: Some(wait),
            }));
        }
        if let Some((_, refusal)) = home
            .refused
            .iter()
            .find(|(refused, _)| refused.same_token(token))
        {
            return Some(Err(refusal.clone()));
        }
        home.answered
            .as_ref()
            .filter(|answered| {
                let age = now - answered.at;
                answered.token.same_token(token)
                    && (answered.with_grants || !grants)
                    && age >= TimeDelta::zero()
                    && age < REUSE_AGE
            })
            .map(|answered| Ok(answered.reading.clone()))
    }

    /// How many rate limits `home` has had, to tell whether one came while a
    /// request was out.
    pub(crate) fn refusals(&self, home: &str) -> u64 {
        self.state().homes.get(home).map_or(0, |home| home.refusals)
    }

    /// Has every wait follow a clock that was set back, so that it is not
    /// counted over again.
    pub(crate) fn take_up_the_clock(&self, now: DateTime<Utc>) {
        for home in self.state().homes.values_mut() {
            home.held_until(now);
        }
    }

    /// Until when the accounts not in use are left alone, as of `now`.
    pub(crate) fn others_stopped_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut state = self.state();
        state.others_stopped = state.others_stopped.and_then(|wait| wait.as_of(now));
        state.others_stopped.map(Wait::ends)
    }

    pub(crate) fn denials(&self) -> u64 {
        self.state().denials
    }

    /// Records a rate limit and returns how long the home is now held.
    pub(crate) fn rate_limited(
        &self,
        home: &str,
        retry_after: Option<Duration>,
        random: f64,
        now: DateTime<Utc>,
    ) -> Duration {
        let mut state = self.state();
        let home = state.homes.entry(home.to_string()).or_default();
        home.strikes = (home.strikes + 1).min(RATE_LIMIT_FLOORS.len());
        home.refusals += 1;
        home.answered = None;
        let hold = rate_limit_hold(home.strikes, retry_after, random);
        let until = TimeDelta::from_std(hold)
            .ok()
            .and_then(|hold| now.checked_add_signed(hold))
            .unwrap_or(now);
        let until = home.held_until(now).map_or(until, |held| held.max(until));
        home.wait = Some(Wait::new(now, until));
        let stopped = state
            .others_stopped
            .and_then(|wait| wait.as_of(now))
            .map_or(until, |wait| wait.ends().max(until));
        state.others_stopped = Some(Wait::new(now, stopped));
        state.denials += 1;
        (until - now).to_std().unwrap_or(hold)
    }

    /// Records a token the endpoint refused, and what stands for it from now.
    pub(crate) fn refused(&self, home: &str, answer: &Unavailable, token: TokenFingerprint) {
        let mut state = self.state();
        state.denials += 1;
        let home = state.homes.entry(home.to_string()).or_default();
        home.refused
            .retain(|(refused, _)| !refused.same_token(token));
        if home.refused.len() >= MAX_REFUSED_TOKENS {
            home.refused.pop_front();
        }
        home.refused.push_back((token, answer.clone()));
    }

    #[cfg(test)]
    pub(crate) fn answered(
        &self,
        home: &str,
        token: TokenFingerprint,
        reading: &Reading,
        refusals_when_sent: u64,
        now: DateTime<Utc>,
    ) {
        self.answered_for(home, token, reading, false, refusals_when_sent, now);
    }

    fn answered_for(
        &self,
        home: &str,
        token: TokenFingerprint,
        reading: &Reading,
        with_grants: bool,
        refusals_when_sent: u64,
        now: DateTime<Utc>,
    ) {
        let mut state = self.state();
        let home = state.homes.entry(home.to_string()).or_default();
        let mut last = reading.clone();
        // A read that did not ask says nothing of the grants held before it.
        if !with_grants
            && last.resets.is_none()
            && let Some((read_with, before)) = &home.last
            && read_with.same_token(token)
        {
            last.resets = before.resets.clone();
        }
        home.last = Some((token, last));
        // A rate limit that came after this was sent stands.
        if home.refusals != refusals_when_sent {
            return;
        }
        home.strikes = home.strikes.saturating_sub(1);
        home.answered = Some(Answered {
            token,
            reading: reading.clone(),
            at: now,
            with_grants,
        });
    }

    /// Has the next read ask, and no request that is out answer for it: what the
    /// account has left has just changed.
    pub(crate) fn forget_answer(&self, home: &str) {
        if let Some(home) = self.state().homes.get_mut(home) {
            home.answered = None;
            home.refusals += 1;
        }
    }

    /// The last good reading of `home` with `token`.
    pub(crate) fn last_reading(&self, home: &str, token: TokenFingerprint) -> Option<Reading> {
        let state = self.state();
        let (read_with, reading) = state.homes.get(home)?.last.as_ref()?;
        read_with.same_token(token).then(|| reading.clone())
    }

    pub(crate) fn refuse_grants(&self, home: &str, token: TokenFingerprint) {
        let mut state = self.state();
        state
            .homes
            .entry(home.to_string())
            .or_default()
            .grants_refused = Some(token);
    }

    pub(crate) fn are_grants_refused(&self, home: &str, token: TokenFingerprint) -> bool {
        self.state()
            .homes
            .get(home)
            .and_then(|home| home.grants_refused)
            .is_some_and(|refused| refused.same_token(token))
    }

    /// How long a rate limit still holds `home`.
    pub(crate) fn rate_limit_left(&self, home: &str, now: DateTime<Utc>) -> Option<Duration> {
        let until = self.state().homes.get_mut(home)?.held_until(now)?;
        (until - now).to_std().ok().filter(|wait| !wait.is_zero())
    }

    /// Records a rate limit met while asking about resets, which is at the
    /// address of the usage.
    pub(crate) fn met_rate_limit(&self, home: &str, retry_after: Option<Duration>) {
        self.rate_limited(home, retry_after, random_fraction(), Utc::now());
    }

    #[cfg(test)]
    pub(crate) async fn admit(
        &self,
        home: &str,
        token: TokenFingerprint,
        send: impl Future<Output = Result<Reading, Unavailable>>,
    ) -> Result<Reading, Unavailable> {
        self.admit_for(home, token, false, send).await
    }

    /// Sends with `send` unless something stands in for it, and records what
    /// came back. `grants` says that `send` asks for the reset grants too.
    pub(crate) async fn admit_for(
        &self,
        home: &str,
        token: TokenFingerprint,
        grants: bool,
        send: impl Future<Output = Result<Reading, Unavailable>>,
    ) -> Result<Reading, Unavailable> {
        if let Some(held) = self.held_for(home, token, grants, Utc::now()) {
            return held;
        }
        let refusals = self.refusals(home);
        let (keep, dropped) = oneshot::channel::<()>();
        {
            let mut state = self.state();
            if state.switched_off {
                return Err(switched_off());
            }
            state.in_flight.retain(|sender| !sender.is_canceled());
            state.in_flight.push(keep);
        }
        let dropped = async {
            // Only ever resolves by the sender being dropped.
            dropped.await.ok();
            None
        };
        let Some(answer) = smol::future::or(async { Some(send.await) }, dropped).await else {
            return Err(switched_off());
        };
        match &answer {
            Ok(reading) => self.answered_for(home, token, reading, grants, refusals, Utc::now()),
            Err(Unavailable::RateLimited { retry_after }) => {
                let wait = self.rate_limited(home, *retry_after, random_fraction(), Utc::now());
                return Err(Unavailable::RateLimited {
                    retry_after: Some(wait),
                });
            }
            Err(refusal @ Unavailable::Unauthorized(refused)) => {
                self.refused(home, refusal, *refused)
            }
            Err(refusal @ Unavailable::MissingScope) => self.refused(home, refusal, token),
            Err(_) => {}
        }
        answer
    }
}

#[cfg(test)]
#[path = "claude_holds_tests.rs"]
mod tests;
