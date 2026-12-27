//! Using a reset of the account in use: when one is offered, the question, and
//! the reads that follow. What is sent is [`crate::usage_reset_job`]'s.

use std::time::Duration;

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, SharedString, Task, WeakEntity, Window,
};

use super::{AgentUsageStore, GlobalAgentUsageStore, provider_index};
use crate::{
    FailureKind, Outcome, Reading, UsageWindow, WindowKind,
    claude_resets::{OpenGrant, Standing},
    claude_version::ClaudeVersion,
    codex_reset_client::CodexProgram,
    reset_ledger::{Attempt, Ledger, Looked},
    reset_outcome::{Proves, ResetOutcome},
    usage_keychain::KeychainPrompts,
    usage_parts::Part,
    usage_reset_job::{Ended, ResetJob},
    usage_reset_prompt::{self, Confirmed, Kinds, ResetOffer, uses_one_of},
    usage_resets::Resets,
    usage_resets_out::ResetsOut,
    usage_schedule::{Agent, Plan},
    usage_sign_in::SignIn,
};
use i18n::t;

/// How often the numbers are read until a Codex reset shows in them.
const REREADS: usize = 4;
const REREAD_DELAY: Duration = Duration::from_millis(250);
/// How long one of those reads is waited for.
const REREAD_TIMEOUT: Duration = Duration::from_secs(60);

/// How far one provider's reset has got.
#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    /// The question is on screen.
    Asking,
    Sending,
}

/// A reset that did not finish, and could be asked for again.
#[derive(Clone)]
struct Unfinished {
    sign_in: SignIn,
    /// Which of Claude's grants it was asked for with, where one was.
    grant: Option<OpenGrant>,
}

#[derive(Default)]
struct Progress {
    stage: Stage,
    unfinished: Option<Unfinished>,
    /// One was asked for that may have been used, and no word of it since.
    may_have_used: bool,
    /// How many were sent, by which a look at the note from before one is told.
    tries: u64,
    task: Option<Task<()>>,
}

/// What the store keeps for the resets.
#[derive(Default)]
pub(super) struct Resetting {
    /// For the switches, which a reset calls off.
    pub(super) out: ResetsOut,
    /// In the order of [`Provider::ALL`].
    progress: [Progress; 2],
    /// Told of the next answer about Codex.
    codex_answered: Option<oneshot::Sender<()>>,
    /// The next read of Claude asks for its grants whatever is used.
    pub(super) claude_asked_for: bool,
    pub(super) version: ClaudeVersion,
    pub(super) codex: CodexProgram,
}

/// The button that uses a reset, as it is to be drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetButton {
    pub label: SharedString,
    pub tooltip: Option<SharedString>,
    /// One is being used, so a press does nothing.
    pub busy: bool,
}

pub(super) fn agent_of(provider: Provider) -> Agent {
    match provider {
        Provider::Claude => Agent::Claude,
        Provider::Codex => Agent::Codex,
    }
}

/// Whether the session or the week is less used in `now` than in `before`.
fn has_dropped(before: &[UsageWindow], now: &[UsageWindow]) -> bool {
    [WindowKind::Session, WindowKind::Weekly]
        .into_iter()
        .any(|kind| {
            let used = |windows: &[UsageWindow]| {
                windows
                    .iter()
                    .find(|window| window.kind == kind)
                    .map(|window| window.percent)
            };
            used(before)
                .zip(used(now))
                .is_some_and(|(before, now)| now < before)
        })
}

impl Resetting {
    /// The reset of `sign_in` that did not finish.
    fn unfinished(&self, provider: Provider, sign_in: &SignIn) -> Option<&Unfinished> {
        self.progress[provider_index(provider)]
            .unfinished
            .as_ref()
            .filter(|unfinished| unfinished.sign_in == *sign_in)
    }

