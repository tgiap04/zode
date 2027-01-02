//! Share links: content is encrypted on this machine, the ciphertext is stored
//! by the share service, and the key travels only in the link, after the `#`.
//!
//! | Module | Holds |
//! |---|---|
//! | [`audience`] | who may open a link |
//! | [`crypto`] | the encryption format, shared with the web viewer |
//! | [`client`] | the calls to the share service |
//! | [`link`] | joining the server's address with the key |
//! | [`payload`] | what a shared query result looks like |
//!
//! Nothing here reads the plan or refuses by it: the server decides each
//! request and answers 402.

mod audience;
mod client;
mod crypto;
mod link;
mod payload;

use i18n::{Message, mark, tr_message};
use zode_account::PlanLimit;

pub use audience::{
    Audience, AudienceChange, MAX_PEOPLE, MAX_TEAMS, Readers, Team, TypedReaders, read_typed,
};
pub use client::{change_audience, create, delete, find_team, list, rename};
pub use crypto::BLOB_OVERHEAD;
#[cfg(any(test, feature = "test-support"))]
pub use crypto::open;
pub use payload::{MAX_CELL_BYTES, MAX_QUERY_ROWS, QueryColumn, QueryPayload, binary_label};

/// The largest blob the service stores for any account, nonce and tag
/// included. It is the same on every plan.
pub const MAX_BLOB_BYTES: usize = 25 * 1024 * 1024;

/// The longest name the service takes, in characters.
const MAX_NAME_CHARS: usize = 100;

/// `name` as the service takes it: one line, cut to the longest it stores.
/// `None` when nothing is left.
pub fn clean_name(name: &str) -> Option<String> {
    let words: Vec<&str> = name.split_whitespace().collect();
    let name: String = words
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Refuses content of `plaintext` bytes that would not fit, before the work of
/// encrypting and uploading it.
pub(crate) fn check_size(plaintext: usize) -> Result<(), ShareError> {
    if plaintext.saturating_add(BLOB_OVERHEAD) > MAX_BLOB_BYTES {
        return Err(ShareError::ServiceSizeLimit);
    }
    Ok(())
}

fn unencodable() -> ShareError {
    ShareError::Failed(mark("the content could not be encrypted").into())
}

/// What is being shared. It names the viewer the website opens the link with,
/// and is bound into the encryption so one kind cannot be opened as another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareKind {
    Query,
}

impl ShareKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
        }
    }
}

/// What the person chose for one link. Holds the password, so it has no
/// `Debug`.
#[derive(Clone, Copy)]
pub struct ShareOptions<'a> {
    /// What the owner calls the link. Unlike the content it is not encrypted:
    /// the website lists links by it without having a key.
    pub name: Option<&'a str>,
    /// `None` leaves it to the server: as long as the plan allows.
    pub expires_in_days: Option<u32>,
    pub password: Option<&'a str>,
    /// Not optional, so that no caller can leave it to a default.
    pub audience: &'a Audience,
}

/// Content encrypted and ready to upload. Holds the link key, so it has no
/// `Debug`.
pub struct SealedShare {
    kind: ShareKind,
    name: Option<String>,
    expires_in_days: Option<u32>,
    audience: Option<audience::NewAudience>,
    sealed: crypto::Sealed,
}

/// Encrypts `payload`. Deriving from a password is slow on purpose, so this
/// belongs on a background thread.
pub fn seal(
    kind: ShareKind,
    payload: &[u8],
    options: ShareOptions<'_>,
) -> Result<SealedShare, ShareError> {
    check_size(payload.len())?;
    let sealed = crypto::seal(kind, payload, options.password).map_err(|_| unencodable())?;
    Ok(SealedShare {
        kind,
        name: options.name.and_then(clean_name),
        expires_in_days: options.expires_in_days,
        audience: audience::NewAudience::of(options.audience),
        sealed,
    })
}

