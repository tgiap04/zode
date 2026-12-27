//! Decides what a control message from a connected device means, and nothing
//! more: it holds no sockets and touches no terminal, so every rule can be
//! asserted against plain values.
//!
//! The host carries out what comes back.

use remote_relay_client::web_push_crypto::PushSubscriptionKeys;
use remote_relay_protocol::{
    Control, RELAY_PROTOCOL_VERSION, RPC_PROTOCOL_VERSION, WORKSPACE_CAPABILITY,
    WORKSPACE_CHANNEL_ID, error_code, reject_unknown_version,
};

use crate::{
    file_browse::FileRequest,
    file_upload::UploadRequest,
    project_open::{MAX_WORKTREE_ID_LEN, OpenRequest},
    session_history::{SessionRequest, agent_from_wire, clamp_limit, parse_wire_id},
};

/// What this host always does for a device. Files, the project server and
/// session history are not in the list: advertising what is not served would
/// only invite requests that have to be refused. They are added by
/// [`HostFacts::files_available`], [`HostFacts::ide_available`] and
/// [`HostFacts::sessions_available`], and followed by [`UPLOAD_CAPABILITY`],
/// [`OPEN_CAPABILITY`], [`WORKSPACE_CAPABILITY`] and [`PUSH_CAPABILITY`] in that
/// order, which the protocol documents.
pub const HOST_CAPABILITIES: [&str; 1] = ["terminal"];

/// The capability that says this host lists, reads and diffs the folders open
/// on it for a device.
pub const FILES_CAPABILITY: &str = "files";

/// The capability that says this host can run the project server for a device.
pub const IDE_CAPABILITY: &str = "ide";

/// The capability that says this host lists the agent sessions of the folders
/// open on it, and opens a tab on one for a device.
pub const SESSIONS_CAPABILITY: &str = "sessions";

/// The capability that says this host takes files a device sends it with
/// `file_upload`. Always announced: all it needs is the system temp folder.
pub const UPLOAD_CAPABILITY: &str = "upload";

/// The capability that says this host opens a terminal, or a new agent tab, in
/// one of its open folders for a device, with `terminal_open` and
/// `agent_open`. Announced with `sessions`, after `upload`.
pub const OPEN_CAPABILITY: &str = "open";

/// The capability that says this host reads push subscriptions and page
/// visibility, and may send `push_status`. Always announced: push being
/// switched off is a state, told by `push_status`, not a missing ability. A
/// host sends `push_status` only to a device whose own hello lists it, since a
/// browser that predates it fails on a message type it does not know.
pub const PUSH_CAPABILITY: &str = "push";

/// The longest agent id a device may say it is looking at. Agent ids are this
/// host's own, and far shorter.
const MAX_VIEWED_AGENT_ID_LEN: usize = 128;

/// The code for a request that is understood and not served. Not one of the
/// protocol's seven: a recognised message the host declines is a different
/// answer from one it could not parse, and a client that does not know the
/// code treats it as a generic refusal.
pub const UNSUPPORTED: &str = "unsupported";

/// Streams the host opens for file contents and diffs count up from here, so
/// they never meet the ids a device picks for its own streams.
pub(crate) const HOST_STREAM_BASE: u32 = 0x8000_0000;

/// Why `stream_id` cannot be one a device picks for a stream of its own.
fn client_stream_problem(stream_id: u32) -> Option<&'static str> {
    if stream_id == 0 {
        Some("stream 0 is reserved for control messages")
    } else if stream_id >= HOST_STREAM_BASE {
        Some("streams from 2147483648 up are the host's to open")
    } else {
        None
    }
}

/// What the router needs to know about this host that is not in a message.
#[derive(Debug, Clone, Copy)]
pub struct HostFacts<'a> {
    pub app_version: &'a str,
    /// Whether a project server binary can be found, which is what decides if
    /// the `ide` capability is truthful.
    pub ide_available: bool,
    /// Whether this host can browse its open folders, which is what decides if
    /// the `files` capability is truthful.
    pub files_available: bool,
    /// Whether this host serves its agent session history, which is what
    /// decides if the `sessions` capability is truthful.
    pub sessions_available: bool,
    /// The version of the project server's own protocol, which only identical
    /// builds speak to each other.
    pub proto_version: u32,
}

/// The most terminals one device may be attached to at once.
pub const MAX_ATTACHMENTS_PER_SESSION: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouterAction {
    Reply(Control),
    /// Reply with the error, then end the session.
    Refuse(Control),
    Attach {
        terminal_id: String,
        stream_id: u32,
    },
    Detach {
        terminal_id: String,
    },
    /// Open the channel about the work in the open folders on `stream_id`.
    OpenWorkspace {
        stream_id: u32,
    },
    /// The device is done with that channel.
    CloseWorkspace,
    /// Tell the device the terminal's current size. The host's size wins, so a
    /// device asking for another one is answered with the real one.
    ReportSize {
        terminal_id: String,
    },
    /// Start the project server for this device and carry it on `stream_id`.
    /// The versions have already been checked against this host's.
    OpenIde {
        request_id: u32,
        stream_id: u32,
    },
    /// Read something of the open folders and answer `request_id`.
    Files {
        request_id: u32,
        request: FileRequest,
    },
    /// Take the file the device is about to send on the request's stream.
    Upload(UploadRequest),
    /// Open a terminal or an agent tab in an open folder, and answer
    /// `request_id`.
    Open {
        request_id: u32,
        request: OpenRequest,
    },
    /// List the agent sessions of the open folders, or open a tab on one, and
    /// answer `request_id`.
    Sessions {
        request_id: u32,
        request: SessionRequest,
    },
    /// Keep these keys to push to this device while it is away.
    PushSubscribe {
        keys: PushSubscriptionKeys,
    },
    /// Forget this device's push keys.
    PushUnsubscribe,
    /// The device's page is, or is not, on screen, showing `agent_id`.
    PageVisibility {
        visible: bool,
        agent_id: Option<String>,
    },
}

/// What the router needs to remember about one session.
#[derive(Debug, Default)]
pub struct RouterState {
    hello_done: bool,
    push_capable: bool,
}

impl RouterState {
    pub fn hello_done(&self) -> bool {
        self.hello_done
    }

    /// Whether the device's hello listed [`PUSH_CAPABILITY`], so that it may be
    /// sent `push_status`.
    pub fn push_capable(&self) -> bool {
        self.push_capable
    }
}

