//! A saved connection: where it points and whose it is. Never the secret.

use std::fmt;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::error::{Service, TrackerError, TrackerResult};

/// Linear has one address for everyone.
pub const LINEAR_API: &str = "https://api.linear.app";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    JiraCloud,
    JiraServer,
    Linear,
}

impl TrackerKind {
    pub const ALL: [Self; 3] = [Self::JiraCloud, Self::JiraServer, Self::Linear];

    pub fn service(self) -> Service {
        match self {
            Self::JiraCloud | Self::JiraServer => Service::Jira,
            Self::Linear => Service::Linear,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::JiraCloud => "Jira Cloud",
            Self::JiraServer => "Jira Server / Data Center",
            Self::Linear => "Linear",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: TrackerKind,
    /// The base address requests are built from, without a trailing slash.
    pub site: String,
    /// Jira Cloud signs in with it, beside the API token.
    #[serde(default)]
    pub email: Option<String>,
    /// Whose secret it was when the connection was made.
    #[serde(default)]
    pub account: String,
}

/// A token or key. Its `Debug` form hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Surrounding whitespace is removed, since secrets are pasted.
    pub fn new(secret: impl AsRef<str>) -> TrackerResult<Self> {
        let secret = secret.as_ref().trim();
        if secret.is_empty() {
            return Err(invalid("The secret is empty."));
        }
        if secret.chars().any(|character| character.is_control()) {
            return Err(invalid(
                "The secret holds a line break or control character.",
            ));
        }
        Ok(Self(secret.to_string()))
    }

    /// The secret itself, for building the header that signs a request. What
    /// comes back must not be logged, shown or saved anywhere but a keychain.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(hidden)")
    }
}

fn invalid(message: impl Into<String>) -> TrackerError {
    TrackerError::InvalidInput {
        message: message.into(),
    }
}

/// The base address for what was typed, as [`parse_address`] reads it.
pub fn parse_site(kind: TrackerKind, input: &str) -> TrackerResult<String> {
    if kind == TrackerKind::Linear {
        return Ok(LINEAR_API.to_string());
    }
    parse_address(input, "Enter the address of your Jira site.")
}

/// A service's base address: `https` (or `http` on this machine), no user
/// name, query or fragment. A path is kept, since a server is often installed
/// under one. `missing` is the message for an empty input.
pub fn parse_address(input: &str, missing: &str) -> TrackerResult<String> {
    let input = input.trim();
    if input.is_empty() {
        return Err(invalid(missing));
    }
    let input = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let url = Url::parse(&input).map_err(|_| invalid("That is not a web address."))?;
    let secure = match url.scheme() {
        "https" => url.host().is_some(),
        "http" => is_this_machine(&url),
        _ => false,
    };
    if !secure {
        return Err(invalid(
            "The address must start with https://. Only this machine may be reached over http://.",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "Leave the user name and password out of the address.",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("The address is the site's own, without ? or #."));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn is_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// `scheme://host[:port]` of a site.
pub fn origin_of(site: &str) -> Option<String> {
    let origin = Url::parse(site).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}
