//! Keeps a token the usage endpoint goes on refusing from being sent on every
//! poll. Ported from Orca's `codex-usage-retry-guard.ts` (MIT).

use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::claude::TokenFingerprint;

/// Refusals after which a token is only sent when a person asks.
const MAX_STRIKES: u8 = 3;
/// Tokens that have since been renewed keep their strikes, so the oldest go.
const MAX_TOKENS: usize = 64;

/// A request that is out, until this is dropped.
pub(crate) struct UnderWay {
    guard: CodexGuard,
    token: TokenFingerprint,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        let mut held = self.guard.held();
        if let Some(index) = held
            .under_way
            .iter()
            .position(|out| out.same_token(self.token))
        {
            held.under_way.swap_remove(index);
        }
    }
}

/// What a failed app-server proved of the provider it reached, as the contact
/// Orca's probe reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Contact {
    /// A 401, which is enough to hold the token.
    Refused,
    /// A 429 or a 5xx, which say nothing of the sign-in.
    Busy,
    /// No answer in time, or one that named no cause.
    Unclear,
}

struct Struck {
    token: TokenFingerprint,
    /// The endpoint's refusals.
    strikes: u8,
    refusal: Option<u16>,
    /// The app-server was refused with it, and has not read well since.
    held_by_app_server: bool,
    /// The app-server's failures with it since it last read well. Orca holds
    /// its probe at the third.
    app_server_failures: u8,
    /// The home the app-server last failed in with it.
    home: Option<String>,
}

impl Struck {
    fn says_something(&self) -> bool {
        self.held_by_app_server || self.strikes > 0 || self.app_server_failures > 0
    }
}

#[derive(Default)]
struct Held {
    struck: VecDeque<Struck>,
    /// The token of each request that is out.
    under_way: Vec<TokenFingerprint>,
}

impl Held {
    fn of(&mut self, token: TokenFingerprint) -> Option<&mut Struck> {
        self.struck
            .iter_mut()
            .find(|struck| struck.token.same_token(token))
    }

    /// What is noted of `token`, made room for where there is nothing yet.
    fn noted(&mut self, token: TokenFingerprint) -> Option<&mut Struck> {
        if self.of(token).is_none() {
            if self.struck.len() >= MAX_TOKENS {
                self.struck.pop_front();
            }
            self.struck.push_back(Struck {
                token,
                strikes: 0,
                refusal: None,
                held_by_app_server: false,
                app_server_failures: 0,
                home: None,
            });
        }
        self.of(token)
    }
}

/// The strikes, shared by every read of the app, with one read's own try.
#[derive(Clone, Default)]
pub(crate) struct CodexGuard {
    held: Arc<Mutex<Held>>,
    /// Set for a read a person asked for, and spent by its first held token.
    one_try: Arc<AtomicBool>,
}

impl CodexGuard {
    /// The strikes every read of this app goes by. A test gets its own, so
    /// that one test's refusal holds nothing of another's.
    pub(crate) fn of_the_app() -> Self {
        static APP: LazyLock<CodexGuard> = LazyLock::new(CodexGuard::default);
        if cfg!(test) {
            Self::default()
        } else {
            APP.clone()
        }
    }

