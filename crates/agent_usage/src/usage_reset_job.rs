//! Using one reset, from a person's word for it to what came of it. The order
//! is the point: the key is written down before anything leaves, and whose
//! account it is is looked at again after that.

use std::{path::Path, sync::Arc};

use agent_toolkit::accounts::Provider;
use chrono::Utc;
use gpui::BackgroundExecutor;
use http_client::HttpClient;

use crate::{
    claude::{self, TokenFingerprint},
    claude_holds::ClaudeHolds,
    claude_reset_client::{self, Caller, Redeem},
    claude_resets::OpenGrant,
    claude_resets::is_grant_id,
    claude_version::ClaudeVersion,
    codex_auth::{Login, Source},
    codex_reset_client::{CodexProgram, Consumed, consume_at_endpoint},
    reset_ledger::{Attempt, Begun, Held, Ledger, Wanted},
    reset_outcome::{Proves, ResetOutcome},
    usage_cache::UsageCache,
    usage_keychain::KeychainPrompts,
    usage_reset_prompt::{Confirmed, ResetOffer},
    usage_sign_in,
};
use i18n::t;

/// What using a reset takes.
#[derive(Clone)]
pub(crate) struct ResetJob {
    pub(crate) cache: UsageCache,
    pub(crate) http_client: Arc<dyn HttpClient>,
    pub(crate) executor: BackgroundExecutor,
    pub(crate) holds: ClaudeHolds,
    pub(crate) prompts: KeychainPrompts,
    pub(crate) version: ClaudeVersion,
    pub(crate) codex: CodexProgram,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) outcome: ResetOutcome,
    /// It was asked for before, and that one may have been used.
    pub(crate) resumed: bool,
    /// Which of Claude's grants was asked for, or stood in the way.
    pub(crate) grant: Option<OpenGrant>,
    /// Nothing more is waited for of an earlier try that was not heard of.
    pub(crate) given_up: bool,
}

impl From<ResetOutcome> for Ended {
    fn from(outcome: ResetOutcome) -> Self {
        Self {
            outcome,
            resumed: false,
            grant: None,
            given_up: false,
        }
    }
}

impl Ended {
    pub(crate) fn message(&self) -> Option<&'static str> {
        let spent_nothing = self.outcome.proves() != Proves::Nothing && !self.outcome.spent_one();
        if self.resumed && spent_nothing {
            return Some(t(
                "No reset was used this time. The earlier try may have used one.",
            ));
        }
        self.outcome.message()
    }
}

/// What a request to use a reset goes out with.
enum Way {
    /// The token it was made with, already in it.
    Claude(Redeem, TokenFingerprint),
    Codex,
}

impl ResetJob {
    /// Uses the reset `confirmed` names. At most one request that spends one
    /// is made, but for a Codex that has no way to and leaves it to the
    /// endpoint; both carry one key.
    pub(crate) async fn run(self, confirmed: Confirmed) -> Ended {
        let offer = confirmed.offer();
        let ledger = Ledger::beside(&self.cache.file);
        let held = match self.executor.spawn(async move { ledger.hold() }).await {
            Ok(Some(held)) => Arc::new(held),
            Ok(None) => return ResetOutcome::Busy.into(),
            Err(error) => return not_recorded(&error),
        };
        if !self.is_still_in_use(offer).await {
            return ResetOutcome::AccountChanged.into();
        }
        let way = match offer.provider {
            Provider::Codex => Way::Codex,
            Provider::Claude => match self.claude_request(offer).await {
                Ok((request, token)) => Way::Claude(request, token),
                Err(outcome) => return outcome.into(),
            },
        };
        let attempt = match self.begin(&held, &confirmed).await {
            Ok(Begun::Ask(attempt)) => attempt,
            Ok(Begun::OfferIsOld) => return ResetOutcome::TooSoon.into(),
            Ok(Begun::AnotherIsOpen(open)) => {
                return Ended {
                    grant: Some(open),
                    ..ResetOutcome::AnotherIsOpen.into()
                };
            }
            Err(error) => return not_recorded(&error),
        };
        // The token was read since the first look, and it has to be that
        // account's.
        let outcome = if self.is_still_in_use(offer).await {
            self.send(way, offer, &attempt).await
        } else {
            ResetOutcome::AccountChanged
        };
        let given_up = is_refused_for_good(&attempt, offer, outcome);
        self.settle(held, &attempt, outcome, given_up).await;
        Ended {
            outcome,
            resumed: attempt.resumed,
            grant: attempt.grant.map(|id| OpenGrant {
                id,
                kind: attempt.kind,
            }),
            given_up,
        }
    }

