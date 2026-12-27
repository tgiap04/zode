//! A connection's secret in the keychain, tied to the server it was saved for.
//!
//! The entry records that server's origin where a user name would go, so
//! editing a saved address can never send the secret somewhere else.

use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;
use i18n::t;

use crate::connection::{Connection, Secret, origin_of};
use crate::error::{TrackerError, TrackerResult, shorten_message};

/// The keychain entry of a connection.
pub fn keychain_url(connection_id: &str) -> String {
    format!("zode-issue-tracker://{connection_id}")
}

pub async fn write_secret(
    credentials: &dyn CredentialsProvider,
    connection: &Connection,
    secret: &Secret,
    cx: &AsyncApp,
) -> TrackerResult<()> {
    let url = keychain_url(&connection.id);
    write_secret_at(credentials, &url, &connection.site, secret, cx).await
}

/// The secret, only when it was saved for the server `connection` names now.
pub async fn read_secret(
    credentials: &dyn CredentialsProvider,
    connection: &Connection,
    cx: &AsyncApp,
) -> TrackerResult<Secret> {
    let url = keychain_url(&connection.id);
    read_secret_at(credentials, &url, &connection.site, cx).await
}

pub async fn delete_secret(
    credentials: &dyn CredentialsProvider,
    connection_id: &str,
    cx: &AsyncApp,
) -> TrackerResult<()> {
    delete_secret_at(credentials, &keychain_url(connection_id), cx).await
}

/// Saves `secret` in the keychain entry `url`, tied to the origin of `site`.
pub async fn write_secret_at(
    credentials: &dyn CredentialsProvider,
    url: &str,
    site: &str,
    secret: &Secret,
    cx: &AsyncApp,
) -> TrackerResult<()> {
    let origin = site_origin(site)?;
    credentials
        .write_credentials(url, &origin, secret.expose().as_bytes(), cx)
        .await
        .map_err(|error| keychain_error(&error))
}

/// The secret in the entry `url`, only when it was saved for the origin of
/// `site`.
pub async fn read_secret_at(
    credentials: &dyn CredentialsProvider,
    url: &str,
    site: &str,
    cx: &AsyncApp,
) -> TrackerResult<Secret> {
    let configured = site_origin(site)?;
    let (saved_for, secret) = credentials
        .read_credentials(url, cx)
        .await
        .map_err(|error| keychain_error(&error))?
        .ok_or(TrackerError::NoSecret)?;
    if saved_for != configured {
        return Err(TrackerError::OtherOrigin {
            saved_for,
            configured,
        });
    }
    // The bytes are not quoted in the error: they are the secret.
    let secret = String::from_utf8(secret).map_err(|_| TrackerError::Keychain {
        message: "the saved secret is not text".to_string(),
    })?;
    Secret::new(secret)
}

pub async fn delete_secret_at(
    credentials: &dyn CredentialsProvider,
    url: &str,
    cx: &AsyncApp,
) -> TrackerResult<()> {
    credentials
        .delete_credentials(url, cx)
        .await
        .map_err(|error| keychain_error(&error))
}

fn site_origin(site: &str) -> TrackerResult<String> {
    origin_of(site).ok_or_else(|| TrackerError::InvalidInput {
        message: t("The saved address is not a web address.").to_string(),
    })
}

fn keychain_error(error: &anyhow::Error) -> TrackerError {
    TrackerError::Keychain {
        message: shorten_message(&error.to_string()),
    }
}