    /// The guard of one read, `manual` when a person asked for it.
    pub(crate) fn for_read(&self, manual: bool) -> Self {
        Self {
            held: self.held.clone(),
            one_try: Arc::new(AtomicBool::new(manual)),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a request with `token` may go out, counting those already out
    /// as refused until they say otherwise.
    pub(crate) fn admit(&self, token: TokenFingerprint) -> Result<UnderWay, Option<u16>> {
        let mut held = self.held();
        let out = held
            .under_way
            .iter()
            .filter(|out| out.same_token(token))
            .count();
        let (strikes, refusal, by_app_server) = held.of(token).map_or((0, None, false), |known| {
            (known.strikes, known.refusal, known.held_by_app_server)
        });
        if (by_app_server || usize::from(strikes) + out >= usize::from(MAX_STRIKES))
            && !self.one_try.swap(false, Ordering::SeqCst)
        {
            return Err(refusal);
        }
        held.under_way.push(token);
        Ok(UnderWay {
            guard: self.clone(),
            token,
        })
    }

    /// The endpoint answered `status`, a 401 or a 403.
    pub(crate) fn refused(&self, token: TokenFingerprint, status: u16) {
        if let Some(known) = self.held().noted(token) {
            known.strikes = known.strikes.saturating_add(1).min(MAX_STRIKES);
            known.refusal = Some(status);
        }
    }

    /// The app-server in `home` failed with this token, having reached the
    /// provider.
    pub(crate) fn app_server_failed(&self, home: &str, token: TokenFingerprint, contact: Contact) {
        let mut held = self.held();
        let known = match contact {
            // Nothing to note: only what the endpoint said counts.
            Contact::Busy => held.of(token),
            Contact::Refused | Contact::Unclear => held.noted(token),
        };
        let Some(known) = known else {
            return;
        };
        match contact {
            Contact::Refused => {
                known.held_by_app_server = true;
                known.app_server_failures = MAX_STRIKES;
            }
            Contact::Unclear => {
                known.app_server_failures =
                    known.app_server_failures.saturating_add(1).min(MAX_STRIKES);
            }
            Contact::Busy => {}
        }
        known.home = Some(home.to_string());
        // A person's refresh has one try for both ways of asking, and this was
        // it: a token the endpoint holds is sent nothing on top.
        if known.strikes >= MAX_STRIKES {
            self.one_try.store(false, Ordering::SeqCst);
        }
    }

    /// Whether a good read by the app-server in `home` would lift anything.
    pub(crate) fn app_server_marks(&self, home: &str) -> bool {
        self.held().struck.iter().any(|struck| {
            struck.home.as_deref() == Some(home)
                && (struck.held_by_app_server || struck.app_server_failures > 0)
        })
    }

    /// The app-server in `home` read well with this token, which ends what was
    /// noted of it and of any token it had there before. What the endpoint
    /// refused stands: the app-server's read says nothing of that.
    pub(crate) fn app_server_answered(&self, home: &str, token: TokenFingerprint) {
        let mut held = self.held();
        for known in &mut held.struck {
            let same_token = known.token.same_token(token);
            if !same_token && known.home.as_deref() != Some(home) {
                continue;
            }
            // Orca spends the press's try to run a probe it was holding.
            if same_token && known.app_server_failures >= MAX_STRIKES {
                self.one_try.store(false, Ordering::SeqCst);
            }
            known.held_by_app_server = false;
            known.app_server_failures = 0;
            known.home = None;
        }
        held.struck.retain(Struck::says_something);
    }

    /// The endpoint answered with this token.
    pub(crate) fn answered(&self, token: TokenFingerprint) {
        self.held()
            .struck
            .retain(|struck| !struck.token.same_token(token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(name: &str) -> TokenFingerprint {
        TokenFingerprint::of(name)
    }

    /// Whether a request may go out, one that is over at once.
    fn asks(guard: &CodexGuard, token: TokenFingerprint) -> Result<(), Option<u16>> {
        guard.admit(token).map(drop)
    }

    fn refused_by_app_server(guard: &CodexGuard, name: &str) {
        guard.app_server_failed("a home", token(name), Contact::Refused);
    }

    #[test]
    fn three_refusals_hold_a_token_and_a_person_gets_one_try() {
        let guard = CodexGuard::default();
        for status in [401, 403] {
            guard.refused(token("made-up"), status);
            assert_eq!(asks(&guard, token("made-up")), Ok(()));
        }
        guard.refused(token("made-up"), 401);
        assert_eq!(asks(&guard, token("made-up")), Err(Some(401)));
        assert_eq!(asks(&guard, token("another")), Ok(()));

        let asked_by_a_person = guard.for_read(true);
        assert_eq!(asks(&asked_by_a_person, token("made-up")), Ok(()));
        assert_eq!(
            asks(&asked_by_a_person, token("made-up")),
            Err(Some(401)),
            "one try"
        );
        assert_eq!(
            asks(&guard.for_read(false), token("made-up")),
            Err(Some(401))
        );
    }

    #[test]
    fn a_try_nothing_was_held_for_is_not_saved_for_a_later_read() {
        let guard = CodexGuard::default();
        let asked_by_a_person = guard.for_read(true);
        assert_eq!(asks(&asked_by_a_person, token("made-up")), Ok(()));
        refused_by_app_server(&guard, "made-up");
        assert_eq!(asks(&guard.for_read(false), token("made-up")), Err(None));
    }

    #[test]
    fn a_hold_takes_at_once_and_an_answer_lifts_it() {
        let guard = CodexGuard::default();
        refused_by_app_server(&guard, "made-up");
        assert_eq!(asks(&guard, token("made-up")), Err(None));
        guard.answered(token("made-up"));
        assert_eq!(asks(&guard, token("made-up")), Ok(()));
        guard.refused(token("made-up"), 401);
        assert_eq!(
            asks(&guard, token("made-up")),
            Ok(()),
            "the count starts again"
        );
    }

    #[test]
    fn the_tokens_remembered_are_bounded_and_the_oldest_go_first() {
        let guard = CodexGuard::default();
        for index in 0..=MAX_TOKENS {
            refused_by_app_server(&guard, &format!("made-up-{index}"));
        }
        assert_eq!(asks(&guard, token("made-up-0")), Ok(()));
        assert_eq!(asks(&guard, token("made-up-1")), Err(None));
    }

    #[test]
    fn requests_under_way_count_toward_the_limit() {
        let guard = CodexGuard::default();
        let first = guard.admit(token("made-up"));
        let second = guard.admit(token("made-up"));
        let third = guard.admit(token("made-up"));
        assert!(first.is_ok() && second.is_ok() && third.is_ok());
        assert_eq!(asks(&guard, token("made-up")), Err(None), "three are out");
        assert_eq!(asks(&guard, token("another")), Ok(()));

        drop(third);
        assert_eq!(asks(&guard, token("made-up")), Ok(()), "one came back");

        drop((first, second));
        guard.refused(token("made-up"), 401);
        guard.refused(token("made-up"), 401);
        let out = guard.admit(token("made-up"));
        assert!(out.is_ok());
        assert_eq!(asks(&guard, token("made-up")), Err(Some(401)));
    }

    #[test]
    fn a_good_app_server_read_lifts_its_own_hold_alone() {
        let guard = CodexGuard::default();
        refused_by_app_server(&guard, "made-up");
        assert!(guard.app_server_marks("a home"));
        guard.app_server_answered("a home", token("made-up"));
        assert!(!guard.app_server_marks("a home"));
        assert_eq!(asks(&guard, token("made-up")), Ok(()));

        for _ in 0..3 {
            guard.refused(token("refused"), 401);
        }
        guard.app_server_answered("a home", token("refused"));
        assert_eq!(asks(&guard, token("refused")), Err(Some(401)));
    }

    #[test]
    fn a_good_read_ends_what_its_own_home_had_noted_and_no_other_s() {
        let guard = CodexGuard::default();
        guard.app_server_failed("one", token("replaced"), Contact::Refused);
        guard.app_server_failed("two", token("elsewhere"), Contact::Refused);

        guard.app_server_answered("one", token("signed in again"));

        assert!(!guard.app_server_marks("one"));
        assert_eq!(asks(&guard, token("replaced")), Ok(()));
        assert!(guard.app_server_marks("two"));
        assert_eq!(asks(&guard, token("elsewhere")), Err(None));
    }
}