    /// Whether the account the person was asked about is still the one in use,
    /// with the same one signed in.
    async fn is_still_in_use(&self, offer: &ResetOffer) -> bool {
        let (cache, offer) = (self.cache.clone(), offer.clone());
        self.executor
            .spawn(async move {
                // Not while a switch is between deciding and saving.
                let selected = {
                    let _exclusive = agent_toolkit::store::exclusive();
                    cache.selected_home(offer.provider)
                };
                match selected {
                    Ok(home) => {
                        home == offer.home
                            && offer.sign_in.names_who()
                            && cache.sign_in(offer.provider, home.as_deref()) == offer.sign_in
                    }
                    Err(error) => {
                        log::warn!("agent usage: the account in use is not known: {error:#}");
                        false
                    }
                }
            })
            .await
    }

    async fn begin(&self, held: &Arc<Held>, confirmed: &Confirmed) -> anyhow::Result<Begun> {
        let held = held.clone();
        let offer = confirmed.offer().clone();
        let chosen = confirmed.chosen().cloned();
        self.executor
            .spawn(async move {
                let wanted = chosen
                    .as_ref()
                    .map_or_else(Wanted::default, |chosen| Wanted {
                        grant: Some(&chosen.grant),
                        kind: Some(chosen.kind),
                        shown_full: chosen.shown_full,
                        standing: offer.standing.clone(),
                    });
                held.begin(offer.provider, &offer.sign_in, wanted, offer.read_at)
            })
            .await
    }

    /// The request for a Claude reset, but for which one it is.
    async fn claude_request(
        &self,
        offer: &ResetOffer,
    ) -> Result<(Redeem, TokenFingerprint), ResetOutcome> {
        if self.holds.is_switched_off() {
            return Err(ResetOutcome::SwitchedOff);
        }
        if self
            .holds
            .rate_limit_left(&self.held_as(offer), Utc::now())
            .is_some()
        {
            return Err(ResetOutcome::RateLimited);
        }
        let own_home = &self.cache.claude_home;
        let home = offer.home.as_deref();
        let token = claude::token_in(&self.executor, home, own_home, &self.prompts)
            .await
            .map_err(|_| ResetOutcome::SignInRefused)?;
        let organization = self
            .organization(home.unwrap_or(own_home))
            .await
            .ok_or(ResetOutcome::SignInRefused)?;
        let user_agent = self
            .version
            .user_agent(&self.executor)
            .await
            .ok_or(ResetOutcome::Failed)?;
        let caller = Caller {
            http_client: &self.http_client,
            executor: &self.executor,
            token: &token,
            user_agent: &user_agent,
        };
        let request =
            claude_reset_client::redeem(&caller, &organization).ok_or(ResetOutcome::Failed)?;
        Ok((request, TokenFingerprint::of(&token)))
    }

    /// The home `offer` is of, as the holds on Claude's requests know it.
    fn held_as(&self, offer: &ResetOffer) -> String {
        let home = offer.home.as_deref().unwrap_or(&self.cache.claude_home);
        home.to_string_lossy().into_owned()
    }

    async fn organization(&self, home: &Path) -> Option<String> {
        let home = home.to_path_buf();
        self.executor
            .spawn(async move { usage_sign_in::claude_organization(&home) })
            .await
    }

