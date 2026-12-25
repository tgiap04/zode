//! Today's estimated spend for an agent that bills an API key, which has no
//! plan quota to show. Read from the logs the token statistics read, so it
//! counts everything used on this machine and prices it from their list.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use agent_toolkit::{
    accounts::Provider,
    token_stats::{self, Cache, Spent},
};
use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use futures::{FutureExt as _, future::BoxFuture};
use util::ResultExt as _;

use crate::{Failure, Money, usage_balance::MAX_EXPONENT};

/// What one day came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiSpend {
    /// The local day this is the spend of.
    pub day: NaiveDate,
    /// In millionths of a dollar; `None` when nothing used has a price.
    pub cost: Option<Money>,
    /// Some of what was used has no price, so `cost` is a lower bound.
    pub partly_unpriced: bool,
    pub tokens: u64,
    /// The logs can be priced at all.
    pub prices_known: bool,
}

impl ApiSpend {
    pub(crate) fn of(spent: &Spent, day: NaiveDate) -> Self {
        let tokens = spent.tokens.total();
        // A figure of nothing for a model without a price would read as free.
        let cost = (tokens > spent.unpriced).then(|| Money {
            minor: micro_dollars(spent.cost),
            exponent: MAX_EXPONENT,
            currency: "USD".into(),
        });
        Self {
            day,
            partly_unpriced: cost.is_some() && spent.unpriced > 0,
            cost,
            tokens,
            prices_known: true,
        }
    }
}

/// The token statistics price in floating-point dollars, being an estimate
/// from a list; from here on it is a whole number.
fn micro_dollars(dollars: f64) -> i64 {
    if dollars.is_finite() && dollars > 0.0 {
        // Something was spent, so never nothing: that reads as under a cent.
        (dollars * 1_000_000.0).round().max(1.0) as i64
    } else {
        0
    }
}

/// What of `previous` stays beside `failure`: an API-key sign-in keeps the
/// same day's figure while a new one is read.
pub(crate) fn kept(
    previous: Option<ApiSpend>,
    failure: &Failure,
    today: NaiveDate,
) -> Option<ApiSpend> {
    previous.filter(|previous| failure.api_key_billing && previous.day == today)
}

/// The day `now` falls on where the user is.
pub(crate) fn day_of<Zone: TimeZone>(now: DateTime<Utc>, zone: &Zone) -> NaiveDate {
    now.with_timezone(zone).date_naive()
}

/// When that day began.
pub(crate) fn start_of_day<Zone: TimeZone>(now: DateTime<Utc>, zone: &Zone) -> DateTime<Utc> {
    let midnight = day_of(now, zone).and_time(NaiveTime::MIN);
    // Where the clocks jump over midnight the day begins an hour on.
    [midnight, midnight + TimeDelta::hours(1)]
        .into_iter()
        .find_map(|at| zone.from_local_datetime(&at).earliest())
        .map_or(now, |at| at.with_timezone(&Utc))
}

/// Reads what a provider spent since an instant. Blocking work: it is polled
/// on a background thread.
pub(crate) type SpendReader =
    Arc<dyn Fn(Provider, DateTime<Utc>) -> BoxFuture<'static, Spent> + Send + Sync>;

/// From the logs of this machine, through the cache the usage page keeps, so
/// that only what changed is read again. Blocking.
fn read_logs(asked: u64, provider: Provider, since: DateTime<Utc>) -> Spent {
    let [claude, codex] = SCAN.answer(asked, since, || {
        let file = token_stats::cache_file();
        let cache = refreshed(&file, &token_stats::default_roots());
        [Provider::Claude, Provider::Codex].map(|provider| cache.spent_today(provider, since))
    });
    match provider {
        Provider::Claude => claude,
        Provider::Codex => codex,
    }
}

/// The statistics cache at `file`, brought up to date with `roots`.
fn refreshed(file: &Path, roots: &[(Provider, PathBuf)]) -> Cache {
    // Only a shortcut: an unreadable one is made again.
    let mut cache: Cache = agent_toolkit::store::load(file)
        .log_err()
        .unwrap_or_default();
    if cache.refresh(roots, SystemTime::now()) {
        agent_toolkit::store::save(file, &cache).log_err();
    }
    cache
}

/// What the last reading of the logs found, for those who asked while it was
/// being made.
#[derive(Default)]
struct SharedScan {
    finished: AtomicU64,
    last: Mutex<Option<(DateTime<Utc>, [Spent; 2])>>,
}

impl SharedScan {
    fn asked(&self) -> u64 {
        self.finished.load(Ordering::SeqCst)
    }

    /// Both providers' spend since `since`, from `scan` unless one has finished
    /// since `asked`.
    fn answer(
        &self,
        asked: u64,
        since: DateTime<Utc>,
        scan: impl FnOnce() -> [Spent; 2],
    ) -> [Spent; 2] {
        // Held over the scan, so that whoever asks meanwhile waits for it.
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if self.asked() > asked
            && let Some((scanned_since, spent)) = last.as_ref()
            && *scanned_since == since
        {
            return spent.clone();
        }
        let spent = scan();
        *last = Some((since, spent.clone()));
        self.finished.fetch_add(1, Ordering::SeqCst);
        spent
    }
}

/// The app's: one reading of the logs serves every store and both providers.
static SCAN: SharedScan = SharedScan {
    finished: AtomicU64::new(0),
    last: Mutex::new(None),
};

/// The store's side of the reads: who reads, and which are still out.
pub(crate) struct SpendReads {
    pub(crate) reader: SpendReader,
    /// By provider, in [`Provider::ALL`]'s order. One read of each at a time:
    /// a first scan of a long history can outlast many polls.
    pub(crate) in_flight: [bool; 2],
}

impl Default for SpendReads {
    fn default() -> Self {
        Self {
            reader: Arc::new(|provider, since| {
                // Taken now, not when first polled: the two are asked for at
                // once.
                let asked = SCAN.asked();
                async move {
                    // A test reads none of the user's logs.
                    if cfg!(test) {
                        return Spent::default();
                    }
                    read_logs(asked, provider, since)
                }
                .boxed()
            }),
            in_flight: [false; 2],
        }
    }
}

#[cfg(test)]
#[path = "api_spend_tests.rs"]
mod tests;
