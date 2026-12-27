//! What a device and the computer say to each other about the work in an open
//! folder: its uncommitted changes, its files, the pull request of its branch,
//! and the usage of the computer's agents.
//!
//! These messages do not travel as [`crate::Control`] messages. They go over a
//! stream of their own, opened with `terminal_attach` for
//! [`WORKSPACE_CHANNEL_ID`], each behind its length. A reader of control
//! messages fails on a type it does not know; a reader of these says that it
//! does not know it, by the request's `id`, and the channel goes on.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The capability that says the computer opens this channel.
pub const WORKSPACE_CAPABILITY: &str = "workspace";

/// What a device attaches to, in place of a terminal's id, to open the
/// channel. No terminal has it: theirs are numbers.
pub const WORKSPACE_CHANNEL_ID: &str = "zode:workspace";

/// The bytes in front of each message that hold its length, big-endian.
pub const WORKSPACE_LENGTH_BYTES: usize = 4;

/// The longest message either end reads. A saved file is the longest a device
/// sends, and JSON can take six bytes for one of its own.
pub const MAX_WORKSPACE_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

/// The most text of a file or a diff in one [`WorkspaceReply::Part`].
pub const MAX_WORKSPACE_PART_BYTES: usize = 32 * 1024;

/// The largest file a device may save.
pub const MAX_SAVED_FILE_BYTES: usize = 256 * 1024;

/// The most files one stage, unstage or discard names.
pub const MAX_CHANGED_PATHS: usize = 500;

/// The longest name a device gives a write.
pub const MAX_OPERATION_LEN: usize = 64;

/// Why a request was not carried out, beside those in [`crate::error_code`].
pub mod workspace_error {
    /// The computer does not know the request, or does not serve it here.
    pub const UNSUPPORTED: &str = "unsupported";
    /// The folder is in Restricted Mode, so it may only be looked at.
    pub const RESTRICTED: &str = "restricted";
    /// What the request goes by is no longer so: the file was saved, or the
    /// branch pushed to, since the device read it.
    pub const CHANGED: &str = "changed";
    /// Somebody has to answer a passphrase or a sign-in at the computer.
    pub const NEEDS_COMPUTER: &str = "needs_computer";
    /// It may have been done, and nobody can tell from here.
    pub const UNCONFIRMED: &str = "unconfirmed";
    /// Git, a hook or the code host refused, in its own words.
    pub const REFUSED: &str = "refused";
    /// Another write of the device in the same repository is still being
    /// carried out.
    pub const BUSY: &str = "busy";
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceMessageError {
    #[error("a message of {0} bytes is longer than either end reads")]
    TooLong(usize),
    #[error("a message without a length")]
    Empty,
    #[error("a message that names no request")]
    NoRequest,
    #[error("a message that is not JSON: {0}")]
    NotJson(#[from] serde_json::Error),
}

/// What a device asks. `id` is its own, and every reply repeats it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentifiedRequest {
    pub id: u32,
    #[serde(flatten)]
    pub request: WorkspaceRequest,
}

/// `root` is the id `files_list` gives an open folder, and a `path` is
/// relative to it, with `/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum WorkspaceRequest {
    Changes {
        root: String,
    },
    ChangeDiff {
        root: String,
        path: String,
    },
    File {
        root: String,
        path: String,
    },
    PullRequest {
        root: String,
    },
    PullRequestDiff {
        root: String,
        number: u64,
        path: String,
    },
    Usage,
    /// What became of a write whose answer did not arrive.
    Outcome {
        operation: String,
    },
    /// Stops a write that is still being carried out. Answered like
    /// `outcome`, with what the write came to: one that was stopped partway is
    /// `unconfirmed`.
    Cancel {
        operation: String,
    },
    /// The one request that changes anything. `operation` names it for good:
    /// one that arrives again is answered with what the first came to, and not
    /// carried out again.
    Write {
        operation: String,
        root: String,
        change: WorkspaceChange,
    },
}

