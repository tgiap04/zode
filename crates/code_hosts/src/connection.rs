//! A saved connection to a code host: where it points and whose it is. Never
//! the secret, which goes to the keychain tied to the connection's origin.

use credentials_provider::CredentialsProvider;
use gpui::AsyncApp;
use issue_trackers::{
    Secret, Service, delete_secret_at, parse_address, read_secret_at, write_secret_at,
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{HostResult, invalid};

/// Bitbucket Cloud has one address for everyone.
pub const BITBUCKET_API: &str = "https://api.bitbucket.org";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    GitLab,
    Bitbucket,
    AzureDevOps,
    Gitea,
}

impl HostKind {
    pub const ALL: [Self; 4] = [
        Self::GitLab,
        Self::Bitbucket,
        Self::AzureDevOps,
        Self::Gitea,
    ];

    pub fn service(self) -> Service {
        match self {
            Self::GitLab => Service::GitLab,
            Self::Bitbucket => Service::Bitbucket,
            Self::AzureDevOps => Service::AzureDevOps,
            Self::Gitea => Service::Gitea,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::AzureDevOps => "Azure DevOps",
            Self::Gitea => "Gitea / Forgejo",
        }
    }

    /// What this host calls a review.
    pub fn review_name(self) -> &'static str {
        match self {
            Self::GitLab => "merge request",
            Self::Bitbucket | Self::AzureDevOps | Self::Gitea => "pull request",
        }
    }

    /// The mark the host puts before a review's number.
    pub fn number_mark(self) -> char {
        match self {
            Self::GitLab | Self::AzureDevOps => '!',
            Self::Bitbucket | Self::Gitea => '#',
        }
    }

    pub fn has_line_comments(self) -> bool {
        matches!(self, Self::GitLab | Self::Gitea)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: HostKind,
    /// The base address requests are built from, without a trailing slash.
    pub site: String,
    /// Bitbucket signs in with it, beside the API token.
    #[serde(default)]
    pub email: Option<String>,
    /// Whose secret it was when the connection was made.
    #[serde(default)]
    pub account: String,
}

/// The base address for what was typed.
pub fn parse_site(kind: HostKind, input: &str) -> HostResult<String> {
    let input = input.trim();
    match kind {
        HostKind::GitLab => {
            let input = if input.is_empty() {
                "gitlab.com"
            } else {
                input
            };
            let site = parse_address(input, "Enter the address of your GitLab server.")?;
            Ok(site.trim_end_matches("/api/v4").to_string())
        }
        HostKind::Bitbucket => Ok(BITBUCKET_API.to_string()),
        HostKind::AzureDevOps => parse_organization(input),
        HostKind::Gitea => {
            let site = parse_address(input, "Enter the address of your server.")?;
            Ok(site.trim_end_matches("/api/v1").to_string())
        }
    }
}

const NO_ORGANIZATION: &str =
    "Enter the address of your organization, for example dev.azure.com/acme.";

/// An Azure DevOps organization, or a collection of an own server. An address
/// pasted from further inside the organization is cut back to it.
fn parse_organization(input: &str) -> HostResult<String> {
    let site = parse_address(input, NO_ORGANIZATION)?;
    let site = site.trim_end_matches("/_apis");
    let url = Url::parse(site).map_err(|_| invalid(NO_ORGANIZATION))?;
    if url.host_str() != Some("dev.azure.com") {
        return Ok(site.to_string());
    }
    let organization = url
        .path_segments()
        .and_then(|mut segments| segments.next())
        .filter(|organization| !organization.is_empty())
        .ok_or_else(|| invalid(NO_ORGANIZATION))?;
    Ok(format!(
        "{}/{organization}",
        url.origin().ascii_serialization()
    ))
}

/// The keychain entry of a connection.
pub fn keychain_url(connection_id: &str) -> String {
    format!("zode-code-host://{connection_id}")
}

pub async fn write_secret(
    credentials: &dyn CredentialsProvider,
    connection: &Connection,
    secret: &Secret,
    cx: &AsyncApp,
) -> HostResult<()> {
    let url = keychain_url(&connection.id);
    write_secret_at(credentials, &url, &connection.site, secret, cx).await
}

/// The secret, only when it was saved for the server `connection` names now.
pub async fn read_secret(
    credentials: &dyn CredentialsProvider,
    connection: &Connection,
    cx: &AsyncApp,
) -> HostResult<Secret> {
    let url = keychain_url(&connection.id);
    read_secret_at(credentials, &url, &connection.site, cx).await
}

pub async fn delete_secret(
    credentials: &dyn CredentialsProvider,
    connection_id: &str,
    cx: &AsyncApp,
) -> HostResult<()> {
    delete_secret_at(credentials, &keychain_url(connection_id), cx).await
}
