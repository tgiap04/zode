use anyhow::Result;
use collections::HashMap;
pub use ipc_channel::ipc;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct IpcHandshake {
    pub requests: ipc::IpcSender<CliRequest>,
    pub responses: ipc::IpcReceiver<CliResponse>,
}

/// Controls how CLI paths are opened — whether to reuse existing windows,
/// create new ones, or add to the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OpenBehavior {
    /// Consult the user's `cli_default_open_behavior` setting to choose between
    /// `ExistingWindow` or `Classic`.
    #[default]
    Default,
    /// Always create a new window. No matching against existing worktrees.
    /// Corresponds to `zed -n`.
    AlwaysNew,
    /// Match broadly including subdirectories, and fall back to any existing
    /// window if no worktree matched. Corresponds to `zed -a`.
    Add,
    /// Open directories as a new workspace in the current Zode window's sidebar.
    /// Reuse existing windows for files in open worktrees.
    /// Corresponds to `zed -e`.
    ExistingWindow,
    /// New window for directories, reuse existing window for files in open
    /// worktrees. The classic pre-sidebar behavior.
    /// Corresponds to `zed --classic`.
    Classic,
    /// Replace the content of an existing window with a new workspace.
    /// Corresponds to `zed -r`.
    Reuse,
}

/// The setting-level enum for configuring default behavior. This only has
/// two values because the other modes are always explicitly requested via
/// CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliBehaviorSetting {
    /// Open directories as a new workspace in the current Zode window's sidebar.
    ExistingWindow,
    /// Classic behavior: open directories in a new window, but reuse an
    /// existing window when opening files that are already part of an open
    /// project.
    NewWindow,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum CliRequest {
    Open {
        paths: Vec<String>,
        urls: Vec<String>,
        diff_paths: Vec<[String; 2]>,
        diff_all: bool,
        wsl: Option<String>,
        wait: bool,
        #[serde(default)]
        open_behavior: OpenBehavior,
        env: Option<HashMap<String, String>>,
        user_data_dir: Option<String>,
        dev_container: bool,
    },
    SetOpenBehavior {
        behavior: CliBehaviorSetting,
    },
    /// A [`ControlRequest`] as JSON. Requests are read as bytes in the order
    /// written here, so this one stays last, and what is asked is text inside it:
    /// an app older than the command can then say it does not know a request.
    Control {
        request: String,
    },
}

/// What `zode <subcommand>` asks of the running app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Whether to answer with JSON rather than with lines to read.
    pub json: bool,
    pub command: ControlCommand,
}

/// Paths are absolute, on the machine the project is on. An unknown field is an
/// error: an app that ignored one would do something other than what was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlCommand {
    WorktreeList {
        repository: String,
    },
    WorktreeCreate {
        repository: String,
        branch: String,
        base: Option<String>,
    },
    TerminalList,
    TerminalOpen {
        directory: String,
    },
    TerminalRead {
        id: u64,
        lines: Option<usize>,
    },
    TerminalSend {
        id: u64,
        text: String,
        enter: bool,
    },
    AgentList,
    AgentStart {
        agent: String,
        directory: String,
        prompt: Option<String>,
    },
    AgentSend {
        id: u64,
        text: String,
    },
    AgentRead {
        id: u64,
        lines: Option<usize>,
    },
    AutomationList,
    AutomationRun {
        id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum CliResponse {
    Ping,
    Stdout { message: String },
    Stderr { message: String },
    Exit { status: i32 },
    PromptOpenBehavior,
}

/// When Zode started not as an *.app but as a binary (e.g. local development),
/// there's a possibility to tell it to behave "regularly".
///
/// Note that in the main zed binary, this variable is unset after it's read for the first time,
/// therefore it should always be accessed through the `FORCE_CLI_MODE` static.
pub const FORCE_CLI_MODE_ENV_VAR_NAME: &str = "ZODE_FORCE_CLI_MODE";

/// Abstracts the transport for sending CLI responses (Zode → CLI).
///
/// Production code uses `IpcSender<CliResponse>`. Tests can provide in-memory
/// implementations to avoid OS-level IPC.
pub trait CliResponseSink: Send + 'static {
    fn send(&self, response: CliResponse) -> Result<()>;
}

