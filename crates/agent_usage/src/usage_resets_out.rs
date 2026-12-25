//! Which providers have had a reset confirmed, for the switches: one is not
//! made away from an account that is about to have room. A switch takes note
//! before it asks the other accounts, and looks again before it moves.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use agent_toolkit::accounts::Provider;

use crate::usage_store::provider_index;

/// The resets confirmed and those that have ended, of one provider.
#[derive(Default)]
struct Counts {
    begun: AtomicU64,
    ended: AtomicU64,
}

/// The resets of the app. In the order of [`Provider::ALL`].
#[derive(Clone, Default)]
pub(crate) struct ResetsOut(Arc<[Counts; 2]>);

/// One reset that is out, until this is dropped, however its task ends.
pub(crate) struct ResetOut {
    resets: ResetsOut,
    index: usize,
}

impl Drop for ResetOut {
    fn drop(&mut self) {
        self.resets.0[self.index]
            .ended
            .fetch_add(1, Ordering::SeqCst);
    }
}

/// What had been confirmed when a switch set out.
#[derive(Clone, Default)]
pub(crate) struct Since {
    resets: ResetsOut,
    begun: [u64; 2],
}

impl ResetsOut {
    pub(crate) fn begin(&self, provider: Provider) -> ResetOut {
        let index = provider_index(provider);
        self.0[index].begun.fetch_add(1, Ordering::SeqCst);
        ResetOut {
            resets: self.clone(),
            index,
        }
    }

    pub(crate) fn since(&self) -> Since {
        Since {
            resets: self.clone(),
            begun: std::array::from_fn(|index| self.0[index].begun.load(Ordering::SeqCst)),
        }
    }
}

impl Since {
    /// Whether no reset of `provider` was out then or has been since.
    pub(crate) fn is_clear(&self, provider: Provider) -> bool {
        let index = provider_index(provider);
        let counts = &self.resets.0[index];
        counts.begun.load(Ordering::SeqCst) == self.begun[index]
            && counts.ended.load(Ordering::SeqCst) == self.begun[index]
    }
}
