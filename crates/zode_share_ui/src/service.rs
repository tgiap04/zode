//! What a call to the share service needs.

use std::sync::Arc;

use gpui::{AsyncApp, Entity};
use http_client::HttpClient;
use i18n::mark;
use zode_account::Account;
use zode_share::ShareError;

/// Owned, so that a call can be made after the window that asked for it is gone.
#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) http_client: Arc<dyn HttpClient>,
    pub(crate) api_url: String,
    pub(crate) access_token: String,
}

impl Service {
    /// For something a person asked for, renewing the session when it is due.
    pub(crate) async fn connect(
        account: &Entity<Account>,
        cx: &mut AsyncApp,
    ) -> Result<Self, ShareError> {
        let (http_client, api_url, credential) = account.update(cx, |account, cx| {
            (
                account.http_client(),
                account.api_url().to_string(),
                account.api_credential_for_user_action(cx),
            )
        });
        let Some(credential) = credential.await else {
            // Still signed in means the session could not be renewed for want
            // of a network, not that it was refused.
            let still_signed_in =
                account.read_with(cx, |account, _| account.status().is_signed_in());
            return Err(if still_signed_in {
                ShareError::Unreachable(mark("the endpoint could not be reached").into())
            } else {
                ShareError::Unauthorized
            });
        };
        Ok(Self {
            http_client,
            api_url,
            access_token: credential.access_token,
        })
    }
}