impl CliResponseSink for ipc::IpcSender<CliResponse> {
    fn send(&self, response: CliResponse) -> Result<()> {
        ipc::IpcSender::send(self, response).map_err(|error| anyhow::anyhow!("{error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The requests as a command or app that has no control requests has them.
    #[derive(Debug, Serialize, Deserialize)]
    enum EarlierRequest {
        Open {
            paths: Vec<String>,
            urls: Vec<String>,
            diff_paths: Vec<[String; 2]>,
            diff_all: bool,
            wsl: Option<String>,
            wait: bool,
            #[serde(default)]
            open_behavior: OpenBehavior,
            env: Option<HashMap<String, String>>,
            user_data_dir: Option<String>,
            dev_container: bool,
        },
        SetOpenBehavior {
            behavior: CliBehaviorSetting,
        },
    }

    fn earlier_open() -> EarlierRequest {
        EarlierRequest::Open {
            paths: vec!["/project".to_string()],
            urls: Vec::new(),
            diff_paths: Vec::new(),
            diff_all: false,
            wsl: None,
            wait: true,
            open_behavior: OpenBehavior::Add,
            env: None,
            user_data_dir: None,
            dev_container: false,
        }
    }

    #[test]
    fn an_older_command_still_opens_files() {
        let (sender, receiver) = ipc::channel::<EarlierRequest>().expect("a channel");
        let receiver = receiver.to_opaque().to::<CliRequest>();
        sender.send(earlier_open()).expect("sent");
        match receiver.recv() {
            Ok(CliRequest::Open {
                paths,
                wait,
                open_behavior,
                ..
            }) => {
                assert_eq!(paths, ["/project"]);
                assert!(wait);
                assert_eq!(open_behavior, OpenBehavior::Add);
            }
            other => panic!("read as {other:?}"),
        }
        sender
            .send(EarlierRequest::SetOpenBehavior {
                behavior: CliBehaviorSetting::NewWindow,
            })
            .expect("sent");
        assert!(matches!(
            receiver.recv(),
            Ok(CliRequest::SetOpenBehavior {
                behavior: CliBehaviorSetting::NewWindow
            })
        ));
    }

    #[test]
    fn an_older_app_reads_what_a_newer_command_opens_and_refuses_the_rest() {
        let (sender, receiver) = ipc::channel::<CliRequest>().expect("a channel");
        let receiver = receiver.to_opaque().to::<EarlierRequest>();
        sender
            .send(CliRequest::Open {
                paths: vec!["/project".to_string()],
                urls: Vec::new(),
                diff_paths: Vec::new(),
                diff_all: false,
                wsl: None,
                wait: false,
                open_behavior: OpenBehavior::Default,
                env: None,
                user_data_dir: None,
                dev_container: false,
            })
            .expect("sent");
        assert!(matches!(receiver.recv(), Ok(EarlierRequest::Open { .. })));
        sender
            .send(CliRequest::Control {
                request: "{}".to_string(),
            })
            .expect("sent");
        assert!(matches!(receiver.recv(), Err(ipc::IpcError::Bincode(_))));
    }

    #[test]
    fn a_control_request_survives_the_way_there() {
        let request = ControlRequest {
            json: true,
            command: ControlCommand::TerminalSend {
                id: u64::MAX,
                text: "ls -a\n".to_string(),
                enter: true,
            },
        };
        let written = serde_json::to_string(&request).expect("written");
        let read: ControlRequest = serde_json::from_str(&written).expect("read");
        assert_eq!(read, request);
    }

    #[test]
    fn a_request_with_something_not_known_is_refused() {
        for written in [
            r#"{"json":false,"command":{"name":"agent_stop","id":1}}"#,
            r#"{"json":false,"command":{"name":"agent_send","id":1,"text":"a","submit":true}}"#,
        ] {
            assert!(
                serde_json::from_str::<ControlRequest>(written).is_err(),
                "{written} must not be taken for something else"
            );
        }
    }
}
