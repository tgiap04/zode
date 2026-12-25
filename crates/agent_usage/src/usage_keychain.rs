//! Claude Code's keychain items, and which of them were not given, so that no
//! automatic read raises the keychain's prompt for one of those again.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use agent_toolkit::accounts::Provider;
use gpui::{BackgroundExecutor, Global};
use zeroize::Zeroizing;

use crate::{usage_cli, usage_keyring::SECURITY, usage_sign_in::identity};

/// The items left unanswered, by the account's home, `None` for the CLI's own,
/// each with who was signed in then.
type Unanswered = HashMap<Option<PathBuf>, Option<String>>;

/// One for the app: the poll, the look for an account with room and the switch
/// all read the same keychain items.
#[derive(Clone, Default)]
pub(crate) struct KeychainPrompts {
    unanswered: Arc<Mutex<Unanswered>>,
    /// Other tools' entries nobody answered for, by service and account.
    left: Arc<Mutex<HashSet<(&'static str, &'static str)>>>,
    /// Answers in `security`'s place.
    #[cfg(test)]
    stand_in: Option<StandIn>,
}

#[cfg(test)]
type StandIn = Arc<
    dyn Fn(String) -> futures::future::BoxFuture<'static, (Option<i32>, Vec<u8>)> + Send + Sync,
>;

impl Global for KeychainPrompts {}

impl KeychainPrompts {
    /// Runs `read` of the sign-in of the account at `home`, `None` for the
    /// CLI's own, or gives `None` where it was left unanswered before.
    pub(crate) async fn ask<Answer, Reading: Future<Output = Answer>>(
        &self,
        home: Option<&Path>,
        own_home: &Path,
        executor: &BackgroundExecutor,
        read: impl FnOnce() -> Reading,
        unanswered: impl FnOnce(&Answer) -> bool,
    ) -> Option<Answer> {
        let signed_in_at = home.unwrap_or(own_home).to_path_buf();
        let moved = crate::usage_parts::machine_variable(Provider::Claude.home_variable());
        // Asked before the read, so that a `/login` while the prompt stands
        // lets the next one through.
        let who = executor
            .spawn(async move { identity(Provider::Claude, &signed_in_at, moved.as_deref()) })
            .await;
        let item = home.map(Path::to_path_buf);
        // A state file caught half written names nobody, which is not somebody
        // else having signed in.
        let is_held = self
            .items()
            .get(&item)
            .is_some_and(|left_by| who.is_none() || *left_by == who);
        if is_held {
            return None;
        }
        let answer = read().await;
        if unanswered(&answer) {
            self.items().insert(item, who);
        } else {
            self.items().remove(&item);
        }
        Some(answer)
    }

    /// What `security` exits with and prints for the generic password under
    /// `service`. No exit code where it did not run, which off macOS is always.
    pub(crate) async fn security(
        &self,
        executor: &BackgroundExecutor,
        service: String,
    ) -> (Option<i32>, Zeroizing<Vec<u8>>) {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            let (code, stdout) = stand_in(service).await;
            return (code, Zeroizing::new(stdout));
        }
        // Never run by a test: the keychain is the person's own.
        if !(crate::usage_parts::READS_THIS_MACHINE && cfg!(target_os = "macos")) {
            return (None, Zeroizing::new(Vec::new()));
        }
        executor
            .spawn(async move {
                let output = usage_cli::neutral_command(Path::new(SECURITY))
                    .args(["find-generic-password", "-s", &service, "-w"])
                    // A read given up on must not leave it waiting for ever.
                    .kill_on_drop(true)
                    .output()
                    .await;
                match output {
                    Ok(output) => (output.status.code(), Zeroizing::new(output.stdout)),
                    Err(error) => {
                        log::warn!("claude usage: the keychain could not be asked: {error}");
                        (None, Zeroizing::new(Vec::new()))
                    }
                }
            })
            .await
    }

    /// A stand-in that exits with `exit` whatever it is asked, or never answers
    /// for `None`, and the services it was asked for.
    #[cfg(test)]
    pub(crate) fn stand_in(exit: Option<i32>) -> (Self, Arc<Mutex<Vec<String>>>) {
        use futures::FutureExt as _;

        let asked = Arc::new(Mutex::new(Vec::new()));
        let told = asked.clone();
        let stand_in: StandIn = Arc::new(move |service| {
            told.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(service);
            match exit {
                Some(code) => futures::future::ready((Some(code), Vec::new())).boxed(),
                None => futures::future::pending().boxed(),
            }
        });
        let prompts = Self {
            stand_in: Some(stand_in),
            ..Self::default()
        };
        (prompts, asked)
    }

    /// A person asked, so the next read may prompt them.
    pub(crate) fn clear(&self) {
        self.items().clear();
        self.left().clear();
    }

    /// Notes that another tool's entry was not given.
    pub(crate) fn leave(&self, service: &'static str, account: &'static str) {
        self.left().insert((service, account));
    }

    pub(crate) fn is_left(&self, service: &'static str, account: &'static str) -> bool {
        self.left().contains(&(service, account))
    }

    fn left(&self) -> MutexGuard<'_, HashSet<(&'static str, &'static str)>> {
        self.left.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn items(&self) -> MutexGuard<'_, Unanswered> {
        self.unanswered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_in(home: &Path, email: &str) {
        std::fs::write(
            home.join(".claude.json"),
            format!(r#"{{"oauthAccount":{{"emailAddress":"{email}"}}}}"#),
        )
        .unwrap();
    }

    #[gpui::test]
    async fn an_unanswered_item_is_left_alone_until_its_sign_in_changes(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        sign_in(home, "alexandra@example.com");
        let executor = cx.background_executor.clone();
        let prompts = KeychainPrompts::default();
        // Whether the item was asked, by a read that nobody answered.
        let asked = async |account: Option<&Path>| {
            prompts
                .ask(
                    account,
                    home,
                    &executor,
                    || futures::future::ready(()),
                    |_| true,
                )
                .await
                .is_some()
        };

        assert!(asked(None).await);
        assert!(!asked(None).await, "asked again with nobody there");
        assert!(asked(Some(home)).await, "another item is another prompt");

        sign_in(home, "robin@example.com");
        assert!(asked(None).await, "signed in again since");
        assert!(!asked(None).await);

        prompts.clear();
        assert!(asked(None).await, "a person asked");
    }

    #[gpui::test]
    async fn a_state_file_caught_half_written_lets_no_prompt_through(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        sign_in(home, "alexandra@example.com");
        let executor = cx.background_executor.clone();
        let prompts = KeychainPrompts::default();
        let asked = async || {
            prompts
                .ask(
                    None,
                    home,
                    &executor,
                    || futures::future::ready(()),
                    |_| true,
                )
                .await
                .is_some()
        };
        assert!(asked().await);

        std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"#).unwrap();
        assert!(!asked().await, "it names nobody, which is not someone else");

        sign_in(home, "alexandra@example.com");
        assert!(
            !asked().await,
            "the same sign-in as when it was left unanswered"
        );
    }
}
