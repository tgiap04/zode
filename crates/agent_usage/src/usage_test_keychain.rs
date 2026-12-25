//! The memory double of the system's credential store, and of the key-value
//! store that notes what was saved in it.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use anyhow::{Result, anyhow};
use credentials_provider::CredentialsProvider;
use futures::channel::oneshot;
use gpui::{AsyncApp, TestAppContext};
use zode_credentials_provider::ZodeCredentialsProvider;

#[derive(Default)]
pub(crate) struct MemoryKeychain {
    items: Mutex<BTreeMap<String, (String, Vec<u8>)>>,
    /// Every read fails, as with a locked keychain.
    pub(crate) locked: AtomicBool,
    /// Every read answers that there is nothing, as macOS does when its prompt
    /// is cancelled.
    pub(crate) unanswered: AtomicBool,
    /// How many reads were asked of it.
    pub(crate) reads: AtomicUsize,
    /// A write, or a delete, of an entry whose address ends so is refused.
    refused_writes: Mutex<Option<String>>,
    refused_deletes: Mutex<Option<String>>,
    /// The next write of an entry whose address ends so waits to be let go.
    pause: Mutex<Option<(String, oneshot::Receiver<()>)>>,
    /// The next call that matches never answers, as where Zode is closed there.
    hang: Mutex<Option<(Hang, String)>>,
}

/// Where a run of Zode is cut off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hang {
    BeforeWrite,
    AfterWrite,
    BeforeDelete,
    AfterDelete,
}

impl MemoryKeychain {
    /// A new one, stood in for the system's, with an empty key-value store.
    pub(crate) fn install(cx: &mut TestAppContext) -> Arc<Self> {
        let keychain = Arc::new(Self::default());
        let provider = keychain.clone();
        cx.update(|cx| {
            cx.set_global(ZodeCredentialsProvider(provider));
            cx.set_global(db::AppDatabase::test_new());
        });
        keychain
    }

    pub(crate) fn urls(&self) -> Vec<String> {
        self.items.lock().unwrap().keys().cloned().collect()
    }

    pub(crate) fn largest_item(&self) -> usize {
        let items = self.items.lock().unwrap();
        items
            .values()
            .map(|(_, secret)| secret.len())
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn refuse_writes(&self, ending: Option<&str>) {
        *self.refused_writes.lock().unwrap() = ending.map(str::to_string);
    }

    pub(crate) fn refuse_deletes(&self, ending: Option<&str>) {
        *self.refused_deletes.lock().unwrap() = ending.map(str::to_string);
    }

    /// Holds the next write of an entry whose address ends with `ending` until
    /// the sender is used or dropped.
    pub(crate) fn pause_write(&self, ending: &str) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        *self.pause.lock().unwrap() = Some((ending.to_string(), receiver));
        sender
    }

    /// Never answers the next call at `point` for an entry whose address ends
    /// with `ending`, until the caller is dropped.
    pub(crate) fn hang_at(&self, point: Hang, ending: &str) {
        *self.hang.lock().unwrap() = Some((point, ending.to_string()));
    }

    /// Whether what [`Self::hang_at`] waits for has been reached.
    pub(crate) fn hung(&self) -> bool {
        self.hang.lock().unwrap().is_none()
    }

    async fn reach(&self, point: Hang, url: &str) {
        let hangs = self
            .hang
            .lock()
            .unwrap()
            .take_if(|(at, ending)| *at == point && url.ends_with(ending.as_str()))
            .is_some();
        if hangs {
            futures::future::pending::<()>().await;
        }
    }

    /// Changes what is held under an address ending with `ending`, as something
    /// outside Zode would. `None` takes the entry away.
    pub(crate) fn tamper(&self, ending: &str, value: Option<&[u8]>) {
        let mut items = self.items.lock().unwrap();
        let url = items
            .keys()
            .find(|url| url.ends_with(ending))
            .cloned()
            .unwrap_or_else(|| panic!("no entry ends with {ending}"));
        match value {
            Some(value) => {
                if let Some(item) = items.get_mut(&url) {
                    item.1 = value.to_vec();
                }
            }
            None => {
                items.remove(&url);
            }
        }
    }
}

fn refuses(rule: &Mutex<Option<String>>, url: &str) -> bool {
    rule.lock()
        .unwrap()
        .as_deref()
        .is_some_and(|ending| url.ends_with(ending))
}

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + 'a>>;

impl CredentialsProvider for MemoryKeychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Answer<'a, Option<(String, Vec<u8>)>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.locked.load(Ordering::SeqCst) {
                return Err(anyhow!("the keychain is locked"));
            }
            if self.unanswered.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(self.items.lock().unwrap().get(url).cloned())
        })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let paused = {
                let mut pause = self.pause.lock().unwrap();
                match pause.as_ref() {
                    Some((ending, _)) if url.ends_with(ending.as_str()) => pause.take(),
                    _ => None,
                }
            };
            if let Some((_, released)) = paused {
                released.await.ok();
            }
            if self.locked.load(Ordering::SeqCst) || refuses(&self.refused_writes, url) {
                return Err(anyhow!("the keychain refused the write"));
            }
            self.reach(Hang::BeforeWrite, url).await;
            self.items
                .lock()
                .unwrap()
                .insert(url.to_string(), (username.to_string(), password.to_vec()));
            self.reach(Hang::AfterWrite, url).await;
            Ok(())
        })
    }

    fn delete_credentials<'a>(&'a self, url: &'a str, _: &'a AsyncApp) -> Answer<'a, ()> {
        Box::pin(async move {
            if self.locked.load(Ordering::SeqCst) || refuses(&self.refused_deletes, url) {
                return Err(anyhow!("the keychain refused the delete"));
            }
            self.reach(Hang::BeforeDelete, url).await;
            self.items.lock().unwrap().remove(url);
            self.reach(Hang::AfterDelete, url).await;
            Ok(())
        })
    }
}
