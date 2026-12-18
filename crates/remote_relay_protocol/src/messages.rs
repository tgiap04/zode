use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    COMMITMENT_LEN, FrameError, KEY_LEN, MAX_INNER_PAYLOAD_LEN, NONCE_LEN, QR_PROOF_LEN,
    RELAY_PROTOCOL_VERSION,
};

/// Stable error codes carried by [`Control::Error`].
pub mod error_code {
    /// The peer speaks a protocol version this build does not.
    pub const VERSION: &str = "version";
    /// The bytes did not parse as the message they claimed to be.
    pub const MALFORMED: &str = "malformed";
    /// The request names a device or resource the sender may not use.
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// The request names something that does not exist.
    pub const NOT_FOUND: &str = "not_found";
    /// The request is over a size limit.
    pub const TOO_LARGE: &str = "too_large";
    /// The file asked for is not UTF-8 text.
    pub const BINARY: &str = "binary";
    /// The sender is going faster than the receiver allows.
    pub const RATE_LIMITED: &str = "rate_limited";
    /// The receiver failed for a reason that is not the sender's fault.
    pub const INTERNAL: &str = "internal";
}

/// Why a host's sessions are missing from a `sessions_list_reply`. Fixed words
/// on purpose: what went wrong on the host is never sent.
pub mod host_status {
    /// Its sessions have not been read yet; a later list will have them.
    pub const READING: &str = "reading";
    /// Its sessions could not be read: it is out of date, unreachable or no
    /// longer connected.
    pub const UNAVAILABLE: &str = "unavailable";
}

#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error("message is not a valid control message: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Working,
    WaitingForInput,
    Idle,
    Finished,
    Failed,
    /// A status a newer peer introduced. Kept distinct so an old client shows
    /// "unknown" rather than refusing the whole list.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The agent's own id for the conversation this tab is writing, when it
    /// owns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// `claude`, `codex`, `copilot` or `opencode`; absent for an agent the
    /// host has no name for. The same words as [`SessionEntry::agent`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The open folder this tab works in, by the id `files_list` gives it at
    /// the top level. Absent when the host cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// What that folder is called. Present exactly when `worktree_id` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSummary {
    pub id: String,
    pub title: String,
    pub columns: u16,
    pub rows: u16,
    /// The open folder this terminal's shell is in, by the id `files_list`
    /// gives it at the top level. Absent when the host cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// What that folder is called. Present exactly when `worktree_id` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub kind: FileKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Set only on the roots a `files_list` without a `worktree_id` returns:
    /// the id to name in later requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
}

/// Where a page of [`SessionEntry`] ends. Exclusive: the next page starts with
/// the entry after this one in `(updated_at descending, id ascending)` order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCursor {
    /// Unix milliseconds.
    pub updated_at: u64,
    pub id: String,
}

/// One past agent conversation in a folder open on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    /// What the agent's own resume takes, and what `session_resume` names.
    pub id: String,
    /// `claude`, `codex`, `copilot` or `opencode`.
    pub agent: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// The open folder the session ran in, as `files_list` names it.
    pub worktree_id: String,
    /// That folder's name followed by the path inside it. Never absolute.
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Unix milliseconds.
    pub updated_at: u64,
    #[serde(default)]
    pub can_fork: bool,
    /// The tab already running this session, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_agent_id: Option<String>,
    /// The remote host the session is on, by the name it is shown under.
    /// Absent for a session on the host's own machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// A remote host with a window open whose sessions a `sessions_list_reply`
/// could not include.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnavailableHost {
    /// The name the host is shown under, as [`SessionEntry::host`] has it.
    pub host: String,
    /// One of [`host_status`].
    pub reason: String,
}