    async fn send(&self, way: Way, offer: &ResetOffer, attempt: &Attempt) -> ResetOutcome {
        match way {
            Way::Claude(request, token) => {
                let Some(grant) = attempt.grant.as_deref().filter(|grant| is_grant_id(grant))
                else {
                    return ResetOutcome::Failed;
                };
                // The switch may have been turned off while the rest was read.
                if self.holds.is_switched_off() {
                    return ResetOutcome::SwitchedOff;
                }
                let (outcome, wait) = request
                    .send(&self.http_client, &self.executor, grant, &attempt.key)
                    .await;
                // As Orca does, so that neither the next read nor the next
                // press walks into the same answer.
                match outcome {
                    ResetOutcome::RateLimited => {
                        self.holds.met_rate_limit(&self.held_as(offer), wait)
                    }
                    ResetOutcome::SignInRefused => {
                        self.holds.refuse_grants(&self.held_as(offer), token)
                    }
                    _ => {}
                }
                outcome
            }
            Way::Codex => self.use_codex_credit(offer, attempt).await,
        }
    }

    async fn use_codex_credit(&self, offer: &ResetOffer, attempt: &Attempt) -> ResetOutcome {
        let home = offer.home.as_deref();
        let still_theirs = self.is_still_in_use(offer);
        match self
            .codex
            .consume(&self.executor, home, &attempt.key, still_theirs)
            .await
        {
            Consumed::Ended(outcome) => return outcome,
            Consumed::NoSuchMethod => {}
        }
        let source = Source::Local(home.unwrap_or(&self.cache.codex_home).to_path_buf());
        let Some(Login::ChatGpt(tokens)) = source.login(&self.executor).await else {
            return ResetOutcome::SignInRefused;
        };
        if !self.is_still_in_use(offer).await {
            return ResetOutcome::AccountChanged;
        }
        consume_at_endpoint(&self.http_client, &self.executor, &tokens, &attempt.key).await
    }

    /// Closes `attempt` where nothing more can come of it. One that may have
    /// used a reset stays open, so that the next try is the same one.
    async fn settle(
        &self,
        held: Arc<Held>,
        attempt: &Attempt,
        outcome: ResetOutcome,
        given_up: bool,
    ) {
        let used_at = match outcome.proves() {
            // Noted as used, so that the next reset waits for newer numbers.
            _ if given_up => Some(Utc::now()),
            Proves::Nothing => return,
            Proves::NotSpentNow if attempt.resumed => return,
            Proves::NotSpentNow => None,
            Proves::Settled => (outcome.spent_one() || attempt.resumed).then(Utc::now),
        };
        let attempt = attempt.clone();
        let closed = self
            .executor
            .spawn(async move { held.close(&attempt, used_at) })
            .await;
        if let Err(error) = closed {
            // The next reset then goes out with this one's key, and the
            // provider says that it was used.
            log::warn!("agent usage: a reset could not be noted as over: {error:#}");
        }
    }
}

/// Whether the server refused a reset of Claude's asked for again, with a grant
/// the account holds no longer. No answer about it is to come then, and holding
/// on would keep the account from every other reset. A refused sign-in is none:
/// it says nothing of the reset.
fn is_refused_for_good(attempt: &Attempt, offer: &ResetOffer, outcome: ResetOutcome) -> bool {
    attempt.resumed
        && attempt
            .grant
            .as_deref()
            .is_some_and(|grant| !offer.standing.lists(grant))
        && outcome == ResetOutcome::Failed
}

fn not_recorded(error: &anyhow::Error) -> Ended {
    log::warn!("agent usage: no reset is used, its note cannot be kept: {error:#}");
    ResetOutcome::NotRecorded.into()
}

#[cfg(test)]
#[path = "usage_reset_job_tests.rs"]
pub(crate) mod tests;
