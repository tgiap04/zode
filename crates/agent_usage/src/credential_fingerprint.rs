//! Whether a CLI's sign-in file changed since the last read, from its size and
//! the time it was written. The contents are never read for this.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

use agent_toolkit::accounts::Provider;
use futures::future::Shared;
use gpui::{BackgroundExecutor, Task};

use crate::{codex_presence::Looks, usage_sign_in::SignIn};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    modified: Option<SystemTime>,
}

/// `None` where there is no file to be told anything of.
fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(Fingerprint {
        size: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

struct Watched {
    provider: Provider,
    file: PathBuf,
    seen: Option<Fingerprint>,
    /// A look at it is out, which a home that hangs never ends.
    looking: bool,
}

/// The sign-in file of `provider` under `home`.
fn sign_in_file(provider: Provider, home: &Path) -> PathBuf {
    home.join(match provider {
        Provider::Claude => ".credentials.json",
        Provider::Codex => "auth.json",
    })
}

/// The sign-in files of the last reads, and what they looked like then.
#[derive(Clone, Default)]
pub(crate) struct CredentialWatch {
    watched: Arc<Mutex<Vec<Watched>>>,
    looks: Looks<Option<SignIn>>,
}

impl CredentialWatch {
    /// The look into `home` under way for `provider`, or else the one `start`
    /// makes. It ends in who is signed in there.
    pub(crate) fn join_look<Look>(
        &self,
        provider: Provider,
        home: &Path,
        executor: &BackgroundExecutor,
        start: impl FnOnce() -> Look,
    ) -> Shared<Task<Option<SignIn>>>
    where
        Look: Future<Output = Option<SignIn>> + Send + 'static,
    {
        self.looks
            .join(&sign_in_file(provider, home), executor, start)
    }

    fn watched(&self) -> MutexGuard<'_, Vec<Watched>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes the sign-in file under `home` as it is before a read of it.
    pub(crate) fn record(&self, provider: Provider, home: &Path) {
        let file = sign_in_file(provider, home);
        let seen = fingerprint(&file);
        let mut watched = self.watched();
        watched.retain(|known| known.provider != provider);
        watched.push(Watched {
            provider,
            file,
            seen,
            looking: false,
        });
    }

    /// Those of `providers` whose file is there and is not as the last read
    /// found it. Said until a read has used it: one under way may have taken
    /// the sign-in from before.
    pub(crate) fn changed(&self, providers: &[Provider]) -> Vec<Provider> {
        self.changed_through(providers, fingerprint)
    }

    /// The files are looked at with nothing locked, and none twice at once.
    fn changed_through(
        &self,
        providers: &[Provider],
        look: impl Fn(&Path) -> Option<Fingerprint>,
    ) -> Vec<Provider> {
        let due: Vec<_> = self
            .watched()
            .iter_mut()
            .filter(|known| providers.contains(&known.provider) && !known.looking)
            .map(|known| {
                known.looking = true;
                (known.provider, known.file.clone())
            })
            .collect();
        due.into_iter()
            .filter(|(provider, file)| {
                let now = look(file);
                let mut watched = self.watched();
                let Some(known) = watched
                    .iter_mut()
                    .find(|known| known.provider == *provider && known.file == *file)
                else {
                    return false;
                };
                known.looking = false;
                now.is_some() && now != known.seen
            })
            .map(|(provider, _)| provider)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [Provider; 2] = [Provider::Claude, Provider::Codex];

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("a temp file");
    }

    #[test]
    fn a_rewritten_sign_in_is_noticed_until_a_read_has_used_it() {
        let home = tempfile::tempdir().expect("a temp dir");
        for (provider, file) in [
            (Provider::Claude, ".credentials.json"),
            (Provider::Codex, "auth.json"),
        ] {
            let watch = CredentialWatch::default();
            write(&home.path().join(file), "made-up");
            watch.record(provider, home.path());
            assert_eq!(watch.changed(&BOTH), []);

            write(&home.path().join(file), "made-up, and longer");
            assert_eq!(watch.changed(&BOTH), [provider]);
            assert_eq!(watch.changed(&BOTH), [provider], "no read has used it");
            watch.record(provider, home.path());
            assert_eq!(watch.changed(&BOTH), []);
        }
    }

    /// M3: a look at a home that hangs holds nothing that a read needs, and is
    /// not made a second time while it is out.
    #[test]
    fn a_file_being_looked_at_holds_no_lock_and_is_not_looked_at_twice() {
        let home = tempfile::tempdir().expect("a temp dir");
        let watch = CredentialWatch::default();
        write(&home.path().join("auth.json"), "made-up");
        watch.record(Provider::Codex, home.path());
        let looks = std::cell::Cell::new(0);

        watch.changed_through(&BOTH, |_| {
            looks.set(looks.get() + 1);
            assert!(watch.watched.try_lock().is_ok(), "the list is still locked");
            watch.changed_through(&BOTH, |_| panic!("looked at while a look is out"));
            None
        });

        assert_eq!(looks.get(), 1);
        watch.changed_through(&BOTH, |_| {
            looks.set(looks.get() + 1);
            None
        });
        assert_eq!(looks.get(), 2, "over, so it is looked at again");
    }

    #[test]
    fn a_sign_in_written_where_there_was_none_is_noticed() {
        let home = tempfile::tempdir().expect("a temp dir");
        let watch = CredentialWatch::default();
        watch.record(Provider::Claude, home.path());
        assert_eq!(watch.changed(&BOTH), [], "still none");
        write(&home.path().join(".credentials.json"), "made-up");
        assert_eq!(watch.changed(&BOTH), [Provider::Claude]);
    }

    #[test]
    fn a_sign_in_taken_away_and_one_nobody_asked_about_say_nothing() {
        let home = tempfile::tempdir().expect("a temp dir");
        let file = home.path().join(".credentials.json");
        let watch = CredentialWatch::default();
        write(&file, "made-up");
        watch.record(Provider::Claude, home.path());

        write(&file, "made-up, and longer");
        assert_eq!(watch.changed(&[Provider::Codex]), []);
        assert_eq!(watch.changed(&BOTH), [Provider::Claude], "kept for later");

        std::fs::remove_file(&file).expect("a temp file");
        assert_eq!(watch.changed(&BOTH), []);
    }
}