fn error(code: &str, message: &str) -> Control {
    Control::Error {
        code: code.to_string(),
        message: message.to_string(),
        request_id: None,
    }
}

fn request_error(code: &str, message: &str, request_id: u32) -> Control {
    Control::Error {
        code: code.to_string(),
        message: message.to_string(),
        request_id: Some(request_id),
    }
}

/// The `hello_ack` this host answers with.
pub fn hello_ack(facts: &HostFacts<'_>) -> Control {
    let mut capabilities: Vec<String> = HOST_CAPABILITIES
        .iter()
        .map(|name| name.to_string())
        .collect();
    if facts.files_available {
        capabilities.push(FILES_CAPABILITY.to_string());
    }
    if facts.ide_available {
        capabilities.push(IDE_CAPABILITY.to_string());
    }
    if facts.sessions_available {
        capabilities.push(SESSIONS_CAPABILITY.to_string());
    }
    capabilities.push(UPLOAD_CAPABILITY.to_string());
    if facts.sessions_available {
        capabilities.push(OPEN_CAPABILITY.to_string());
    }
    // It is about the same folders, found the same way.
    if facts.files_available {
        capabilities.push(WORKSPACE_CAPABILITY.to_string());
    }
    capabilities.push(PUSH_CAPABILITY.to_string());
    Control::HelloAck {
        relay_protocol: RELAY_PROTOCOL_VERSION,
        app_version: facts.app_version.to_string(),
        rpc_protocol: RPC_PROTOCOL_VERSION,
        capabilities,
    }
}

fn ide_open_action(
    facts: &HostFacts<'_>,
    request_id: u32,
    stream_id: Option<u32>,
    app_version: Option<String>,
    proto_version: Option<u32>,
) -> RouterAction {
    if !facts.ide_available {
        return RouterAction::Reply(request_error(
            UNSUPPORTED,
            "this Zode was installed without its project server",
            request_id,
        ));
    }
    let (Some(stream_id), Some(app_version), Some(proto_version)) =
        (stream_id, app_version, proto_version)
    else {
        return RouterAction::Reply(request_error(
            error_code::MALFORMED,
            "a project request names a stream and the versions it speaks",
            request_id,
        ));
    };
    if let Some(problem) = client_stream_problem(stream_id) {
        return RouterAction::Reply(request_error(error_code::MALFORMED, problem, request_id));
    }
    if app_version != facts.app_version || proto_version != facts.proto_version {
        return RouterAction::Reply(request_error(
            error_code::VERSION,
            &format!(
                "This Zode is version {} (protocol {}) and the one asking is version {} \
                 (protocol {}). Update both to the same version to open a project.",
                facts.app_version, facts.proto_version, app_version, proto_version
            ),
            request_id,
        ));
    }
    RouterAction::OpenIde {
        request_id,
        stream_id,
    }
}

/// `request` is `None` when the message left out a folder it cannot do without.
fn files_action(
    facts: &HostFacts<'_>,
    request_id: u32,
    request: Option<FileRequest>,
) -> RouterAction {
    if !facts.files_available {
        return RouterAction::Reply(request_error(
            UNSUPPORTED,
            "this Zode does not serve that request",
            request_id,
        ));
    }
    match request {
        Some(request) => RouterAction::Files {
            request_id,
            request,
        },
        None => RouterAction::Reply(request_error(
            error_code::MALFORMED,
            "that request names a folder",
            request_id,
        )),
    }
}

fn sessions_action(
    facts: &HostFacts<'_>,
    request_id: u32,
    request: SessionRequest,
) -> RouterAction {
    if !facts.sessions_available {
        return RouterAction::Reply(request_error(
            UNSUPPORTED,
            "this Zode does not serve that request",
            request_id,
        ));
    }
    // What a device names is looked up in this host's own index, so an id that
    // could not be one is simply a session there is not. That goes for the id a
    // page is asked to start after as much as for one to open.
    let names_an_id_that_cannot_exist = match &request {
        SessionRequest::Resume { session_id, .. } => parse_wire_id(session_id).is_none(),
        SessionRequest::List { before, .. } => before
            .as_ref()
            .is_some_and(|cursor| parse_wire_id(&cursor.id).is_none()),
    };
    if names_an_id_that_cannot_exist {
        return RouterAction::Reply(request_error(
            error_code::NOT_FOUND,
            "there is no such session",
            request_id,
        ));
    }
    RouterAction::Sessions {
        request_id,
        request,
    }
}

/// A `terminal_open`, or an `agent_open` of `agent`, checked for its shape.
/// Which folder the id names is the host's to find.
fn open_action(
    facts: &HostFacts<'_>,
    request_id: u32,
    worktree_id: String,
    agent: Option<String>,
) -> RouterAction {
    // Opening rides on the same switch as session history: both act on the
    // app's windows, which only the running app has.
    if !facts.sessions_available {
        return RouterAction::Reply(request_error(
            UNSUPPORTED,
            "this Zode does not serve that request",
            request_id,
        ));
    }
    if worktree_id.is_empty() || worktree_id.len() > MAX_WORKTREE_ID_LEN {
        return RouterAction::Reply(request_error(
            error_code::MALFORMED,
            "that request names no folder",
            request_id,
        ));
    }
    let request = match agent {
        None => OpenRequest::Terminal { worktree_id },
        Some(agent) => match agent_from_wire(&agent) {
            Some(agent) => OpenRequest::Agent { worktree_id, agent },
            None => {
                return RouterAction::Reply(request_error(
                    UNSUPPORTED,
                    "this Zode does not open that agent for a device",
                    request_id,
                ));
            }
        },
    };
    RouterAction::Open {
        request_id,
        request,
    }
}

