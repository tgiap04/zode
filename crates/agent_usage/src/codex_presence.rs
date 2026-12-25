//! The looks into a config home under way, one a home. A home on a network that
//! has stalled holds the thread looking at it, and would hold one more with
//! every read.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
};

use futures::future::{FutureExt as _, Shared};
use gpui::{BackgroundExecutor, Task};

use crate::codex_auth::Presence;

type Running<Seen> = HashMap<PathBuf, Shared<Task<Seen>>>;

/// Looks that each end in a `Seen`.
pub(crate) struct Looks<Seen = Presence>(Arc<Mutex<Running<Seen>>>);

impl<Seen> Clone for Looks<Seen> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<Seen> Default for Looks<Seen> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl Looks<Presence> {
    /// The looks for a sign-in file of every read of this app. A test gets its
    /// own, as its tasks end with its executor.
    pub(crate) fn of_the_app() -> Self {
        static APP: LazyLock<Looks> = LazyLock::new(Looks::default);
        if cfg!(test) {
            Self::default()
        } else {
            APP.clone()
        }
    }
}

impl<Seen: Clone + Send + Sync + 'static> Looks<Seen> {
    fn running(&self) -> MutexGuard<'_, Running<Seen>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The look at `home` under way, or else the one `start` makes. It runs on
    /// whether or not anyone still waits for it.
    pub(crate) fn join<Look>(
        &self,
        home: &Path,
        executor: &BackgroundExecutor,
        start: impl FnOnce() -> Look,
    ) -> Shared<Task<Seen>>
    where
        Look: Future<Output = Seen> + Send + 'static,
    {
        // Held until the look is noted, so that it cannot end before that.
        let mut running = self.running();
        if let Some(look) = running.get(home) {
            return look.clone();
        }
        let look = start();
        let task = executor
            .spawn({
                let looks = self.clone();
                let home = home.to_path_buf();
                async move {
                    let seen = look.await;
                    looks.running().remove(&home);
                    seen
                }
            })
            .shared();
        running.insert(home.to_path_buf(), task.clone());
        task
    }
}