    /// Whether the next read of Claude is to ask for the grants whatever is
    /// used: while a reset is unfinished only they can say that it is over.
    /// Those of another account say nothing of it.
    pub(super) fn takes_claude_asked_for(&mut self, signed_in: Option<&SignIn>) -> bool {
        let progress = &self.progress[provider_index(Provider::Claude)];
        let is_of_another = progress
            .unfinished
            .as_ref()
            .zip(signed_in)
            .is_some_and(|(unfinished, signed_in)| unfinished.sign_in != *signed_in);
        std::mem::take(&mut self.claude_asked_for) || (progress.may_have_used && !is_of_another)
    }
}

impl AgentUsageStore {
    /// The resets the account in use of `provider` could spend now. `None`
    /// where it has none, needs none, or cannot be told from another.
    fn reset_offer(&self, provider: Provider, now: DateTime<Utc>) -> Option<ResetOffer> {
        if self.speaks_for_another_machine() || self.cache.is_none() {
            return None;
        }
        if provider == Provider::Claude && !self.claude_switch {
            return None;
        }
        let index = provider_index(provider);
        let source = &self.sources[index];
        let signed_out = source.failure.as_ref().is_some_and(|failure| {
            matches!(
                failure.kind,
                FailureKind::MissingCredentials
                    | FailureKind::StaleToken
                    | FailureKind::MissingScope
                    | FailureKind::KeychainUnavailable
            )
        });
        if signed_out {
            return None;
        }
        let sign_in = self.signed_in[index].clone().filter(SignIn::names_who)?;
        let mut standing = Standing::default();
        let kinds = match source.resets.as_ref()? {
            Resets::Codex(credits) => {
                let spent = source.windows.iter().any(|window| {
                    window.percent >= 100 && window.resets_at.is_none_or(|at| at > now)
                });
                (spent && credits.count > 0).then_some(Kinds::Codex(credits.count))?
            }
            Resets::Claude(resets) => {
                let open = self
                    .resetting
                    .unfinished(provider, &sign_in)
                    .and_then(|unfinished| unfinished.grant.as_ref());
                let offers = resets.offers(&source.windows, open, now);
                standing = resets.standing_for(&source.windows, now);
                (!offers.is_empty()).then_some(Kinds::Claude(offers))?
            }
        };
        Some(ResetOffer {
            provider,
            sign_in,
            home: self.read_homes[index].clone(),
            read_at: source.fetched_at?,
            kinds,
            standing,
        })
    }

    /// The button for the account in use of `provider`.
    pub(crate) fn reset_button(
        &self,
        provider: Provider,
        now: DateTime<Utc>,
    ) -> Option<ResetButton> {
        let progress = &self.resetting.progress[provider_index(provider)];
        if matches!(progress.stage, Stage::Sending) {
            return Some(ResetButton {
                label: t("Using reset…").into(),
                tooltip: None,
                busy: true,
            });
        }
        let offer = self.reset_offer(provider, now)?;
        // Said only where a press asks for that very one again.
        let is_again = self
            .resetting
            .unfinished(provider, &offer.sign_in)
            .is_some_and(|unfinished| match (&offer.kinds, &unfinished.grant) {
                (Kinds::Claude(offers), Some(grant)) => {
                    offers.iter().any(|offer| offer.grant == grant.id)
                }
                _ => true,
            });
        let (label, tooltip) = if is_again {
            (
                t("Retry"),
                t("Reset didn't finish. Retry won't use a second reset").to_string(),
            )
        } else {
            (t("Use reset"), uses_one_of(&offer.kinds))
        };
        Some(ResetButton {
            label: label.into(),
            tooltip: Some(tooltip.into()),
            busy: false,
        })
    }

