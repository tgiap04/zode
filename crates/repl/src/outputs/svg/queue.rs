//! One SVG is read or drawn at a time in the whole app, so that what bounds the
//! memory of one bounds that of all of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::future::{self, Either};
use futures::lock::Mutex;
use gpui::{App, BackgroundExecutor, Global};

use crate::outputs::limits::IMAGE_BUDGET;

/// The checks let through what takes a few seconds.
pub(super) const MAX_DURATION: Duration = Duration::from_secs(10);

#[derive(Clone, Default)]
pub(super) struct SvgQueue {
    turn: Arc<Mutex<()>>,
    pub(super) budget: Arc<PixelBudget>,
}

impl Global for SvgQueue {}

impl SvgQueue {
    pub(super) fn of_app(cx: &mut App) -> Self {
        cx.default_global::<Self>().clone()
    }

    #[cfg(test)]
    pub(super) fn with_budget(bytes: u64) -> Self {
        Self {
            budget: Arc::new(PixelBudget {
                free: AtomicU64::new(bytes),
            }),
            ..Self::default()
        }
    }

    /// Runs `job` in the background when all that came before it have ended.
    /// `None` for one that takes too long. What draws an SVG cannot be stopped
    /// from outside: its thread goes on, and it keeps the turn until it ends, as
    /// it also keeps its memory.
    pub(super) async fn run<T: Send + Unpin + 'static>(
        self,
        executor: BackgroundExecutor,
        job: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let turn = self.turn.lock_owned().await;
        let running = executor.spawn(async move {
            let result = job.await;
            drop(turn);
            result
        });
        match future::select(running, executor.timer(MAX_DURATION)).await {
            Either::Left((result, _)) => Some(result),
            Either::Right(((), running)) => {
                running.detach();
                None
            }
        }
    }
}

/// The pixels of all SVGs that are on screen or could be scrolled to. The
/// length of their text says nothing about these, whoever sent it.
pub(super) struct PixelBudget {
    free: AtomicU64,
}

impl Default for PixelBudget {
    fn default() -> Self {
        Self {
            free: AtomicU64::new(IMAGE_BUDGET),
        }
    }
}

impl PixelBudget {
    /// `None` where there is no room for a canvas of this size.
    pub(super) fn take(self: &Arc<Self>, (width, height): (u32, u32)) -> Option<Charge> {
        let bytes = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4);
        self.free
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |free| {
                free.checked_sub(bytes)
            })
            .ok()?;
        Some(Charge {
            budget: self.clone(),
            bytes,
        })
    }
}

/// Room for the pixels of one SVG, given back when it is dropped.
pub(super) struct Charge {
    budget: Arc<PixelBudget>,
    bytes: u64,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.budget.free.fetch_add(self.bytes, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
