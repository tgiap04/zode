use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use anyhow::Result;
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{App, AsyncApp, Global};
use release_channel::ReleaseChannel;

/// An environment variable whose presence indicates that the system keychain
/// should be used in development.
///
/// By default, running Zode in development uses the development credentials
/// provider. Setting this environment variable allows you to interact with the
/// system keychain (for instance, if you need to test something).
///
/// Only works in development. Setting this environment variable in other
/// release channels is a no-op.
static ZODE_DEVELOPMENT_USE_KEYCHAIN: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("ZODE_DEVELOPMENT_USE_KEYCHAIN").is_ok_and(|value| !value.is_empty())
});

pub struct ZodeCredentialsProvider(pub Arc<dyn CredentialsProvider>);

impl Global for ZodeCredentialsProvider {}

/// Returns the global [`CredentialsProvider`].
pub fn init_global(cx: &mut App) {
    // The `CredentialsProvider` trait has `Send + Sync` bounds on it, so it
    // seems like this is a false positive from Clippy.
    #[allow(clippy::arc_with_non_send_sync)]
    let provider = new(cx);
    cx.set_global(ZodeCredentialsProvider(provider));
}

pub fn global(cx: &App) -> Arc<dyn CredentialsProvider> {
    cx.try_global::<ZodeCredentialsProvider>()
        .map(|provider| provider.0.clone())
        .unwrap_or_else(|| new(cx))
}

/// Whether what is saved here lies as plain text in a file of the config
/// folder, `development_credentials`, rather than in the system keychain.
pub fn keeps_credentials_in_plain_file(cx: &App) -> bool {
    match ReleaseChannel::try_global(cx) {
        Some(ReleaseChannel::Dev) => {
            // In development we default to using the development
            // credentials provider to avoid getting spammed by relentless
            // keychain access prompts.
            //
            // However, if the `ZODE_DEVELOPMENT_USE_KEYCHAIN` environment
            // variable is set, we will use the actual keychain.
            !*ZODE_DEVELOPMENT_USE_KEYCHAIN
        }
        Some(ReleaseChannel::Nightly | ReleaseChannel::Preview | ReleaseChannel::Stable) | None => {
            false
        }
    }
}

fn new(cx: &App) -> Arc<dyn CredentialsProvider> {
    if keeps_credentials_in_plain_file(cx) {
        Arc::new(DevelopmentCredentialsProvider::new())
    } else {
        Arc::new(KeychainCredentialsProvider)
    }
}

/// A credentials provider that stores credentials in the system keychain.
struct KeychainCredentialsProvider;

impl CredentialsProvider for KeychainCredentialsProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move { cx.update(|cx| cx.read_credentials(url)).await }.boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            cx.update(move |cx| cx.write_credentials(url, username, password))
                .await
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move { cx.update(move |cx| cx.delete_credentials(url)).await }.boxed_local()
    }

    // The secret service keeps an item per url and username, so the trait's
    // read-by-url-then-check would see only the first account's item.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_credentials_for_user<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>>> + 'a>> {
        async move {
            cx.update(move |cx| cx.read_credentials_for_user(url, username))
                .await
        }
        .boxed_local()
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn delete_credentials_for_user<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            cx.update(move |cx| cx.delete_credentials_for_user(url, username))
                .await
        }
        .boxed_local()
    }
}

/// A credentials provider that stores credentials in a local file.
///
/// This MUST only be used in development, as this is not a secure way of storing
/// credentials on user machines.
///
/// Its existence is purely to work around the annoyance of having to constantly
/// re-allow access to the system keychain when developing Zode.
struct DevelopmentCredentialsProvider {
    path: PathBuf,
}

impl DevelopmentCredentialsProvider {
    fn new() -> Self {
        let path = paths::config_dir().join("development_credentials");

        Self { path }
    }

    fn load_credentials(&self) -> Result<HashMap<String, (String, Vec<u8>)>> {
        let json = std::fs::read(&self.path)?;
        let credentials: HashMap<String, (String, Vec<u8>)> = serde_json::from_slice(&json)?;

        Ok(credentials)
    }

    fn save_credentials(&self, credentials: &HashMap<String, (String, Vec<u8>)>) -> Result<()> {
        let json = serde_json::to_string(credentials)?;
        std::fs::write(&self.path, json)?;

        Ok(())
    }

    fn remove_credentials(&self, url: &str) -> Result<()> {
        let mut credentials = match self.load_credentials() {
            Ok(credentials) => credentials,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        credentials.remove(url);

        self.save_credentials(&credentials)
    }
}

impl CredentialsProvider for DevelopmentCredentialsProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move {
            Ok(self
                .load_credentials()
                .unwrap_or_default()
                .get(url)
                .cloned())
        }
        .boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            let mut credentials = self.load_credentials().unwrap_or_default();
            credentials.insert(url.to_string(), (username.to_string(), password.to_vec()));

            self.save_credentials(&credentials)
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move { self.remove_credentials(url) }.boxed_local()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider_in(directory: &std::path::Path) -> DevelopmentCredentialsProvider {
        DevelopmentCredentialsProvider {
            path: directory.join("development_credentials"),
        }
    }

    fn scratch_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "zode-credentials-provider-{name}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("the scratch directory can be made");
        directory
    }

    #[test]
    fn deleting_from_a_provider_that_never_stored_anything_succeeds() {
        let directory = scratch_directory("never-stored");
        let provider = provider_in(&directory);

        let first = provider.remove_credentials("zode://test");
        let second = provider.remove_credentials("zode://test");
        std::fs::remove_dir_all(&directory).expect("the scratch directory can be removed");

        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
    }

    #[test]
    fn deleting_twice_keeps_the_other_entries() {
        let directory = scratch_directory("twice");
        let provider = provider_in(&directory);
        let mut stored = HashMap::new();
        stored.insert("zode://kept".to_string(), ("user".to_string(), vec![1, 2]));
        stored.insert("zode://gone".to_string(), ("user".to_string(), vec![3, 4]));
        provider
            .save_credentials(&stored)
            .expect("the scratch file can be written");

        let first = provider.remove_credentials("zode://gone");
        let second = provider.remove_credentials("zode://gone");
        let remaining = provider.load_credentials();
        std::fs::remove_dir_all(&directory).expect("the scratch directory can be removed");

        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        let remaining = remaining.expect("the scratch file can be read");
        assert_eq!(remaining.len(), 1);
        assert!(remaining.contains_key("zode://kept"));
    }
}