/// A link that was created.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareLink {
    pub id: String,
    /// The whole address, key included.
    pub url: String,
}

impl std::fmt::Debug for ShareLink {
    /// The address holds the key, which must not reach a log or a failed
    /// assertion.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ShareLink")
            .field("id", &self.id)
            .field("url", &"<redacted>")
            .finish()
    }
}

/// One of the account's links as the server lists it. There is no address:
/// the server never had the key.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareSummary {
    pub id: String,
    /// What its owner called it.
    #[serde(default)]
    pub name: Option<String>,
    /// Text rather than [`ShareKind`]: a newer editor may have made a kind
    /// this one does not know.
    pub kind: String,
    pub created_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub views: u64,
    /// Ended for good, with nothing left to do about it: never in what
    /// [`list`] gives.
    #[serde(default)]
    pub revoked: bool,
    /// The plan no longer covers it: it ends at `expires_at` unless the plan
    /// comes back.
    #[serde(default)]
    pub plan_lapsed: bool,
    /// `None` when the server does not say, or not in a way this build reads.
    #[serde(default, deserialize_with = "audience::if_readable")]
    pub audience: Option<Audience>,
}

/// Why the share service did not do what was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareError {
    Unreachable(Message),
    /// The session was refused.
    Unauthorized,
    Rejected(Message),
    /// The account's plan does not cover this request (HTTP 402).
    PlanLimit(PlanLimit),
    /// The most live links the service holds for any account (HTTP 409).
    ServiceLinkLimit,
    /// The largest upload the service takes from any account (HTTP 413).
    ServiceSizeLimit,
    /// The server has no share service switched on.
    Unavailable,
    /// Something failed on this machine before anything was sent.
    Failed(Message),
    /// The upload left, but no usable link came back: the server may hold one
    /// that nobody has the key of.
    MayExist(Message),
    /// A change left, but no usable answer came back: it may have been made.
    MayHaveChanged(Message),
}

impl ShareError {
    pub fn message(&self) -> Message {
        match self {
            Self::Unreachable(detail) => {
                tr_message!("the share service is unreachable: {detail}", detail)
            }
            Self::Unauthorized => {
                mark("Your session was refused, so no link was created. Sign in again.").into()
            }
            Self::Rejected(detail) => {
                tr_message!("the share service rejected the request: {detail}", detail)
            }
            Self::PlanLimit(limit) => limit.message(),
            Self::ServiceLinkLimit => mark("This account has as many live links as the share service holds for anyone, so no link was created. Delete links you no longer need.").into(),
            Self::ServiceSizeLimit => mark("This is larger than the share service accepts from anyone, so no link was created. Share fewer rows.").into(),
            Self::Unavailable => mark("Link sharing is not available on this server.").into(),
            Self::Failed(detail) => {
                tr_message!("the link could not be prepared: {detail}", detail)
            }
            Self::MayExist(detail) => tr_message!(
                "A link may have been created anyway. Check Manage Shared Links and delete it there. ({detail})",
                detail
            ),
            Self::MayHaveChanged(detail) => tr_message!(
                "No answer confirmed the change, so it may have been made. Check who can open the link before you change it again. ({detail})",
                detail
            ),
        }
    }
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_line_the_service_takes() {
        assert_eq!(
            clean_name("  Q4\torders \n 2026 ").as_deref(),
            Some("Q4 orders 2026")
        );
        assert_eq!(clean_name("a\u{7}b").as_deref(), Some("ab"));
        for blank in ["", "   ", "\n", "\u{7}"] {
            assert_eq!(clean_name(blank), None, "{blank:?}");
        }
        assert_eq!(clean_name(&"ơ".repeat(101)), Some("ơ".repeat(100)));
        assert_eq!(
            clean_name(&format!("{} b", "a".repeat(99))),
            Some("a".repeat(99)),
            "cut at a space, which is not kept"
        );
    }
}