const KNOWN_REQUESTS: [&str; 9] = [
    "changes",
    "change_diff",
    "file",
    "pull_request",
    "pull_request_diff",
    "usage",
    "outcome",
    "cancel",
    "write",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceChange {
    Stage {
        paths: Vec<String>,
    },
    Unstage {
        paths: Vec<String>,
    },
    Discard {
        files: Vec<ShownFile>,
    },
    Commit {
        message: String,
        /// The [`ChangesReply::staged_version`] that was shown.
        staged_version: String,
    },
    Push {
        /// The [`ChangesReply::push_to`] that was shown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    SaveFile {
        path: String,
        /// The version [`WorkspaceReply::File`] gave with the text that was
        /// edited.
        version: String,
        text: String,
    },
    Comment {
        number: u64,
        body: String,
    },
    Review {
        number: u64,
        /// The commit that was looked at.
        head: String,
        verdict: ReviewVerdict,
        body: String,
    },
    Merge {
        number: u64,
        /// The commit that was looked at.
        head: String,
        method: MergeChoice,
    },
}

/// A changed file as it was listed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShownFile {
    pub path: String,
    /// The [`ChangedFile::version`] it was listed with.
    pub version: String,
}

const KNOWN_CHANGES: [&str; 9] = [
    "stage",
    "unstage",
    "discard",
    "commit",
    "push",
    "save_file",
    "comment",
    "review",
    "merge",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeChoice {
    Merge,
    Squash,
    Rebase,
}

/// What the computer answers to the request `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentifiedReply {
    pub id: u32,
    #[serde(flatten)]
    pub reply: WorkspaceReply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum WorkspaceReply {
    /// A piece of the text a later `change_diff`, `file` or
    /// `pull_request_diff` ends. `index` counts from 0 without a gap.
    Part {
        index: u32,
        text: String,
    },
    Changes(ChangesReply),
    ChangeDiff {
        parts: u32,
        truncated: bool,
    },
    File {
        parts: u32,
        version: String,
        can_change: bool,
    },
    PullRequest {
        /// Left out when the branch has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pull_request: Option<Box<PullRequestSummary>>,
        can_change: bool,
    },
    PullRequestDiff {
        parts: u32,
        truncated: bool,
    },
    Usage {
        /// The computer's status bar shows some agent's usage.
        shown: bool,
        accounts: Vec<AccountUsage>,
    },
    /// The write was carried out.
    Done {
        /// What a saved file is now, to save it again by.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesReply {
    /// Left out when no branch is checked out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The branch it tracks, left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<ChangedFile>,
    /// There are more changed files than are listed.
    pub truncated: bool,
    /// Staged files a commit would take that are not listed: outside the open
    /// folder, or ones it does not show.
    pub staged_elsewhere: u32,
    /// Names what is staged and what a commit of it would follow, those not
    /// listed too. A commit repeats it.
    pub staged_version: String,
    /// Where a push of the branch goes, as Git writes it: `origin/feature`.
    /// Left out when a push would be refused. A push repeats it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_to: Option<String>,
    /// Whether the folder may be changed, and not only looked at.
    pub can_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub state: FileState,
    pub staged: StagedState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<u32>,
    /// Names the file as it is, on disk and staged. A discard repeats it.
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflict,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagedState {
    None,
    Partly,
    #[serde(other)]
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestSummary {
    /// `owner/name`.
    pub repository: String,
    pub number: u64,
    pub title: String,
    /// `open`, `draft`, `merged` or `closed`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub base: String,
    /// The commit all of this was read at, which a review and a merge repeat.
    pub head: String,
    pub description: String,
    /// `approved`, `changes_requested` or `review_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    pub checks: Vec<PullRequestCheck>,
    pub checks_total: u64,
    pub files: Vec<PullRequestFile>,
    pub files_total: u64,
    /// The ways it can be merged now. Empty when it cannot be.
    pub merge_methods: Vec<MergeChoice>,
    /// Why it cannot be merged now: `closed`, `draft`, `conflicts`, `checking`,
    /// `queue` or `blocked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    /// `passed`, `failed`, `running` or `skipped`.
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestFile {
    pub path: String,
    pub state: FileState,
    pub added: u64,
    pub deleted: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    pub agent: String,
    /// What the account is called, where the agent has accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The remote host it was read on, left out for the computer itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub windows: Vec<UsageWindow>,
}

/// One quota. Times are seconds since 1970.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub name: String,
    pub used_percent: u8,
    pub read_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

/// What a device's message turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedRequest {
    Known(IdentifiedRequest),
    /// A request, or a change, this build has never heard of.
    Unknown {
        id: u32,
    },
    /// One it knows, that does not say what it must.
    Malformed {
        id: u32,
    },
}

/// Reads a device's message. An error is one that cannot be answered, since it
/// names no request.
pub fn decode_workspace_request(message: &[u8]) -> Result<DecodedRequest, WorkspaceMessageError> {
    let value: Value = serde_json::from_slice(message)?;
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
        .ok_or(WorkspaceMessageError::NoRequest)?;
    let is_known = |name: Option<&Value>, known: &[&str]| {
        name.and_then(Value::as_str)
            .is_none_or(|name| known.contains(&name))
    };
    if !is_known(value.get("t"), &KNOWN_REQUESTS)
        || !is_known(value.pointer("/change/kind"), &KNOWN_CHANGES)
    {
        return Ok(DecodedRequest::Unknown { id });
    }
    Ok(match serde_json::from_value(value) {
        Ok(request) => DecodedRequest::Known(request),
        Err(_) => DecodedRequest::Malformed { id },
    })
}

/// Reads the computer's answer.
pub fn decode_workspace_reply(message: &[u8]) -> Result<IdentifiedReply, WorkspaceMessageError> {
    Ok(serde_json::from_slice(message)?)
}

/// `message` as it goes over the channel, behind its length.
pub fn encode_workspace_message(
    message: &impl Serialize,
) -> Result<Vec<u8>, WorkspaceMessageError> {
    let encoded = serde_json::to_vec(message)?;
    let length = u32::try_from(encoded.len())
        .ok()
        .filter(|_| encoded.len() <= MAX_WORKSPACE_MESSAGE_BYTES)
        .ok_or(WorkspaceMessageError::TooLong(encoded.len()))?;
    let mut framed = Vec::with_capacity(WORKSPACE_LENGTH_BYTES + encoded.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(&encoded);
    Ok(framed)
}

/// Puts messages back together from the data frames they were cut into.
#[derive(Debug, Default)]
pub struct WorkspaceMessageReader {
    waiting: Vec<u8>,
}

impl WorkspaceMessageReader {
    /// The messages `bytes` completes. After an error nothing that follows can
    /// be read, since where the next message starts is not known.
    pub fn read(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, WorkspaceMessageError> {
        self.waiting.extend_from_slice(bytes);
        let mut messages = Vec::new();
        let mut taken = 0;
        while let Some((length, rest)) = self
            .waiting
            .get(taken..)
            .and_then(|waiting| waiting.split_first_chunk::<WORKSPACE_LENGTH_BYTES>())
        {
            let length = u32::from_be_bytes(*length) as usize;
            if length == 0 {
                return Err(WorkspaceMessageError::Empty);
            }
            if length > MAX_WORKSPACE_MESSAGE_BYTES {
                return Err(WorkspaceMessageError::TooLong(length));
            }
            let Some(message) = rest.get(..length) else {
                break;
            };
            messages.push(message.to_vec());
            taken += WORKSPACE_LENGTH_BYTES + length;
        }
        self.waiting.drain(..taken);
        Ok(messages)
    }
}

/// `text` in pieces of at most [`MAX_WORKSPACE_PART_BYTES`], none of them cut
/// inside a character.
pub fn split_workspace_text(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(MAX_WORKSPACE_PART_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (part, after) = rest.split_at(end);
        parts.push(part);
        rest = after;
    }
    parts
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