pub fn route_control(
    state: &mut RouterState,
    control: Control,
    facts: &HostFacts<'_>,
) -> Vec<RouterAction> {
    // The first thing a device says is hello, and nothing else is acted on
    // before it has: a session that skips it is not speaking this protocol.
    if !state.hello_done && !matches!(control, Control::Hello { .. } | Control::Ping) {
        return vec![RouterAction::Refuse(error(
            error_code::MALFORMED,
            "the first message must be hello",
        ))];
    }

    match control {
        Control::Hello {
            relay_protocol,
            capabilities,
            ..
        } => {
            if let Some(refusal) = reject_unknown_version(relay_protocol) {
                return vec![RouterAction::Refuse(refusal)];
            }
            state.hello_done = true;
            state.push_capable = capabilities
                .iter()
                .any(|capability| capability == PUSH_CAPABILITY);
            vec![RouterAction::Reply(hello_ack(facts))]
        }
        Control::Ping => vec![RouterAction::Reply(Control::Pong)],
        Control::Pong => Vec::new(),
        Control::TerminalAttach {
            terminal_id,
            stream_id,
        } => {
            if let Some(problem) = client_stream_problem(stream_id) {
                return vec![RouterAction::Reply(error(error_code::MALFORMED, problem))];
            }
            if terminal_id == WORKSPACE_CHANNEL_ID {
                return vec![if facts.files_available {
                    RouterAction::OpenWorkspace { stream_id }
                } else {
                    RouterAction::Reply(error(UNSUPPORTED, "this Zode does not serve that request"))
                }];
            }
            vec![RouterAction::Attach {
                terminal_id,
                stream_id,
            }]
        }
        Control::TerminalDetach { terminal_id } if terminal_id == WORKSPACE_CHANNEL_ID => {
            vec![RouterAction::CloseWorkspace]
        }
        Control::TerminalDetach { terminal_id } => vec![RouterAction::Detach { terminal_id }],
        Control::TerminalResized { terminal_id, .. } => {
            vec![RouterAction::ReportSize { terminal_id }]
        }
        Control::IdeOpen {
            request_id,
            stream_id,
            app_version,
            proto_version,
            ..
        } => vec![ide_open_action(
            facts,
            request_id,
            stream_id,
            app_version,
            proto_version,
        )],
        Control::FilesList {
            request_id,
            worktree_id,
            path,
        } => vec![files_action(
            facts,
            request_id,
            Some(FileRequest::List { worktree_id, path }),
        )],
        Control::FileRead {
            request_id,
            worktree_id,
            path,
        } => vec![files_action(
            facts,
            request_id,
            worktree_id.map(|worktree_id| FileRequest::Read { worktree_id, path }),
        )],
        Control::FileUpload {
            request_id,
            name,
            size,
            stream_id,
        } => {
            // Only the stream id is judged here. Everything else is refused by
            // the host, which then has to keep the stream to drop what follows.
            if let Some(problem) = client_stream_problem(stream_id) {
                return vec![RouterAction::Reply(request_error(
                    error_code::MALFORMED,
                    problem,
                    request_id,
                ))];
            }
            vec![RouterAction::Upload(UploadRequest {
                request_id,
                name,
                size,
                stream_id,
            })]
        }
        Control::DiffRequest {
            request_id,
            worktree_id,
        } => vec![files_action(
            facts,
            request_id,
            worktree_id.map(|worktree_id| FileRequest::Diff { worktree_id }),
        )],
        Control::SessionsList {
            request_id,
            before,
            limit,
        } => vec![sessions_action(
            facts,
            request_id,
            SessionRequest::List {
                before,
                limit: clamp_limit(limit),
            },
        )],
        Control::SessionResume {
            request_id,
            session_id,
            fork,
        } => vec![sessions_action(
            facts,
            request_id,
            SessionRequest::Resume { session_id, fork },
        )],
        Control::TerminalOpen {
            request_id,
            worktree_id,
        } => vec![open_action(facts, request_id, worktree_id, None)],
        Control::AgentOpen {
            request_id,
            worktree_id,
            agent,
        } => vec![open_action(facts, request_id, worktree_id, Some(agent))],
        Control::PushSubscribe { p256dh, auth } => {
            match PushSubscriptionKeys::decode(&p256dh, &auth) {
                Some(keys) => vec![RouterAction::PushSubscribe { keys }],
                None => vec![RouterAction::Reply(error(
                    error_code::MALFORMED,
                    "a push subscription carries a P-256 public key and a 16-byte secret",
                ))],
            }
        }
        Control::PushUnsubscribe => vec![RouterAction::PushUnsubscribe],
        Control::PageVisibility { visible, agent_id } => {
            if agent_id
                .as_ref()
                .is_some_and(|agent_id| agent_id.len() > MAX_VIEWED_AGENT_ID_LEN)
            {
                return vec![RouterAction::Reply(error(
                    error_code::MALFORMED,
                    "that is not an agent this host lists",
                ))];
            }
            vec![RouterAction::PageVisibility { visible, agent_id }]
        }
        // A peer's own error is its business; there is nothing to answer.
        Control::Error { .. } => Vec::new(),
        // Messages only this side sends. A device sending one is confused
        // about which end it is.
        Control::HelloAck { .. }
        | Control::AgentList { .. }
        | Control::AgentUpdate { .. }
        | Control::TerminalList { .. }
        | Control::TerminalAttached { .. }
        | Control::TerminalClosed { .. }
        | Control::IdeOpened { .. }
        | Control::FilesListReply { .. }
        | Control::FileReadReply { .. }
        | Control::FileUploaded { .. }
        | Control::TerminalOpened { .. }
        | Control::AgentOpened { .. }
        | Control::DiffReply { .. }
        | Control::SessionsListReply { .. }
        | Control::SessionResumed { .. }
        | Control::PushStatus { .. } => vec![RouterAction::Reply(error(
            error_code::MALFORMED,
            "that message is not one a device sends",
        ))],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_sessions::AgentKind;
    use remote_relay_protocol::SessionCursor;

    fn facts(ide_available: bool) -> HostFacts<'static> {
        HostFacts {
            app_version: "9.9.9",
            ide_available,
            files_available: false,
            sessions_available: false,
            proto_version: 68,
        }
    }

    fn sessions_facts() -> HostFacts<'static> {
        HostFacts {
            sessions_available: true,
            ..facts(false)
        }
    }

    fn sessions_list(
        request_id: u32,
        before: Option<SessionCursor>,
        limit: Option<u32>,
    ) -> Control {
        Control::SessionsList {
            request_id,
            before,
            limit,
        }
    }

    fn session_resume(request_id: u32, session_id: &str, fork: bool) -> Control {
        Control::SessionResume {
            request_id,
            session_id: session_id.into(),
            fork,
        }
    }

    fn files_facts() -> HostFacts<'static> {
        HostFacts {
            files_available: true,
            ..facts(false)
        }
    }

    fn hello(relay_protocol: u32) -> Control {
        Control::Hello {
            relay_protocol,
            app_version: "0.1.5".into(),
            rpc_protocol: 1,
            capabilities: vec!["terminal".into(), "files".into()],
        }
    }

    fn greeted() -> RouterState {
        let mut state = RouterState::default();
        route_control(&mut state, hello(RELAY_PROTOCOL_VERSION), &facts(false));
        state
    }

    fn error_code_of(action: &RouterAction) -> &str {
        match action {
            RouterAction::Reply(Control::Error { code, .. })
            | RouterAction::Refuse(Control::Error { code, .. }) => code,
            other => panic!("not an error: {other:?}"),
        }
    }

    #[test]
    fn hello_is_answered_with_this_hosts_version_and_only_what_it_serves() {
        let mut state = RouterState::default();
        let actions = route_control(&mut state, hello(1), &facts(false));
        assert_eq!(
            actions,
            vec![RouterAction::Reply(Control::HelloAck {
                relay_protocol: 1,
                app_version: "9.9.9".into(),
                rpc_protocol: 1,
                capabilities: vec!["terminal".into(), "upload".into(), "push".into()],
            })]
        );
        assert!(state.hello_done());
    }

    #[test]
    fn a_different_relay_protocol_is_refused_with_a_version_error() {
        let mut state = RouterState::default();
        let actions = route_control(&mut state, hello(2), &facts(false));
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], RouterAction::Refuse(_)));
        assert_eq!(error_code_of(&actions[0]), error_code::VERSION);
        assert!(!state.hello_done(), "a refused hello opens nothing");
    }

    #[test]
    fn nothing_is_acted_on_before_hello() {
        for message in [
            Control::TerminalAttach {
                terminal_id: "terminal-1".into(),
                stream_id: 1,
            },
            Control::TerminalDetach {
                terminal_id: "terminal-1".into(),
            },
            Control::FilesList {
                request_id: 1,
                worktree_id: None,
                path: "/".into(),
            },
        ] {
            let mut state = RouterState::default();
            let actions = route_control(&mut state, message, &facts(false));
            assert_eq!(actions.len(), 1);
            assert!(matches!(&actions[0], RouterAction::Refuse(_)));
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        }
    }

    #[test]
    fn a_ping_is_always_answered() {
        let mut fresh = RouterState::default();
        assert_eq!(
            route_control(&mut fresh, Control::Ping, &facts(false)),
            vec![RouterAction::Reply(Control::Pong)]
        );
        let mut greeted = greeted();
        assert_eq!(
            route_control(&mut greeted, Control::Ping, &facts(false)),
            vec![RouterAction::Reply(Control::Pong)]
        );
        assert!(route_control(&mut greeted, Control::Pong, &facts(false)).is_empty());
    }

    #[test]
    fn attach_and_detach_become_actions() {
        let mut state = greeted();
        assert_eq!(
            route_control(
                &mut state,
                Control::TerminalAttach {
                    terminal_id: "terminal-4".into(),
                    stream_id: 7
                },
                &facts(false)
            ),
            vec![RouterAction::Attach {
                terminal_id: "terminal-4".into(),
                stream_id: 7
            }]
        );
        assert_eq!(
            route_control(
                &mut state,
                Control::TerminalDetach {
                    terminal_id: "terminal-4".into()
                },
                &facts(false)
            ),
            vec![RouterAction::Detach {
                terminal_id: "terminal-4".into()
            }]
        );
    }

    #[test]
    fn stream_zero_is_not_a_data_stream() {
        let mut state = greeted();
        let actions = route_control(
            &mut state,
            Control::TerminalAttach {
                terminal_id: "terminal-4".into(),
                stream_id: 0,
            },
            &facts(false),
        );
        assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        assert!(
            matches!(&actions[0], RouterAction::Reply(_)),
            "the session survives"
        );
    }

    #[test]
    fn a_stream_in_the_hosts_range_is_not_one_a_device_may_pick() {
        let mut state = greeted();
        for stream_id in [HOST_STREAM_BASE, HOST_STREAM_BASE + 1, u32::MAX] {
            let actions = route_control(
                &mut state,
                Control::TerminalAttach {
                    terminal_id: "terminal-4".into(),
                    stream_id,
                },
                &facts(false),
            );
            assert_eq!(
                error_code_of(&actions[0]),
                error_code::MALFORMED,
                "{stream_id}"
            );
            assert!(matches!(&actions[0], RouterAction::Reply(_)));

            let actions = route_control(
                &mut state,
                ide_open(Some(stream_id), Some("9.9.9"), Some(68)),
                &facts(true),
            );
            assert_eq!(
                error_code_of(&actions[0]),
                error_code::MALFORMED,
                "{stream_id}"
            );
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error {
                    request_id: Some(5),
                    ..
                })
            ));
        }
        assert!(matches!(
            route_control(
                &mut state,
                Control::TerminalAttach {
                    terminal_id: "terminal-4".into(),
                    stream_id: HOST_STREAM_BASE - 1,
                },
                &facts(false),
            )[0],
            RouterAction::Attach { .. }
        ));
    }

    #[test]
    fn a_resize_request_is_answered_with_the_real_size_not_obeyed() {
        let mut state = greeted();
        assert_eq!(
            route_control(
                &mut state,
                Control::TerminalResized {
                    terminal_id: "terminal-4".into(),
                    columns: 10,
                    rows: 3
                },
                &facts(false)
            ),
            vec![RouterAction::ReportSize {
                terminal_id: "terminal-4".into()
            }]
        );
    }

    #[test]
    fn requests_this_host_does_not_serve_are_refused_by_name() {
        let mut state = greeted();
        let requests = [
            Control::FilesList {
                request_id: 2,
                worktree_id: None,
                path: "a".into(),
            },
            Control::FileRead {
                request_id: 3,
                worktree_id: Some("1".into()),
                path: "a".into(),
            },
            Control::DiffRequest {
                request_id: 4,
                worktree_id: Some("1".into()),
            },
        ];
        for (index, request) in requests.into_iter().enumerate() {
            let actions = route_control(&mut state, request, &facts(true));
            assert_eq!(actions.len(), 1);
            assert_eq!(error_code_of(&actions[0]), UNSUPPORTED);
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error { request_id: Some(id), .. }) if *id == index as u32 + 2
            ));
        }
    }

    #[test]
    fn messages_only_a_host_sends_are_refused_from_a_device() {
        let mut state = greeted();
        for message in [
            Control::AgentList { agents: vec![] },
            Control::TerminalList { terminals: vec![] },
            Control::TerminalClosed {
                terminal_id: "t".into(),
                exit_code: None,
            },
            hello_ack(&facts(false)),
        ] {
            let actions = route_control(&mut state, message, &facts(false));
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        }
    }

    #[test]
    fn an_error_from_the_device_is_not_answered() {
        let mut state = greeted();
        assert!(
            route_control(
                &mut state,
                Control::Error {
                    code: "internal".into(),
                    message: "x".into(),
                    request_id: None
                },
                &facts(false)
            )
            .is_empty()
        );
    }

    fn ide_open(stream_id: Option<u32>, app_version: Option<&str>, proto: Option<u32>) -> Control {
        Control::IdeOpen {
            request_id: 5,
            path: String::new(),
            line: None,
            stream_id,
            app_version: app_version.map(str::to_string),
            proto_version: proto,
        }
    }

    #[test]
    fn the_ide_capability_is_advertised_only_when_the_project_server_exists() {
        let mut with = RouterState::default();
        let actions = route_control(&mut with, hello(1), &facts(true));
        assert!(matches!(
            &actions[0],
            RouterAction::Reply(Control::HelloAck { capabilities, .. })
                if capabilities == &["terminal".to_string(), "ide".to_string(), "upload".to_string(), "push".to_string()]
        ));
        let mut without = RouterState::default();
        let actions = route_control(&mut without, hello(1), &facts(false));
        assert!(matches!(
            &actions[0],
            RouterAction::Reply(Control::HelloAck { capabilities, .. })
                if capabilities == &["terminal".to_string(), "upload".to_string(), "push".to_string()]
        ));
    }

    #[test]
    fn a_matching_project_request_becomes_an_action() {
        let mut state = greeted();
        assert_eq!(
            route_control(
                &mut state,
                ide_open(Some(3), Some("9.9.9"), Some(68)),
                &facts(true)
            ),
            vec![RouterAction::OpenIde {
                request_id: 5,
                stream_id: 3
            }]
        );
    }

    #[test]
    fn a_project_request_without_the_capability_is_unsupported_and_names_its_request() {
        let mut state = greeted();
        let actions = route_control(
            &mut state,
            ide_open(Some(3), Some("9.9.9"), Some(68)),
            &facts(false),
        );
        assert_eq!(error_code_of(&actions[0]), UNSUPPORTED);
        assert!(matches!(
            &actions[0],
            RouterAction::Reply(Control::Error {
                request_id: Some(5),
                ..
            })
        ));
    }

    #[test]
    fn a_project_request_from_another_build_gets_a_version_error_and_the_session_lives() {
        let mut state = greeted();
        for (app_version, proto) in [("9.9.8", 68), ("9.9.9", 67)] {
            let actions = route_control(
                &mut state,
                ide_open(Some(3), Some(app_version), Some(proto)),
                &facts(true),
            );
            assert_eq!(actions.len(), 1);
            assert!(
                matches!(&actions[0], RouterAction::Reply(_)),
                "a mismatch must not end the session, which still mirrors"
            );
            assert_eq!(error_code_of(&actions[0]), error_code::VERSION);
            let RouterAction::Reply(Control::Error {
                message,
                request_id,
                ..
            }) = &actions[0]
            else {
                panic!("not an error");
            };
            assert_eq!(*request_id, Some(5));
            assert!(
                message.contains("9.9.9") && message.contains("Update"),
                "{message}"
            );
            assert!(message.contains(app_version));
        }
    }

    #[test]
    fn a_project_request_missing_its_stream_or_versions_is_malformed() {
        let mut state = greeted();
        for request in [
            ide_open(None, Some("9.9.9"), Some(68)),
            ide_open(Some(0), Some("9.9.9"), Some(68)),
            ide_open(Some(3), None, Some(68)),
            ide_open(Some(3), Some("9.9.9"), None),
        ] {
            let actions = route_control(&mut state, request, &facts(true));
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
            assert!(matches!(&actions[0], RouterAction::Reply(_)));
        }
    }

    #[test]
    fn the_files_capability_is_advertised_only_when_files_are_served() {
        let mut with = RouterState::default();
        let actions = route_control(&mut with, hello(1), &files_facts());
        assert!(matches!(
            &actions[0],
            RouterAction::Reply(Control::HelloAck { capabilities, .. })
                if capabilities == &["terminal".to_string(), "files".to_string(), "upload".to_string(), "workspace".to_string(), "push".to_string()]
        ));
        let mut without = RouterState::default();
        let actions = route_control(&mut without, hello(1), &facts(false));
        assert!(matches!(
            &actions[0],
            RouterAction::Reply(Control::HelloAck { capabilities, .. })
                if capabilities == &["terminal".to_string(), "upload".to_string(), "push".to_string()]
        ));
    }

    #[test]
    fn the_workspace_channel_is_opened_and_closed_only_where_it_is_served() {
        let attach = |stream_id| Control::TerminalAttach {
            terminal_id: WORKSPACE_CHANNEL_ID.into(),
            stream_id,
        };
        let mut state = greeted();
        assert_eq!(
            route_control(&mut state, attach(3), &files_facts()),
            vec![RouterAction::OpenWorkspace { stream_id: 3 }]
        );
        let detach = Control::TerminalDetach {
            terminal_id: WORKSPACE_CHANNEL_ID.into(),
        };
        assert_eq!(
            route_control(&mut state, detach, &files_facts()),
            vec![RouterAction::CloseWorkspace]
        );
        let refused = |actions: Vec<RouterAction>, expected: &str| {
            assert!(
                matches!(
                    actions.as_slice(),
                    [RouterAction::Reply(Control::Error { code, .. })] if code == expected
                ),
                "{actions:?}"
            );
        };
        refused(
            route_control(&mut state, attach(3), &facts(false)),
            UNSUPPORTED,
        );
        refused(
            route_control(&mut state, attach(0), &files_facts()),
            error_code::MALFORMED,
        );
    }

    #[test]
    fn file_requests_become_actions_when_files_are_served() {
        let mut state = greeted();
        let list = route_control(
            &mut state,
            Control::FilesList {
                request_id: 2,
                worktree_id: Some("7".into()),
                path: "src".into(),
            },
            &files_facts(),
        );
        assert_eq!(
            list,
            vec![RouterAction::Files {
                request_id: 2,
                request: FileRequest::List {
                    worktree_id: Some("7".into()),
                    path: "src".into()
                }
            }]
        );
        let read = route_control(
            &mut state,
            Control::FileRead {
                request_id: 3,
                worktree_id: Some("7".into()),
                path: "a".into(),
            },
            &files_facts(),
        );
        assert!(matches!(
            &read[0],
            RouterAction::Files {
                request: FileRequest::Read { .. },
                ..
            }
        ));
        let diff = route_control(
            &mut state,
            Control::DiffRequest {
                request_id: 4,
                worktree_id: Some("7".into()),
            },
            &files_facts(),
        );
        assert!(matches!(
            &diff[0],
            RouterAction::Files {
                request: FileRequest::Diff { .. },
                ..
            }
        ));
    }

    #[test]
    fn sessions_comes_after_the_others_and_only_when_served_then_upload_open_and_push() {
        let advertised = |facts: &HostFacts<'_>| {
            let mut state = RouterState::default();
            let actions = route_control(&mut state, hello(1), facts);
            let [RouterAction::Reply(Control::HelloAck { capabilities, .. })] = &actions[..] else {
                panic!("{actions:?}");
            };
            capabilities.clone()
        };
        assert_eq!(advertised(&facts(false)), ["terminal", "upload", "push"]);
        assert_eq!(
            advertised(&sessions_facts()),
            ["terminal", "sessions", "upload", "open", "push"]
        );
        let everything = HostFacts {
            ide_available: true,
            files_available: true,
            sessions_available: true,
            ..facts(false)
        };
        assert_eq!(
            advertised(&everything),
            [
                "terminal",
                "files",
                "ide",
                "sessions",
                "upload",
                "open",
                "workspace",
                "push"
            ]
        );
    }

    #[test]
    fn session_requests_become_actions_when_sessions_are_served() {
        let mut state = greeted();
        let cursor = SessionCursor {
            updated_at: 1_760_572_800_000,
            id: "a".into(),
        };
        assert_eq!(
            route_control(
                &mut state,
                sessions_list(1, Some(cursor.clone()), Some(25)),
                &sessions_facts()
            ),
            vec![RouterAction::Sessions {
                request_id: 1,
                request: SessionRequest::List {
                    before: Some(cursor),
                    limit: 25
                }
            }]
        );
        assert_eq!(
            route_control(
                &mut state,
                session_resume(2, "0d6c6a52-9a3f-4a51-9f0e-6c1b2a3d4e5f", true),
                &sessions_facts()
            ),
            vec![RouterAction::Sessions {
                request_id: 2,
                request: SessionRequest::Resume {
                    session_id: "0d6c6a52-9a3f-4a51-9f0e-6c1b2a3d4e5f".into(),
                    fork: true
                }
            }]
        );
    }

    #[test]
    fn a_page_size_is_defaulted_and_clamped_before_the_host_sees_it() {
        let mut state = greeted();
        for (asked, wanted) in [
            (None, 50),
            (Some(0), 1),
            (Some(1), 1),
            (Some(200), 200),
            (Some(201), 200),
            (Some(u32::MAX), 200),
        ] {
            let actions =
                route_control(&mut state, sessions_list(1, None, asked), &sessions_facts());
            assert_eq!(
                actions,
                vec![RouterAction::Sessions {
                    request_id: 1,
                    request: SessionRequest::List {
                        before: None,
                        limit: wanted
                    }
                }],
                "{asked:?}"
            );
        }
    }

    #[test]
    fn session_requests_without_the_capability_are_unsupported_and_name_their_request() {
        let mut state = greeted();
        for (request_id, request) in [
            (6, sessions_list(6, None, None)),
            (7, session_resume(7, "a", false)),
        ] {
            let actions = route_control(&mut state, request, &facts(false));
            assert_eq!(actions.len(), 1);
            assert_eq!(error_code_of(&actions[0]), UNSUPPORTED);
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error { request_id: Some(id), .. }) if *id == request_id
            ));
        }
    }

    #[test]
    fn a_resume_naming_something_that_cannot_be_an_id_is_not_found_and_the_session_lives() {
        let mut state = greeted();
        for session_id in [
            "",
            "..",
            "a/b",
            "a b",
            "../../etc/passwd",
            "--resume",
            &"x".repeat(129),
        ] {
            let actions = route_control(
                &mut state,
                session_resume(8, session_id, false),
                &sessions_facts(),
            );
            assert_eq!(actions.len(), 1, "{session_id:?}");
            assert_eq!(error_code_of(&actions[0]), error_code::NOT_FOUND);
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error {
                    request_id: Some(8),
                    ..
                })
            ));
        }
    }

    #[test]
    fn a_page_cursor_naming_something_that_cannot_be_an_id_is_not_found_and_the_session_lives() {
        let mut state = greeted();
        for id in ["", "..", "../x", "-rf", "a b", &"x".repeat(129)] {
            let cursor = SessionCursor {
                updated_at: 1,
                id: id.into(),
            };
            let actions = route_control(
                &mut state,
                sessions_list(9, Some(cursor), None),
                &sessions_facts(),
            );
            assert_eq!(actions.len(), 1, "{id:?}");
            assert_eq!(error_code_of(&actions[0]), error_code::NOT_FOUND, "{id:?}");
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error {
                    request_id: Some(9),
                    ..
                })
            ));
        }
        let cursor = SessionCursor {
            updated_at: 1,
            id: "ses_1f2e3d4c".into(),
        };
        assert!(matches!(
            route_control(
                &mut state,
                sessions_list(10, Some(cursor), None),
                &sessions_facts()
            )[..],
            [RouterAction::Sessions { request_id: 10, .. }]
        ));
    }

    /// A remote host's sessions are named `{token}:{id}`, and both the id to
    /// open and the one a page starts after may be one. Anything else with a
    /// `:` in it names nothing.
    #[test]
    fn an_id_on_a_remote_host_is_routed_and_a_malformed_one_is_not_found() {
        let mut state = greeted();
        let remote = "0123456789ab:0d6c6a52-9a3f-4a51-9f0e-6c1b2a3d4e5f";
        assert!(matches!(
            route_control(
                &mut state,
                session_resume(11, remote, true),
                &sessions_facts()
            )[..],
            [RouterAction::Sessions { request_id: 11, .. }]
        ));
        let cursor = SessionCursor {
            updated_at: 1,
            id: remote.into(),
        };
        assert!(matches!(
            route_control(
                &mut state,
                sessions_list(12, Some(cursor), None),
                &sessions_facts()
            )[..],
            [RouterAction::Sessions { request_id: 12, .. }]
        ));
        for session_id in [
            "0123456789ab:",
            ":abc",
            "0123456789ab::abc",
            "0123456789AB:abc",
            "0123456789a:abc",
            "0123456789ab:../x",
            &format!("0123456789ab:{}", "x".repeat(129)),
        ] {
            let actions = route_control(
                &mut state,
                session_resume(13, session_id, false),
                &sessions_facts(),
            );
            assert_eq!(
                error_code_of(&actions[0]),
                error_code::NOT_FOUND,
                "{session_id:?}"
            );
        }
    }

    #[test]
    fn answers_to_session_requests_are_refused_from_a_device() {
        let mut state = greeted();
        for message in [
            Control::SessionsListReply {
                request_id: 1,
                sessions: Vec::new(),
                more: false,
                next: None,
                unavailable_hosts: Vec::new(),
            },
            Control::SessionResumed {
                request_id: 1,
                open_agent_id: None,
            },
        ] {
            let actions = route_control(&mut state, message, &sessions_facts());
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        }
    }

    #[test]
    fn nothing_about_sessions_is_acted_on_before_hello() {
        for message in [sessions_list(1, None, None), session_resume(2, "a", false)] {
            let mut state = RouterState::default();
            let actions = route_control(&mut state, message, &sessions_facts());
            assert!(matches!(&actions[0], RouterAction::Refuse(_)));
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        }
    }

    #[test]
    fn a_read_or_diff_that_names_no_folder_is_malformed_and_names_its_request() {
        let mut state = greeted();
        for (request_id, request) in [
            (
                3,
                Control::FileRead {
                    request_id: 3,
                    worktree_id: None,
                    path: "a".into(),
                },
            ),
            (
                4,
                Control::DiffRequest {
                    request_id: 4,
                    worktree_id: None,
                },
            ),
        ] {
            let actions = route_control(&mut state, request, &files_facts());
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
            assert!(matches!(
                &actions[0],
                RouterAction::Reply(Control::Error { request_id: Some(id), .. }) if *id == request_id
            ));
        }
    }

    fn hello_with(capabilities: &[&str]) -> Control {
        Control::Hello {
            relay_protocol: RELAY_PROTOCOL_VERSION,
            app_version: "0.1.5".into(),
            rpc_protocol: 1,
            capabilities: capabilities.iter().map(|name| name.to_string()).collect(),
        }
    }

    const P256DH: &str = concat!(
        // Split so the spell checker does not read a word into the key.
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkN",
        "toIAiw4"
    );
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    #[test]
    fn a_device_that_lists_push_may_be_told_the_push_status_and_others_may_not() {
        let mut modern = RouterState::default();
        route_control(
            &mut modern,
            hello_with(&["terminal", "push"]),
            &facts(false),
        );
        assert!(modern.push_capable());

        let mut old = RouterState::default();
        route_control(&mut old, hello_with(&["terminal", "files"]), &facts(false));
        assert!(!old.push_capable());

        let mut refused = RouterState::default();
        let mut too_new = hello_with(&["push"]);
        if let Control::Hello { relay_protocol, .. } = &mut too_new {
            *relay_protocol = 2;
        }
        route_control(&mut refused, too_new, &facts(false));
        assert!(!refused.push_capable(), "a refused hello says nothing");
    }

    #[test]
    fn a_push_subscription_with_usable_keys_becomes_an_action() {
        let mut state = greeted();
        let actions = route_control(
            &mut state,
            Control::PushSubscribe {
                p256dh: P256DH.into(),
                auth: AUTH.into(),
            },
            &facts(false),
        );
        let expected = PushSubscriptionKeys::decode(P256DH, AUTH).expect("the keys decode");
        assert_eq!(
            actions,
            vec![RouterAction::PushSubscribe { keys: expected }]
        );
        assert_eq!(
            route_control(&mut state, Control::PushUnsubscribe, &facts(false)),
            vec![RouterAction::PushUnsubscribe]
        );
    }

    #[test]
    fn push_keys_that_cannot_be_used_are_malformed_and_the_session_survives() {
        let mut state = greeted();
        for (p256dh, auth) in [
            ("short", AUTH),
            (P256DH, "short"),
            ("", ""),
            ("not base64 at all!", AUTH),
        ] {
            let actions = route_control(
                &mut state,
                Control::PushSubscribe {
                    p256dh: p256dh.into(),
                    auth: auth.into(),
                },
                &facts(false),
            );
            assert_eq!(actions.len(), 1);
            assert_eq!(
                error_code_of(&actions[0]),
                error_code::MALFORMED,
                "{p256dh} {auth}"
            );
            assert!(matches!(&actions[0], RouterAction::Reply(_)));
        }
    }

    #[test]
    fn page_visibility_becomes_an_action_unless_the_agent_id_is_absurd() {
        let mut state = greeted();
        assert_eq!(
            route_control(
                &mut state,
                Control::PageVisibility {
                    visible: true,
                    agent_id: Some("terminal-7".into()),
                },
                &facts(false),
            ),
            vec![RouterAction::PageVisibility {
                visible: true,
                agent_id: Some("terminal-7".into()),
            }]
        );
        assert_eq!(
            route_control(
                &mut state,
                Control::PageVisibility {
                    visible: false,
                    agent_id: None,
                },
                &facts(false),
            ),
            vec![RouterAction::PageVisibility {
                visible: false,
                agent_id: None,
            }]
        );
        let actions = route_control(
            &mut state,
            Control::PageVisibility {
                visible: true,
                agent_id: Some("x".repeat(MAX_VIEWED_AGENT_ID_LEN + 1)),
            },
            &facts(false),
        );
        assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        assert!(matches!(&actions[0], RouterAction::Reply(_)));
    }

    #[test]
    fn push_messages_are_not_acted_on_before_hello_and_push_status_is_not_a_devices_to_send() {
        for message in [
            Control::PushSubscribe {
                p256dh: P256DH.into(),
                auth: AUTH.into(),
            },
            Control::PushUnsubscribe,
            Control::PageVisibility {
                visible: true,
                agent_id: None,
            },
        ] {
            let mut state = RouterState::default();
            let actions = route_control(&mut state, message, &facts(false));
            assert!(matches!(&actions[0], RouterAction::Refuse(_)));
        }
        let mut state = greeted();
        let actions = route_control(
            &mut state,
            Control::PushStatus {
                enabled: true,
                reason: None,
            },
            &facts(false),
        );
        assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        assert!(matches!(&actions[0], RouterAction::Reply(_)));
    }

    fn file_upload(stream_id: u32) -> Control {
        Control::FileUpload {
            request_id: 12,
            name: "photo.png".into(),
            size: 3,
            stream_id,
        }
    }

    #[test]
    fn an_upload_becomes_an_action_with_what_the_device_declared() {
        let mut state = greeted();
        assert_eq!(
            route_control(&mut state, file_upload(7), &facts(false)),
            vec![RouterAction::Upload(UploadRequest {
                request_id: 12,
                name: "photo.png".into(),
                size: 3,
                stream_id: 7,
            })]
        );
    }

    #[test]
    fn an_upload_on_a_stream_a_device_may_not_pick_is_malformed_and_the_session_lives() {
        let mut state = greeted();
        for stream_id in [0, HOST_STREAM_BASE, u32::MAX] {
            let actions = route_control(&mut state, file_upload(stream_id), &facts(false));
            assert!(
                matches!(
                    &actions[..],
                    [RouterAction::Reply(Control::Error { code, request_id: Some(12), .. })]
                        if code == error_code::MALFORMED
                ),
                "{stream_id}: {actions:?}"
            );
        }
    }

    #[test]
    fn uploads_are_not_acted_on_before_hello_and_file_uploaded_is_not_a_devices_to_send() {
        let mut fresh = RouterState::default();
        let actions = route_control(&mut fresh, file_upload(7), &facts(false));
        assert!(matches!(&actions[0], RouterAction::Refuse(_)));

        let mut state = greeted();
        let actions = route_control(
            &mut state,
            Control::FileUploaded {
                request_id: 12,
                path: "/tmp/x".into(),
            },
            &facts(false),
        );
        assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
        assert!(matches!(&actions[0], RouterAction::Reply(_)));
    }

    fn terminal_open(worktree_id: &str) -> Control {
        Control::TerminalOpen {
            request_id: 21,
            worktree_id: worktree_id.into(),
        }
    }

    fn agent_open(worktree_id: &str, agent: &str) -> Control {
        Control::AgentOpen {
            request_id: 22,
            worktree_id: worktree_id.into(),
            agent: agent.into(),
        }
    }

    #[test]
    fn opens_become_actions_naming_the_folder_and_the_agent() {
        let mut state = greeted();
        assert_eq!(
            route_control(&mut state, terminal_open("3"), &sessions_facts()),
            vec![RouterAction::Open {
                request_id: 21,
                request: OpenRequest::Terminal {
                    worktree_id: "3".into()
                },
            }]
        );
        for (wire, agent) in [
            ("claude", AgentKind::Claude),
            ("codex", AgentKind::Codex),
            ("copilot", AgentKind::Copilot),
            ("opencode", AgentKind::OpenCode),
        ] {
            assert_eq!(
                route_control(
                    &mut state,
                    agent_open("0123456789ab:3", wire),
                    &sessions_facts()
                ),
                vec![RouterAction::Open {
                    request_id: 22,
                    request: OpenRequest::Agent {
                        worktree_id: "0123456789ab:3".into(),
                        agent,
                    },
                }],
                "{wire}"
            );
        }
    }

    #[test]
    fn an_open_with_no_folder_or_a_folder_id_too_long_to_be_one_is_malformed() {
        let mut state = greeted();
        let too_long = "7".repeat(MAX_WORKTREE_ID_LEN + 1);
        for control in [
            terminal_open(""),
            terminal_open(&too_long),
            agent_open("", "claude"),
            agent_open(&too_long, "claude"),
        ] {
            let actions = route_control(&mut state, control.clone(), &sessions_facts());
            assert!(
                matches!(&actions[..], [RouterAction::Reply(Control::Error { code, request_id: Some(_), .. })] if code == error_code::MALFORMED),
                "{control:?}: {actions:?}"
            );
        }
        assert!(state.hello_done(), "the session lives");
    }

    #[test]
    fn an_agent_this_host_does_not_open_for_a_device_is_unsupported() {
        let mut state = greeted();
        for agent in ["", "antigravity", "Claude", "gemini", "claude-acp"] {
            let actions = route_control(&mut state, agent_open("3", agent), &sessions_facts());
            assert_eq!(error_code_of(&actions[0]), UNSUPPORTED, "{agent:?}");
        }
    }

    #[test]
    fn opens_are_unsupported_on_a_host_that_does_not_announce_open() {
        let mut state = greeted();
        for control in [terminal_open("3"), agent_open("3", "claude")] {
            let actions = route_control(&mut state, control, &facts(false));
            assert_eq!(error_code_of(&actions[0]), UNSUPPORTED);
        }
    }

    #[test]
    fn opens_are_not_acted_on_before_hello_and_their_answers_are_not_a_devices_to_send() {
        let mut fresh = RouterState::default();
        let actions = route_control(&mut fresh, terminal_open("3"), &sessions_facts());
        assert!(matches!(&actions[0], RouterAction::Refuse(_)));

        let mut state = greeted();
        for control in [
            Control::TerminalOpened {
                request_id: 21,
                terminal_id: "terminal-1".into(),
            },
            Control::AgentOpened {
                request_id: 22,
                agent_id: "agent-1".into(),
            },
        ] {
            let actions = route_control(&mut state, control, &sessions_facts());
            assert_eq!(error_code_of(&actions[0]), error_code::MALFORMED);
            assert!(matches!(&actions[0], RouterAction::Reply(_)));
        }
    }

    #[test]
    fn open_is_announced_after_upload_and_only_with_sessions() {
        let advertised = |facts: &HostFacts<'_>| {
            let mut state = RouterState::default();
            let actions = route_control(&mut state, hello(1), facts);
            let RouterAction::Reply(Control::HelloAck { capabilities, .. }) = &actions[0] else {
                panic!("{actions:?}");
            };
            capabilities.clone()
        };
        assert_eq!(advertised(&facts(false)), ["terminal", "upload", "push"]);
        assert_eq!(
            advertised(&sessions_facts()),
            ["terminal", "sessions", "upload", "open", "push"]
        );
    }
}