    /// [`Self::reset_button`] where the account `account_id` is the one in use.
    fn account_reset_button(
        &self,
        provider: Provider,
        account_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<ResetButton> {
        let selected = self
            .account_listing(provider)
            .map_or(account_id.is_none(), |listing| {
                listing.selected.as_deref() == account_id
            });
        (selected && self.reads_home_of(provider, account_id))
            .then(|| self.reset_button(provider, now))
            .flatten()
    }

    /// Takes the button's press, and says what to ask. `None` while a question
    /// or a reset is already out.
    fn begin_reset(&mut self, provider: Provider, now: DateTime<Utc>) -> Option<ResetOffer> {
        let offer = self.reset_offer(provider, now)?;
        let progress = &mut self.resetting.progress[provider_index(provider)];
        if !matches!(progress.stage, Stage::Idle) {
            return None;
        }
        progress.stage = Stage::Asking;
        Some(offer)
    }

    /// What the account in use is called, where that is known.
    fn account_name(&self, provider: Provider) -> Option<SharedString> {
        let listing = self.account_listing(provider)?;
        let account = listing
            .accounts
            .iter()
            .find(|account| account.id == listing.selected)?;
        Some(
            account
                .identity
                .clone()
                .map_or_else(|| account.label.clone(), Into::into),
        )
    }

    /// Uses what a person confirmed, unless the numbers have since moved away
    /// from it.
    fn reset_answered(
        &mut self,
        provider: Provider,
        confirmed: Option<Confirmed>,
        cx: &mut Context<Self>,
    ) {
        let index = provider_index(provider);
        let Some(confirmed) = confirmed else {
            let progress = &mut self.resetting.progress[index];
            progress.stage = Stage::Idle;
            cx.notify();
            return;
        };
        let now = self.now(cx);
        let stands = self.reset_offer(provider, now).is_some_and(|offer| {
            let asked = confirmed.offer();
            // "1 of 2" is not a word for the last one.
            let has_it = match (&offer.kinds, confirmed.chosen()) {
                (Kinds::Claude(offers), Some(chosen)) => offers
                    .iter()
                    .any(|offer| offer.grant == chosen.grant && offer.left >= chosen.left),
                (Kinds::Codex(count), None) => {
                    matches!(&asked.kinds, Kinds::Codex(asked) if count >= asked)
                }
                _ => false,
            };
            has_it && offer.sign_in == asked.sign_in && offer.home == asked.home
        });
        let Some(cache) = self.cache.clone().filter(|_| stands) else {
            self.reset_ended(
                provider,
                &confirmed.offer().clone(),
                ResetOutcome::StaleOffer.into(),
                cx,
            );
            return;
        };
        let job = ResetJob {
            cache,
            http_client: cx.http_client(),
            executor: cx.background_executor().clone(),
            holds: self.holds.clone(),
            prompts: cx.default_global::<KeychainPrompts>().clone(),
            version: self.resetting.version.clone(),
            codex: self.resetting.codex.clone(),
        };
        // An account about to have room is not to be switched from: a switch
        // under way is called off, and none starts while this is out.
        let out = self.resetting.out.begin(provider);
        self.last_switch_attempts[index] = Some(now);
        let offer = confirmed.offer().clone();
        let lifted = self.windows_lifted_by(&confirmed);
        let work = cx.background_spawn(job.run(confirmed));
        let progress = &mut self.resetting.progress[index];
        progress.stage = Stage::Sending;
        progress.tries += 1;
        progress.task = Some(cx.spawn(async move |this, cx| {
            let ended = work.await;
            drop(out);
            let outcome = ended.outcome;
            let before = this.update(cx, |this, cx| {
                let before = this.sources[index].windows.clone();
                if outcome.spent_one() || outcome.proves() == Proves::Nothing {
                    this.refuse_reports_of(lifted, &offer.sign_in, this.now(cx));
                }
                this.reset_ended(provider, &offer, ended, cx);
                before
            });
            if let Ok(before) = before
                && provider == Provider::Codex
                && outcome == ResetOutcome::Reset
            {
                read_codex_until_it_drops(&this, &offer, before, cx).await;
            }
        }));
        cx.notify();
    }

    /// What `part`, a good read of this machine's account in use, has to say
    /// about a reset that was not heard of.
    pub(super) fn reset_news(&self, part: &Part) -> Option<(Provider, SignIn, Reading)> {
        let (provider, outcome, sign_in) = match part {
            Part::Claude {
                outcome, sign_in, ..
            } => (Provider::Claude, outcome, sign_in),
            Part::Codex {
                outcome, sign_in, ..
            } => (Provider::Codex, outcome, sign_in),
            Part::Local(..) => return None,
        };
        let Outcome::Windows(reading) = outcome else {
            return None;
        };
        if self.speaks_for_another_machine() {
            return None;
        }
        let sign_in = sign_in.clone().filter(SignIn::names_who)?;
        Some((provider, sign_in, reading.clone()))
    }

    /// Closes the attempt of the account just read where its numbers show that
    /// it is over, so that the next press is a reset of its own.
    pub(super) fn follow_open_reset(
        &mut self,
        (provider, sign_in, reading): (Provider, SignIn, Reading),
        read_at: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let Some(cache) = &self.cache else {
            return;
        };
        let ledger = Ledger::beside(&cache.file);
        let index = provider_index(provider);
        let tries = self.resetting.progress[index].tries;
        let limit_is_over = shows_no_limit(&reading, false, read_at);
        let who = sign_in.clone();
        let closing = cx.background_spawn(async move {
            ledger.close_shown_over(provider, &who, read_at, |attempt| {
                shows_over(&reading, attempt, read_at)
            })
        });
        cx.spawn(async move |this, cx| {
            let looked = match closing.await {
                Ok(looked) => looked,
                Err(error) => {
                    log::warn!("agent usage: the note of resets was not looked at: {error:#}");
                    return;
                }
            };
            this.update(cx, |this, cx| {
                let progress = &mut this.resetting.progress[index];
                // The button says what the press will do: with none open the
                // next one is new, however the last try ended.
                let is_over = match looked {
                    Looked::Closed => true,
                    Looked::NoneOpen => limit_is_over || progress.may_have_used,
                    Looked::StillOpen | Looked::Busy => false,
                };
                if is_over
                    && progress.tries == tries
                    && progress
                        .unfinished
                        .as_ref()
                        .is_some_and(|unfinished| unfinished.sign_in == sign_in)
                {
                    progress.unfinished = None;
                    progress.may_have_used = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes up how a reset ended: what is said, and what is read next.
    fn reset_ended(
        &mut self,
        provider: Provider,
        offer: &ResetOffer,
        ended: Ended,
        cx: &mut Context<Self>,
    ) {
        let index = provider_index(provider);
        let outcome = ended.outcome;
        let progress = &mut self.resetting.progress[index];
        progress.stage = Stage::Idle;
        let before = progress
            .unfinished
            .take()
            .filter(|before| before.sign_in == offer.sign_in);
        // One that may have been used is still to be heard of, whatever became
        // of this press.
        let is_open = !ended.given_up
            && outcome.proves() != Proves::Settled
            && (ended.resumed || (progress.may_have_used && before.is_some()));
        let is_offered_again = !ended.given_up && outcome.is_retryable();
        progress.unfinished = (is_offered_again || is_open).then(|| Unfinished {
            sign_in: offer.sign_in.clone(),
            grant: ended
                .grant
                .clone()
                .or_else(|| before.and_then(|before| before.grant)),
        });
        progress.may_have_used = match outcome.proves() {
            _ if ended.given_up => false,
            Proves::Settled => false,
            Proves::Nothing => true,
            // This try spent nothing, which says nothing of an earlier one of the
            // same account. Another's stays in the note alone, as over a restart.
            Proves::NotSpentNow => is_open,
        };
        // Held on where one may have been used or is being used: the numbers
        // can take a while to show it.
        let holds = outcome.spent_one()
            || ended.given_up
            || progress.may_have_used
            || matches!(
                outcome,
                ResetOutcome::TooSoon | ResetOutcome::AnotherIsOpen | ResetOutcome::Busy
            );
        self.last_switch_attempts[index] = holds.then(|| self.now(cx));
        if let Some(message) = ended.message() {
            announce(provider, message, cx);
        }
        let reads = !matches!(
            outcome,
            ResetOutcome::RateLimited
                | ResetOutcome::Busy
                | ResetOutcome::NotRecorded
                | ResetOutcome::SwitchedOff
        );
        if reads {
            self.read_after_reset(provider, offer, cx);
        }
        cx.notify();
    }

    /// Reads `provider` again. One under way was asked before the reset.
    fn read_after_reset(&mut self, provider: Provider, offer: &ResetOffer, cx: &mut Context<Self>) {
        if !self.may_poll() {
            return;
        }
        let agent = agent_of(provider);
        self.reading.retain(|reading| *reading != agent);
        match provider {
            Provider::Claude => {
                if let Some(cache) = &self.cache {
                    let home = offer.home.as_ref().unwrap_or(&cache.claude_home);
                    self.holds.forget_answer(&home.to_string_lossy());
                }
                self.resetting.claude_asked_for = true;
            }
            Provider::Codex => self.codex_generation += 1,
        }
        let plan = Plan {
            agents: vec![agent],
            full: false,
        };
        self.read(plan, true, true, cx);
        self.arm(cx);
    }

    /// Tells whoever waits on Codex's numbers that a read of them answered.
    pub(super) fn note_codex_answered(&mut self, part: &Part) {
        if matches!(part, Part::Codex { .. })
            && let Some(waiting) = self.resetting.codex_answered.take()
            && waiting.send(()).is_err()
        {
            log::debug!("agent usage: nobody waits for Codex's numbers any more");
        }
    }

    pub(super) fn is_using_reset(&self, provider: Provider) -> bool {
        matches!(
            self.resetting.progress[provider_index(provider)].stage,
            Stage::Sending
        )
    }
}

/// Whether `reading` shows that nothing more is to be heard of `attempt`: the
/// limit is lifted. Its age alone says nothing, nor do the windows of a limit
/// that only Claude's server named. That its grant has fewer uses or is gone is
/// enough for Orca (`use-claude-reset-action.ts`) and not here: the account may
/// have used that one elsewhere, and a second reset cannot be taken back.
fn shows_over(reading: &Reading, attempt: &Attempt, now: DateTime<Utc>) -> bool {
    shows_no_limit(reading, attempt.grant.is_some() && !attempt.shown_full, now)
}

/// Whether no limit stands by `reading`. `unsaid` where Claude's server was not
/// asked for its list or gave none.
fn shows_no_limit(reading: &Reading, unsaid: bool, now: DateTime<Utc>) -> bool {
    let not_full = reading.windows.iter().any(|window| {
        window.label.is_none() && matches!(window.kind, WindowKind::Session | WindowKind::Weekly)
    }) && reading.windows.iter().all(|window| window.percent < 100);
    let stands = match &reading.resets {
        Some(Resets::Claude(resets)) => resets.is_limited(&reading.windows, now),
        _ => unsaid,
    };
    not_full && !stands
}

/// Follows a Codex reset until its numbers show it: the service takes a moment.
/// The first of the reads has been asked for already.
async fn read_codex_until_it_drops(
    this: &WeakEntity<AgentUsageStore>,
    offer: &ResetOffer,
    before: Vec<UsageWindow>,
    cx: &mut AsyncApp,
) {
    for read in 1..=REREADS {
        let answered = this.update(cx, |this, _| {
            let (answered, waiting) = oneshot::channel();
            this.resetting.codex_answered = Some(answered);
            waiting
        });
        let Ok(answered) = answered else {
            return;
        };
        let given_up = async {
            cx.background_executor().timer(REREAD_TIMEOUT).await;
            false
        };
        let came = smol::future::or(async { answered.await.is_ok() }, given_up).await;
        let done = this.read_with(cx, |this, _| {
            let index = provider_index(Provider::Codex);
            this.signed_in[index].as_ref() != Some(&offer.sign_in)
                || has_dropped(&before, &this.sources[index].windows)
        });
        if !came || read == REREADS || done.unwrap_or(true) {
            return;
        }
        cx.background_executor().timer(REREAD_DELAY).await;
        let asked = this.update(cx, |this, cx| {
            this.read_after_reset(Provider::Codex, offer, cx)
        });
        if asked.is_err() {
            return;
        }
    }
}

fn announce(provider: Provider, message: &'static str, cx: &mut App) {
    struct ResetEnded;
    let agent = match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
    };
    let message = format!("{agent}: {message}");
    workspace::notifications::show_app_notification(
        workspace::notifications::NotificationId::unique::<ResetEnded>(),
        cx,
        move |cx| {
            let message = message.clone();
            cx.new(|cx| {
                workspace::notifications::simple_message_notification::MessageNotification::new(
                    message, cx,
                )
            })
        },
    );
}

/// Asks the person whether to use a reset of the account in use of `provider`,
/// and uses it on their word alone.
pub(crate) fn use_reset_of(
    store: &Entity<AgentUsageStore>,
    provider: Provider,
    window: &mut Window,
    cx: &mut App,
) {
    let asked = store.update(cx, |store, cx| {
        let now = store.now(cx);
        let offer = store.begin_reset(provider, now)?;
        cx.notify();
        Some((offer, store.account_name(provider)))
    });
    let Some((offer, account)) = asked else {
        return;
    };
    let answer = usage_reset_prompt::ask(offer, account, window, cx);
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let confirmed = answer.await;
        store
            .update(cx, |store, cx| {
                store.reset_answered(provider, confirmed, cx)
            })
            .ok();
    })
    .detach();
}

/// [`use_reset_of`] on this machine's account.
pub fn use_reset(provider: Provider, window: &mut Window, cx: &mut App) {
    let store = AgentUsageStore::global(cx);
    use_reset_of(&store, provider, window, cx);
}

/// The button that uses a reset of the account `account_id` of `provider`,
/// `None` for the CLI's own sign-in. Only the account in use has one.
pub fn reset_button(provider: Provider, account_id: Option<&str>, cx: &App) -> Option<ResetButton> {
    let store = cx.try_global::<GlobalAgentUsageStore>()?.0.read(cx);
    store.account_reset_button(provider, account_id, store.now(cx))
}

#[cfg(any(test, feature = "test-support"))]
impl AgentUsageStore {
    /// Has a made-up Codex account, signed in under `directory`, out of quota
    /// with two resets left.
    pub(crate) fn plant_reset(&mut self, directory: &std::path::Path) -> std::io::Result<()> {
        let cache = crate::usage_cache::UsageCache::under(directory);
        std::fs::create_dir_all(&cache.codex_home)?;
        std::fs::write(
            cache.codex_home.join("auth.json"),
            r#"{"tokens":{"access_token":"made-up","account_id":"made-up-account"}}"#,
        )?;
        let index = provider_index(Provider::Codex);
        self.signed_in[index] = Some(cache.sign_in(Provider::Codex, None));
        self.cache = Some(cache);
        let reading = crate::Reading {
            resets: Some(Resets::Codex(crate::usage_resets::ResetCredits {
                count: 2,
                next_expires_at: None,
            })),
            ..vec![UsageWindow {
                percent: 100,
                resets_at: None,
                label: None,
                kind: WindowKind::Session,
                short_of_full: false,
            }]
            .into()
        };
        self.sources[index].apply(crate::Outcome::Windows(reading), Utc::now());
        Ok(())
    }
}

/// [`AgentUsageStore::plant_reset`] on the app's store, for the tests of the
/// crate that draws the account cards.
#[cfg(any(test, feature = "test-support"))]
pub fn plant_reset_offer(directory: &std::path::Path, cx: &mut App) -> std::io::Result<()> {
    AgentUsageStore::global(cx).update(cx, |store, cx| {
        cx.notify();
        store.plant_reset(directory)
    })
}

#[cfg(test)]
#[path = "resetting_tests.rs"]
mod tests;