/// A message inside the encrypted channel.
///
/// Fields a peer does not recognise are ignored, so a newer peer can add to a
/// message without breaking an older one. A `t` nobody recognises is an error:
/// guessing what an unknown message meant is how a request gets acted on twice
/// or not at all.
///
/// Requests carry a `request_id` chosen by the sender; the reply repeats it.
/// Bulk content (file bytes, diffs, terminal output) does not travel in a
/// control message but in data frames on the `stream_id` the reply names,
/// ended by an empty data frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Control {
    Hello {
        relay_protocol: u32,
        app_version: String,
        rpc_protocol: u32,
        capabilities: Vec<String>,
    },
    HelloAck {
        relay_protocol: u32,
        app_version: String,
        rpc_protocol: u32,
        capabilities: Vec<String>,
    },
    Error {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u32>,
    },
    Ping,
    Pong,
    AgentList {
        agents: Vec<AgentSummary>,
    },
    AgentUpdate {
        agent: AgentSummary,
    },
    TerminalList {
        terminals: Vec<TerminalSummary>,
    },
    TerminalAttach {
        terminal_id: String,
        stream_id: u32,
    },
    TerminalAttached {
        terminal_id: String,
        stream_id: u32,
        columns: u16,
        rows: u16,
    },
    TerminalDetach {
        terminal_id: String,
    },
    TerminalResized {
        terminal_id: String,
        columns: u16,
        rows: u16,
    },
    TerminalClosed {
        terminal_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    /// Asks the host for its project server. With a `stream_id` the host
    /// starts `remote_server` and carries its framed messages on that stream,
    /// in both directions, until either end ends the stream; `app_version` and
    /// `proto_version` must then say what this build speaks, because the
    /// project server's messages are only compatible between identical builds.
    /// `path` is the folder the client means to open, or empty while it has not
    /// chosen yet; the host does not restrict the server to it.
    IdeOpen {
        request_id: u32,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proto_version: Option<u32>,
    },
    /// The project server is running and its stream is open. The facts are
    /// what the client cannot learn from the stream before it has built a
    /// connection on it: how the host writes paths and which shells it has.
    IdeOpened {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_id: Option<u32>,
        /// `posix` or `windows`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path_style: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_shell: Option<String>,
    },
    /// With no `worktree_id` the reply lists the open folders; with one, the
    /// direct children of `path` inside it (empty `path` is the folder itself).
    FilesList {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_id: Option<String>,
        path: String,
    },
    /// A listing too long for one message arrives as several, in order, each
    /// repeating `request_id`; every one but the last has `more` set.
    FilesListReply {
        request_id: u32,
        entries: Vec<FileEntry>,
        /// The directory has more entries than the host lists.
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        more: bool,
    },
    FileRead {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_id: Option<String>,
        path: String,
    },
    FileReadReply {
        request_id: u32,
        size: u64,
        stream_id: u32,
    },
    /// Sends a file to the host. The device follows it at once with `size`
    /// bytes on `stream_id`, one of its own stream ids, ended by an empty data
    /// frame. Sent only to a host that announced `upload`.
    FileUpload {
        request_id: u32,
        /// What the file was called on the device. Only its last component is
        /// kept, and cleaned, so it cannot name a place on the host.
        name: String,
        size: u64,
        stream_id: u32,
    },
    /// The upload is written and flushed at `path`, absolute on the host. Sent
    /// once the stream has ended.
    FileUploaded {
        request_id: u32,
        path: String,
    },
    DiffRequest {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_id: Option<String>,
    },
    DiffReply {
        request_id: u32,
        stream_id: u32,
        /// The diff is cut: what follows on the stream is only its start.
        #[serde(default)]
        truncated: bool,
    },
    /// Asks for past agent sessions in the folders open on the host, newest
    /// first. Without `before` it starts from the newest; `limit` defaults to
    /// 50 and is clamped to 1 through 200.
    SessionsList {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SessionCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// A page too long for one message arrives as several, in order, each
    /// repeating `request_id`; every one but the last has `more` set, and only
    /// the last carries `next`, and only when another page exists.
    SessionsListReply {
        request_id: u32,
        sessions: Vec<SessionEntry>,
        #[serde(default)]
        more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<SessionCursor>,
        /// Hosts whose sessions are not in the list. Only on the last message
        /// of a first page.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unavailable_hosts: Vec<UnavailableHost>,
    },
    /// Opens a tab on a past session, or on a fork of it. The host takes
    /// nothing but the id from the device and finds the rest itself.
    SessionResume {
        request_id: u32,
        session_id: String,
        #[serde(default)]
        fork: bool,
    },
    /// The host did what was asked. `open_agent_id` names the tab that already
    /// ran the session, in which case nothing new was opened.
    SessionResumed {
        request_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open_agent_id: Option<String>,
    },
    /// Opens a terminal shell in the open folder `worktree_id` names, the id
    /// `files_list` gives it at the top level. Sent only to a host that
    /// announced `open`.
    TerminalOpen {
        request_id: u32,
        worktree_id: String,
    },
    /// The terminal is open, listed under `terminal_id` in `terminal_list`.
    TerminalOpened {
        request_id: u32,
        terminal_id: String,
    },
    /// Opens a new agent tab, `claude`, `codex`, `copilot` or `opencode`,
    /// working in the open folder `worktree_id` names. Sent only to a host
    /// that announced `open`.
    AgentOpen {
        request_id: u32,
        worktree_id: String,
        agent: String,
    },
    /// The tab is open, listed under `agent_id` in `agent_list` and
    /// `agent_update`.
    AgentOpened {
        request_id: u32,
        agent_id: String,
    },
    /// The keys a browser's push subscription encrypts with, base64url as
    /// `PushSubscription.getKey()` gives them. They travel only inside this
    /// encrypted channel: the server stores the subscription's endpoint and
    /// never these, so it cannot read what the host pushes. Sent only to a host
    /// that announced `push`.
    PushSubscribe {
        p256dh: String,
        auth: String,
    },
    /// The browser stopped receiving pushes; the host forgets its keys.
    PushUnsubscribe,
    /// Whether the page is on screen, and which agent it shows. A host does not
    /// push to a device that is already looking at the agent concerned.
    PageVisibility {
        visible: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    /// Whether the host will push to this device. `reason` says why not
    /// (`not_in_plan`, `disabled`); a newer host may send other reasons. Sent
    /// only to a device that announced `push`.
    PushStatus {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

pub fn encode_control(control: &Control) -> Result<Vec<u8>, MessageError> {
    let bytes = serde_json::to_vec(control)?;
    if bytes.len() > MAX_INNER_PAYLOAD_LEN {
        return Err(FrameError::TooLarge {
            actual: bytes.len(),
            limit: MAX_INNER_PAYLOAD_LEN,
        }
        .into());
    }
    Ok(bytes)
}

pub fn decode_control(bytes: &[u8]) -> Result<Control, MessageError> {
    Ok(serde_json::from_slice(bytes)?)
}

/// The answer to a peer whose protocol version this build does not speak, or
/// `None` when the versions agree. The caller sends it and then closes.
pub fn reject_unknown_version(peer_relay_protocol: u32) -> Option<Control> {
    (peer_relay_protocol != RELAY_PROTOCOL_VERSION).then(|| Control::Error {
        code: error_code::VERSION.to_string(),
        message: format!(
            "this peer speaks relay protocol {RELAY_PROTOCOL_VERSION}, not {peer_relay_protocol}"
        ),
        request_id: None,
    })
}

/// Messages exchanged while two devices pair, before any shared key exists.
///
/// They travel in the clear and carry only public keys, a nonce and a hash —
/// nothing here is secret, and nothing here is trusted until the short
/// authentication string has been compared by a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PairingMessage {
    PairRequest {
        #[serde(with = "base64_array")]
        public_key: [u8; KEY_LEN],
        #[serde(with = "base64_array")]
        commitment: [u8; COMMITMENT_LEN],
    },
    PairAccept {
        #[serde(with = "base64_array")]
        public_key: [u8; KEY_LEN],
        #[serde(with = "base64_array")]
        nonce: [u8; NONCE_LEN],
    },
    PairReveal {
        #[serde(with = "base64_array")]
        nonce: [u8; NONCE_LEN],
        /// Present when the requester read a QR code shown on the acceptor's
        /// screen: the proof that it did, in place of comparing six digits. An
        /// acceptor from before it existed ignores the field and asks for the
        /// digits as always.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "base64_optional_array"
        )]
        qr_proof: Option<[u8; QR_PROOF_LEN]>,
    },
}

mod base64_optional_array {
    use super::*;

    pub fn serialize<S: Serializer, const LEN: usize>(
        bytes: &Option<[u8; LEN]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(bytes) => base64_array::serialize(bytes, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const LEN: usize>(
        deserializer: D,
    ) -> Result<Option<[u8; LEN]>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|encoded| base64_array::decode(&encoded).map_err(serde::de::Error::custom))
            .transpose()
    }
}

mod base64_array {
    use super::*;

    pub fn serialize<S: Serializer, const LEN: usize>(
        bytes: &[u8; LEN],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const LEN: usize>(
        deserializer: D,
    ) -> Result<[u8; LEN], D::Error> {
        let encoded = String::deserialize(deserializer)?;
        decode(&encoded).map_err(serde::de::Error::custom)
    }

    pub fn decode<const LEN: usize>(encoded: &str) -> Result<[u8; LEN], String> {
        let decoded = BASE64
            .decode(encoded.as_bytes())
            .map_err(|error| error.to_string())?;
        let length = decoded.len();
        decoded
            .try_into()
            .map_err(|_| format!("expected {LEN} bytes, found {length}"))
    }
}
