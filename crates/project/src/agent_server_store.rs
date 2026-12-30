use crate::agent_print_mode::{
    ANTIGRAVITY_PRINT_MODE, CLAUDE_CODE_PRINT_MODE, CODEX_PRINT_MODE, COPILOT_PRINT_MODE,
    DROID_PRINT_MODE, OPENCODE_PRINT_MODE, PI_PRINT_MODE, PrintMode,
};
use std::{
    any::Any,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use gpui::{
    AppContext as _, AsyncApp, Context, Entity, EventEmitter, SharedString, Subscription, Task,
};
use i18n::{Message, mark, tr_message};
use remote::RemoteClient;
use rpc::{
    AnyProtoClient, TypedEnvelope,
    proto::{self},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, SettingsStore};
use util::{ResultExt as _, debug_panic, paths::PathStyle};

use crate::ProjectEnvironment;
use crate::agent_bypass::{BypassCheck, CacheKey, PROBE_TIMEOUT};

use crate::worktree_store::WorktreeStore;

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq, JsonSchema)]
pub struct AgentServerCommand {
    #[serde(rename = "command")]
    pub path: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub env: Option<HashMap<String, String>>,
}

impl std::fmt::Debug for AgentServerCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let filtered_env = self.env.as_ref().map(|env| {
            env.iter()
                .map(|(k, v)| {
                    (
                        k,
                        if util::redact::should_redact(k) {
                            "[REDACTED]"
                        } else {
                            v
                        },
                    )
                })
                .collect::<Vec<_>>()
        });

        f.debug_struct("AgentServerCommand")
            .field("path", &self.path)
            .field("args", &self.args)
            .field("env", &filtered_env)
            .finish()
    }
}

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct AgentId(pub SharedString);

impl AgentId {
    pub fn new(id: impl Into<SharedString>) -> Self {
        AgentId(id.into())
    }
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<&'static str> for AgentId {
    fn from(value: &'static str) -> Self {
        AgentId(value.into())
    }
}

impl From<AgentId> for SharedString {
    fn from(value: AgentId) -> Self {
        value.0
    }
}

impl AsRef<str> for AgentId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for AgentId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExternalAgentSource {
    /// An `agent_servers` entry naming a command the user chose themselves.
    #[default]
    Custom,
    /// Ships with the editor — see [`BuiltinAgent`].
    Builtin,
}

/// What a CLI is started with so that it asks: see [`BuiltinAgent::ask_first`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AskFirst {
    pub args: &'static [&'static str],
    pub env: &'static [(&'static str, &'static str)],
}

/// An agent that ships with the editor.
///
/// Everything here is what running the agent as a terminal session needs, and
/// nothing more. There is deliberately no package or version to fetch: this build
/// runs the CLI the user installed and never downloads an agent, which is what
/// keeps any network call off the cold-start path of someone who never opens an
/// agent at all.
pub struct BuiltinAgent {
    pub id: &'static str,
    pub display_name: &'static str,
    /// The CLI the user installs themselves. Terminal mode runs this directly, and
    /// its presence is what the "not installed" prompt tests for.
    pub binary: &'static str,
    pub docs_url: &'static str,
    /// Install line for macOS/Linux and for Windows, taken from each vendor's docs.
    pub(crate) install_unix: &'static str,
    pub(crate) install_windows: &'static str,
    /// The flag this CLI takes to stop asking before it acts, or `None` if it
    /// has none.
    ///
    /// Deliberately has no `Default`: adding a sixth agent must not compile
    /// until somebody has decided what its auto-approve posture is. The
    /// values below are not equivalent to each other -- see the ones that say so.
    pub bypass_flag: Option<&'static str>,
    /// What makes this CLI ask before it acts even when the user's own settings
    /// for it say not to, or `None` if nothing is known to. An agent nobody
    /// watches is started with it, and not started at all without it.
    ///
    /// No `Default`, for the reason above, and never a guess: a wrong value
    /// starts an agent that acts on a stranger's text without asking.
    pub ask_first: Option<AskFirst>,
    /// How this CLI answers one prompt and exits, or `None` for an agent this
    /// editor never asks for a one-off answer. No `Default` either, for the
    /// same reason: an agent nobody has checked would run with its tools on.
    pub print_mode: Option<PrintMode>,
    /// The CLI's own command to update itself, read from its `--help`.
    pub update_command: Option<&'static str>,
    /// What a fresh session starts with, before any flag: the subcommand that
    /// opens the chat, for a CLI whose bare name does something else.
    pub launch_args: &'static [&'static str],
}

impl BuiltinAgent {
    pub fn install_command(&self) -> &'static str {
        self.install_command_for(PathStyle::local())
    }

    /// The install line for a host of `path_style`, which for a remote project
    /// is the remote's rather than this machine's: a Windows app connected to a
    /// WSL distro must offer the Linux installer.
    pub fn install_command_for(&self, path_style: PathStyle) -> &'static str {
        match path_style {
            PathStyle::Windows => self.install_windows,
            PathStyle::Posix => self.install_unix,
        }
    }

    fn missing(&self, path_style: PathStyle) -> AgentBinaryMissing {
        AgentBinaryMissing {
            agent: AgentId(self.id.into()),
            binary: self.binary,
            install_command: self.install_command_for(path_style),
            docs_url: self.docs_url,
        }
    }
}

pub const CLAUDE_CODE_AGENT_ID: &str = "claude-acp";
pub const CODEX_AGENT_ID: &str = "codex-acp";
/// Ids match the ACP registry's own, so a user who points `agent_servers` at the
/// registry entry lands on the same agent rather than a second copy of it.
pub const ANTIGRAVITY_AGENT_ID: &str = "antigravity-acp";
pub const COPILOT_AGENT_ID: &str = "github-copilot-cli";
/// opencode ships an `opencode acp` subcommand, but this editor no longer speaks
/// ACP, so matching that registry's ids like the three above would be following
/// a constraint that no longer applies here.
pub const OPENCODE_AGENT_ID: &str = "opencode";
pub const DROID_AGENT_ID: &str = "droid";
pub const PI_AGENT_ID: &str = "pi";
pub const GEMINI_AGENT_ID: &str = "gemini";
pub const CURSOR_AGENT_ID: &str = "cursor";
pub const AMP_AGENT_ID: &str = "amp";
pub const GOOSE_AGENT_ID: &str = "goose";
pub const QWEN_CODE_AGENT_ID: &str = "qwen-code";

pub const BUILTIN_AGENTS: &[BuiltinAgent] = &[
    BuiltinAgent {
        id: CLAUDE_CODE_AGENT_ID,
        display_name: "Claude Code",
        binary: "claude",
        docs_url: "https://code.claude.com/docs/en/setup",
        install_unix: "curl -fsSL https://claude.ai/install.sh | bash",
        install_windows: "irm https://claude.ai/install.ps1 | iex",
        bypass_flag: Some("--dangerously-skip-permissions"),
        // Run with 2.1.358, which refuses a mode it does not know; before 2.1.200
        // the only spelling was `default`. It outranks `permissions.defaultMode`;
        // tools the user allowed by a rule still run unasked.
        ask_first: Some(AskFirst {
            args: &["--permission-mode", "default"],
            env: &[],
        }),
        print_mode: Some(CLAUDE_CODE_PRINT_MODE),
        update_command: Some("claude update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: CODEX_AGENT_ID,
        display_name: "Codex",
        binary: "codex",
        docs_url: "https://developers.openai.com/codex/cli",
        install_unix: "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        install_windows: "powershell -ExecutionPolicy ByPass -c \"irm https://chatgpt.com/codex/install.ps1 | iex\"",
        // Not `--dangerously-bypass-approvals-and-sandbox`, which Codex's own
        // help calls EXTREMELY DANGEROUS: this one stops the asking but keeps
        // the workspace-write sandbox, which is the nearest thing to what the
        // other four do, since none of them has a sandbox to drop.
        bypass_flag: Some("--approve-for-me"),
        // Run with 0.165.0. They outrank `approval_policy` and the sandbox mode of
        // the user's config; what a read-only sandbox permits, and commands the
        // user's own rules allow, still run unasked.
        ask_first: Some(AskFirst {
            args: &[
                "--ask-for-approval",
                "on-request",
                "--sandbox",
                "read-only",
                "-c",
                "approvals_reviewer=user",
            ],
            env: &[],
        }),
        print_mode: Some(CODEX_PRINT_MODE),
        update_command: Some("codex update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: ANTIGRAVITY_AGENT_ID,
        display_name: "Antigravity",
        binary: "agy",
        docs_url: "https://antigravity.google/docs/cli/getting-started/",
        install_unix: "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        install_windows: "irm https://antigravity.google/cli/install.ps1 | iex",
        bypass_flag: Some("--dangerously-skip-permissions"),
        // Only a settings file makes `agy` ask, and nobody checked what it does to
        // an interactive start.
        ask_first: None,
        print_mode: Some(ANTIGRAVITY_PRINT_MODE),
        update_command: Some("agy update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: COPILOT_AGENT_ID,
        display_name: "Copilot",
        binary: "copilot",
        docs_url: "https://docs.github.com/copilot/how-tos/copilot-cli",
        install_unix: "curl -fsSL https://gh.io/copilot-install | bash",
        install_windows: "winget install GitHub.Copilot",
        bypass_flag: Some("--allow-all"),
        // Copilot asks by default, but takes no argument that outranks the
        // approvals the user saved.
        ask_first: None,
        print_mode: Some(COPILOT_PRINT_MODE),
        update_command: Some("copilot update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: OPENCODE_AGENT_ID,
        display_name: "opencode",
        binary: "opencode",
        docs_url: "https://opencode.ai/docs/",
        install_unix: "curl -fsSL https://opencode.ai/install | bash",
        // opencode publishes no PowerShell or winget one-liner; its docs lead
        // Windows users to WSL and then list choco, scoop and npm. npm is the one
        // most likely to already work on a machine running this editor.
        install_windows: "npm install -g opencode-ai",
        // Not the same posture as the other four, and the odd one out in this
        // table: `--auto` auto-approves everything *except* what the user has
        // explicitly denied, so a deny-list still holds under it.
        bypass_flag: Some("--auto"),
        // `OPENCODE_PERMISSION` is documented for opencode 1.x only, and nobody
        // checked that it outranks the user's config.
        ask_first: None,
        print_mode: Some(OPENCODE_PRINT_MODE),
        update_command: Some("opencode upgrade"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: DROID_AGENT_ID,
        display_name: "Droid",
        binary: "droid",
        docs_url: "https://docs.factory.ai/cli/getting-started/overview",
        install_unix: "curl -fsSL https://app.factory.ai/cli | sh",
        install_windows: "irm https://app.factory.ai/cli/windows | iex",
        // The interactive `droid` takes no autonomy flag (0.137): its levels
        // belong to `droid exec` and to the TUI's own mode switch.
        bypass_flag: None,
        // Only a settings file makes `droid` ask, and nobody checked what it does
        // to an interactive start.
        ask_first: None,
        print_mode: Some(DROID_PRINT_MODE),
        update_command: Some("droid update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: PI_AGENT_ID,
        display_name: "Pi",
        binary: "pi",
        docs_url: "https://pi.dev",
        install_unix: "curl -fsSL https://pi.dev/install.sh | sh",
        install_windows: "npm install -g @earendil-works/pi-coding-agent",
        // Pi never asks before it acts, so there is nothing to bypass.
        bypass_flag: None,
        // Pi never asks, whatever it is started with.
        ask_first: None,
        print_mode: Some(PI_PRINT_MODE),
        update_command: Some("pi update self"),
        launch_args: &[],
    },
    // The five below were checked against each CLI's own `--help`, run with a
    // throwaway `HOME`: Gemini CLI 0.74.1, Cursor Agent 2026.12.15-99da7c2,
    // Amp 0.0.1797912038, goose 1.64.0 and Qwen Code 0.30.9.
    BuiltinAgent {
        id: GEMINI_AGENT_ID,
        display_name: "Gemini CLI",
        binary: "gemini",
        docs_url: "https://geminicli.com/docs/",
        install_unix: "npm install -g @google/gemini-cli",
        install_windows: "npm install -g @google/gemini-cli",
        bypass_flag: Some("--yolo"),
        // From Gemini CLI's docs, not run. The user's own policy rules still apply.
        ask_first: Some(AskFirst {
            args: &["--approval-mode", "default"],
            env: &[],
        }),
        print_mode: None,
        // Gemini CLI has no update command: it updates itself, or through the
        // package manager that installed it, which this editor cannot tell.
        update_command: None,
        launch_args: &[],
    },
    BuiltinAgent {
        id: CURSOR_AGENT_ID,
        display_name: "Cursor",
        // The installer links `agent` too; `cursor-agent` is the name that
        // does not collide with anything else on a `PATH`.
        binary: "cursor-agent",
        docs_url: "https://cursor.com/docs/cli/overview",
        install_unix: "curl https://cursor.com/install -fsS | bash",
        install_windows: "irm 'https://cursor.com/install?win32=true' | iex",
        // Like opencode's `--auto`, not the others' posture: `--force` runs
        // every command "unless explicitly denied", so a deny rule still holds.
        bypass_flag: Some("--force"),
        // Unknown: Cursor's docs could not be read.
        ask_first: None,
        print_mode: None,
        update_command: Some("cursor-agent update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: AMP_AGENT_ID,
        display_name: "Amp",
        binary: "amp",
        docs_url: "https://ampcode.com/manual",
        install_unix: "curl -fsSL https://ampcode.com/install.sh | bash",
        install_windows: "irm https://ampcode.com/install.ps1 | iex",
        // Amp's `--help` lists no such flag, only the `amp.dangerouslyAllowAll`
        // setting, which this editor does not write.
        bypass_flag: None,
        // Amp never asks, whatever it is started with.
        ask_first: None,
        print_mode: None,
        update_command: Some("amp update"),
        launch_args: &[],
    },
    BuiltinAgent {
        id: GOOSE_AGENT_ID,
        display_name: "goose",
        binary: "goose",
        docs_url: "https://goose-docs.ai/docs/quickstart/",
        install_unix: "curl -fsSL https://github.com/aaif-goose/goose/releases/download/stable/download_cli.sh | bash",
        install_windows: "irm https://raw.githubusercontent.com/aaif-goose/goose/main/download_cli.ps1 | iex",
        // goose takes no such flag: how much it asks is `GOOSE_MODE`, from its
        // own config or the environment, and its default mode already acts
        // without asking.
        bypass_flag: None,
        // From goose's docs, not run: the environment outranks its config. A tool
        // the user marked "Always Allow" still runs unasked.
        ask_first: Some(AskFirst {
            args: &[],
            env: &[("GOOSE_MODE", "approve")],
        }),
        print_mode: None,
        update_command: Some("goose update"),
        // A bare `goose` opens `goose configure`; the chat is `goose session`.
        launch_args: &["session"],
    },
    BuiltinAgent {
        id: QWEN_CODE_AGENT_ID,
        display_name: "Qwen Code",
        binary: "qwen",
        docs_url: "https://qwenlm.github.io/qwen-code-docs/",
        install_unix: "curl -fsSL https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.sh | bash",
        install_windows: "irm https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.ps1 | iex",
        bypass_flag: Some("--yolo"),
        // From Qwen Code's docs, not run. Tools the user allowed still run unasked.
        ask_first: Some(AskFirst {
            args: &["--approval-mode", "default"],
            env: &[],
        }),
        print_mode: None,
        // Before 0.20 `qwen update` was read as a prompt; 0.30 lists the command.
        update_command: Some("qwen update"),
        launch_args: &[],
    },
];

pub fn builtin_agent(id: &str) -> Option<&'static BuiltinAgent> {
    crate::more_agents::known_agents().find(|agent| agent.id == id)
}

/// A remote server's answer to `LocateAgentCli`, as the launch path wants it.
///
/// The path is only ever stringified back into the terminal command, never
/// resolved here: on a Windows client a POSIX path is not `Path::is_absolute`,
/// so it is checked by the remote's own path style instead.
fn agent_binary_from_remote(
    builtin: &'static BuiltinAgent,
    path_style: PathStyle,
    path: Option<String>,
) -> Result<AgentBinary> {
    match path {
        None => Ok(AgentBinary::Missing(builtin.missing(path_style))),
        Some(path) if path_style.is_absolute(&path) => Ok(AgentBinary::Found(PathBuf::from(path))),
        Some(path) => bail!(tr_message!(
            "the remote server reported `{path}` for `{binary}`, which is not an absolute path",
            path,
            binary = builtin.binary
        )),
    }
}

/// A remote server's answer to `ProbeAgentBypassFlag`. An answer missing its
/// verdict is a server this client does not understand, and fails closed.
fn bypass_check_from_remote(
    flag: &'static str,
    binary: PathBuf,
    check: Option<proto::probe_agent_bypass_flag_response::Check>,
) -> BypassCheck {
    use proto::probe_agent_bypass_flag_response::Check;
    match check {
        Some(Check::Present(_)) => BypassCheck::Present,
        Some(Check::Absent(_)) => BypassCheck::Absent { flag, binary },
        Some(Check::Unprobed(unprobed)) => BypassCheck::Unprobed {
            reason: unprobed.reason.into(),
        },
        None => BypassCheck::Unprobed {
            reason: mark("the remote server sent no answer for the probe").into(),
        },
    }
}

const REMOTE_SERVER_OUT_OF_DATE: &str =
    mark("the remote server does not support agent terminals yet; reconnect to update it");

/// How long a client waits for `LocateAgentCli`. The server may have to load a
/// login shell before it can search that shell's `PATH`.
const REMOTE_LOCATE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a client waits for `ProbeAgentBypassFlag`: the server's own probe
/// budget, plus room for the round trip.
const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(PROBE_TIMEOUT.as_secs() + 5);

/// How long a client waits for `LocateAgentCli` with the OpenCode version: the
/// server finds the CLI first, then probes it.
const REMOTE_OPENCODE_VERSION_TIMEOUT: Duration =
    Duration::from_secs(REMOTE_LOCATE_TIMEOUT.as_secs() + PROBE_TIMEOUT.as_secs());

/// How long one print run of an agent CLI may take. A commit message from a
/// large diff takes a slow model well under a minute; this is the point past
/// which the CLI is stuck, most often on a login prompt it cannot show.
pub const PRINT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a CLI gets to list its models. Some ask their service.
const MODEL_LISTING_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a client waits for `RunAgentPrint`: the host's own budget, plus
/// room for finding the CLI and the round trip.
const REMOTE_PRINT_TIMEOUT: Duration = Duration::from_secs(PRINT_TIMEOUT.as_secs() + 30);

/// What a timed-out agent terminal request adds to "did not answer".
const REMOTE_AGENT_UNANSWERED: &str =
    mark("if it predates agent terminals, reconnect to update it");

/// A server built before a request existed answers it with "no handler
/// registered". Said as `out_of_date` instead, in terms the user can act on,
/// since the fix is a reconnect, which fetches the server matching this app.
pub(crate) fn name_out_of_date_server(error: anyhow::Error, out_of_date: &str) -> anyhow::Error {
    if format!("{error:#}").contains("no handler registered") {
        anyhow::anyhow!(Message::from(out_of_date))
    } else {
        error
    }
}

/// `request`, unless `timer` fires first.
///
/// A server built before a request existed may drop it without a word -- its
/// message loop has no type to decode it into -- so without a deadline the
/// caller would wait on it forever. `out_of_date` replaces the answer of a
/// server that says it has no handler; `if_unanswered` is what a timeout adds
/// after "did not answer", and must not claim the server is old: a current one
/// that is merely slow ends the same way.
pub(crate) async fn remote_request_within<T>(
    request: impl Future<Output = Result<T>>,
    timer: impl Future<Output = ()>,
    timeout: Duration,
    out_of_date: &str,
    if_unanswered: &str,
) -> Result<T> {
    match futures::future::select(std::pin::pin!(request), std::pin::pin!(timer)).await {
        futures::future::Either::Left((response, _)) => {
            response.map_err(|error| name_out_of_date_server(error, out_of_date))
        }
        futures::future::Either::Right(_) => Err(anyhow::anyhow!(tr_message!(
            "the remote server did not answer within {seconds}s; {if_unanswered}",
            seconds = timeout.as_secs(),
            if_unanswered = Message::from(if_unanswered)
        ))),
    }
}

async fn remote_agent_request<T>(
    request: impl Future<Output = Result<T>>,
    timer: impl Future<Output = ()>,
    timeout: Duration,
) -> Result<T> {
    remote_request_within(
        request,
        timer,
        timeout,
        REMOTE_SERVER_OUT_OF_DATE,
        REMOTE_AGENT_UNANSWERED,
    )
    .await
}

/// Looks `binary` up in `search_path`, which is meant to be the `PATH` of the
/// user's own shell rather than the one this process was started with.
///
/// The process `PATH` is only a fallback for when the shell environment could not
/// be loaded at all: reporting "not installed" because a login shell failed is a
/// worse answer than searching a narrower `PATH`.
pub(crate) fn locate_binary(
    binary: &str,
    search_path: Option<String>,
    skip_windows_drives: bool,
) -> Option<PathBuf> {
    let search_path = search_path
        .filter(|path| !path.is_empty())
        .or_else(|| std::env::var("PATH").ok())?;
    // Applied after the fallback, so the process `PATH` of a server running
    // inside WSL is held to the same rule as the shell's.
    let search_path = if skip_windows_drives {
        without_windows_drive_mounts(&search_path)
    } else {
        search_path
    };
    // `cwd` only affects relative `PATH` entries, which are vanishingly rare; an
    // unreadable working directory must not fail the lookup.
    let cwd = std::env::current_dir().unwrap_or_default();
    which::which_in(binary, Some(search_path), cwd).ok()
}

/// The update command of every built-in agent whose CLI is on this machine's
/// `PATH`. Blocking: it searches the `PATH` once per agent.
pub fn installed_agent_update_commands() -> Vec<&'static str> {
    BUILTIN_AGENTS
        .iter()
        .filter_map(|agent| {
            let command = agent.update_command?;
            locate_binary(agent.binary, None, false).map(|_| command)
        })
        .collect()
}

/// `search_path` without the Windows drives WSL mounts under `/mnt/<letter>/`.
///
/// WSL appends the Windows `PATH` to the distro's by default, so a Windows-side
/// `claude.cmd` shim or npm global would otherwise satisfy the lookup and the
/// terminal would run a Windows program against Linux paths.
pub(crate) fn without_windows_drive_mounts(search_path: &str) -> String {
    search_path
        .split(':')
        .filter(|entry| !is_windows_drive_mount(entry))
        .collect::<Vec<_>>()
        .join(":")
}

fn is_windows_drive_mount(entry: &str) -> bool {
    let Some(rest) = entry.strip_prefix("/mnt/") else {
        return false;
    };
    let mut chars = rest.chars();
    chars
        .next()
        .is_some_and(|drive| drive.is_ascii_alphabetic())
        && chars.next().is_none_or(|separator| separator == '/')
}

/// Everything the UI needs to tell the user how to install a missing CLI, without
/// having to know which agent it is asking about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentBinaryMissing {
    pub agent: AgentId,
    pub binary: &'static str,
    pub install_command: &'static str,
    pub docs_url: &'static str,
}

/// A missing CLI is an expected state with a screen of its own, not a failure — so
/// it rides back as a value. The surrounding `Result` is reserved for a resolution
/// that genuinely could not be performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentBinary {
    Found(PathBuf),
    Missing(AgentBinaryMissing),
}

pub trait ExternalAgentServer {
    fn get_command(
        &self,
        extra_args: Vec<String>,
        extra_env: HashMap<String, String>,
        cx: &mut AsyncApp,
    ) -> Task<Result<AgentServerCommand>>;

    fn version(&self) -> Option<&SharedString> {
        None
    }

    fn take_new_version_available_tx(&mut self) -> Option<watch::Sender<Option<String>>> {
        None
    }

    fn set_new_version_available_tx(&mut self, _tx: watch::Sender<Option<String>>) {}

    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

enum AgentServerStoreState {
    Local {
        project_environment: Entity<ProjectEnvironment>,
        downstream_client: Option<(u64, AnyProtoClient)>,
        settings: Option<AllAgentServersSettings>,
        _subscriptions: Vec<Subscription>,
    },
    Remote {
        project_id: u64,
        upstream_client: Entity<RemoteClient>,
        worktree_store: Entity<WorktreeStore>,
    },
    Collab,
}

pub struct ExternalAgentEntry {
    server: Box<dyn ExternalAgentServer>,
    icon: Option<SharedString>,
    display_name: Option<SharedString>,
    pub source: ExternalAgentSource,
}

impl ExternalAgentEntry {
    pub fn new(
        server: Box<dyn ExternalAgentServer>,
        source: ExternalAgentSource,
        icon: Option<SharedString>,
        display_name: Option<SharedString>,
    ) -> Self {
        Self {
            server,
            icon,
            display_name,
            source,
        }
    }
}

pub struct AgentServerStore {
    state: AgentServerStoreState,
    pub external_agents: HashMap<AgentId, ExternalAgentEntry>,
    /// Probe answers for this run. See `agent_bypass` for why this is keyed by
    /// the binary on disk rather than by a version.
    bypass_flags: crate::agent_bypass::BypassFlagCache,
    /// `opencode --version` answers for this run, keyed like `bypass_flags`.
    opencode_versions: HashMap<CacheKey, String>,
    /// Print runs remote clients asked this host for, by client and the
    /// client's own run id, each with what stops it.
    print_runs: HashMap<(proto::PeerId, u64), futures::channel::oneshot::Sender<()>>,
    /// Stands in for the shell `PATH` when the shell environment carries none,
    /// which under test is always.
    #[cfg(any(test, feature = "test-support"))]
    search_path_override: Option<String>,
}

pub struct AgentServersUpdated;

impl EventEmitter<AgentServersUpdated> for AgentServerStore {}

impl AgentServerStore {
    pub fn agent_icon(&self, id: &AgentId) -> Option<SharedString> {
        self.external_agents
            .get(id)
            .and_then(|entry| entry.icon.clone())
    }

    pub fn agent_source(&self, name: &AgentId) -> Option<ExternalAgentSource> {
        self.external_agents.get(name).map(|entry| entry.source)
    }
}

impl AgentServerStore {
    pub fn agent_display_name(&self, name: &AgentId) -> Option<SharedString> {
        self.external_agents
            .get(name)
            .and_then(|entry| entry.display_name.clone())
    }

    pub fn init_remote(session: &AnyProtoClient) {
        session.add_entity_message_handler(Self::handle_external_agents_updated);
        session.add_entity_message_handler(Self::handle_new_version_available);
    }

    pub fn init_headless(session: &AnyProtoClient) {
        session.add_entity_request_handler(Self::handle_get_agent_server_command);
        session.add_entity_request_handler(Self::handle_locate_agent_cli);
        session.add_entity_request_handler(Self::handle_probe_agent_bypass_flag);
        session.add_entity_request_handler(Self::handle_run_agent_print);
        session.add_entity_message_handler(Self::handle_cancel_agent_print);
    }

    fn agent_servers_settings_changed(&mut self, cx: &mut Context<Self>) {
        let AgentServerStoreState::Local {
            settings: old_settings,
            ..
        } = &mut self.state
        else {
            debug_panic!(
                "should not be subscribed to agent server settings changes in non-local project"
            );
            return;
        };

        let new_settings = cx
            .global::<SettingsStore>()
            .get::<AllAgentServersSettings>(None)
            .clone();
        if Some(&new_settings) == old_settings.as_ref() {
            return;
        }

        self.reregister_agents(cx);
    }

    fn reregister_agents(&mut self, cx: &mut Context<Self>) {
        let AgentServerStoreState::Local {
            project_environment,
            downstream_client,
            settings: old_settings,
            ..
        } = &mut self.state
        else {
            debug_panic!("Non-local projects should never attempt to reregister. This is a bug!");

            return;
        };

        let new_settings = cx
            .global::<SettingsStore>()
            .get::<AllAgentServersSettings>(None)
            .clone();

        // Drain the existing versioned agents, extracting reconnect state
        // from any active connection so we can preserve it or trigger a
        // reconnect when the version changes.
        let mut old_versioned_agents: HashMap<
            AgentId,
            (SharedString, watch::Sender<Option<String>>),
        > = HashMap::default();
        for (name, mut entry) in self.external_agents.drain() {
            if let Some(version) = entry.server.version().cloned() {
                if let Some(tx) = entry.server.take_new_version_available_tx() {
                    old_versioned_agents.insert(name, (version, tx));
                }
            }
        }

        for (name, settings) in new_settings.iter() {
            match settings {
                CustomAgentServerSettings::Custom { command, .. } => {
                    let agent_name = AgentId(name.clone().into());
                    self.external_agents.insert(
                        agent_name.clone(),
                        ExternalAgentEntry::new(
                            Box::new(LocalCustomAgent {
                                command: command.clone(),
                                project_environment: project_environment.clone(),
                            }) as Box<dyn ExternalAgentServer>,
                            ExternalAgentSource::Custom,
                            None,
                            None,
                        ),
                    );
                }
            }
        }

        // For each rebuilt versioned agent, compare the version. If it
        // changed, notify the active connection to reconnect. Otherwise,
        // transfer the channel to the new entry so future updates can use it.
        for (name, entry) in &mut self.external_agents {
            let Some((old_version, mut tx)) = old_versioned_agents.remove(name) else {
                continue;
            };
            let Some(new_version) = entry.server.version() else {
                continue;
            };

            if new_version != &old_version {
                tx.send(Some(new_version.to_string())).ok();
            } else {
                entry.server.set_new_version_available_tx(tx);
            }
        }

        *old_settings = Some(new_settings);

        if let Some((project_id, downstream_client)) = downstream_client {
            downstream_client
                .send(proto::ExternalAgentsUpdated {
                    project_id: *project_id,
                    names: self
                        .external_agents
                        .keys()
                        .map(|name| name.to_string())
                        .collect(),
                })
                .log_err();
        }
        cx.emit(AgentServersUpdated);
    }

    pub fn local(project_environment: Entity<ProjectEnvironment>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(|this, cx| {
                this.agent_servers_settings_changed(cx);
            }),
            // The CLIs run in process groups of their own, which no hang-up
            // reaches when this process goes: end them on the way out.
            cx.on_app_quit(|_, _| {
                crate::agent_print_mode::kill_running_print_runs();
                async {}
            }),
        ];
        let mut this = Self {
            bypass_flags: Default::default(),
            opencode_versions: Default::default(),
            print_runs: HashMap::default(),
            #[cfg(any(test, feature = "test-support"))]
            search_path_override: None,
            state: AgentServerStoreState::Local {
                project_environment,
                downstream_client: None,
                settings: None,
                _subscriptions: subscriptions,
            },
            external_agents: HashMap::default(),
        };
        if let Some(_events) = extension::ExtensionEvents::try_global(cx) {}
        this.agent_servers_settings_changed(cx);
        this
    }

    pub(crate) fn remote(
        project_id: u64,
        upstream_client: Entity<RemoteClient>,
        worktree_store: Entity<WorktreeStore>,
    ) -> Self {
        Self {
            bypass_flags: Default::default(),
            opencode_versions: Default::default(),
            print_runs: HashMap::default(),
            #[cfg(any(test, feature = "test-support"))]
            search_path_override: None,
            state: AgentServerStoreState::Remote {
                project_id,
                upstream_client,
                worktree_store,
            },
            external_agents: HashMap::default(),
        }
    }

    pub fn collab() -> Self {
        Self {
            bypass_flags: Default::default(),
            opencode_versions: Default::default(),
            print_runs: HashMap::default(),
            #[cfg(any(test, feature = "test-support"))]
            search_path_override: None,
            state: AgentServerStoreState::Collab,
            external_agents: HashMap::default(),
        }
    }

    pub fn shared(&mut self, project_id: u64, client: AnyProtoClient, cx: &mut Context<Self>) {
        match &mut self.state {
            AgentServerStoreState::Local {
                downstream_client, ..
            } => {
                *downstream_client = Some((project_id, client.clone()));
                // Send the current list of external agents downstream, but only after a delay,
                // to avoid having the message arrive before the downstream project's agent server store
                // sets up its handlers.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let names = this.update(cx, |this, _| {
                        this.external_agents()
                            .map(|name| name.to_string())
                            .collect()
                    })?;
                    client
                        .send(proto::ExternalAgentsUpdated { project_id, names })
                        .log_err();
                    anyhow::Ok(())
                })
                .detach();
            }
            AgentServerStoreState::Remote { .. } => {
                debug_panic!(
                    "external agents over collab not implemented, remote project should not be shared"
                );
            }
            AgentServerStoreState::Collab => {
                debug_panic!("external agents over collab not implemented, should not be shared");
            }
        }
    }

    pub fn get_external_agent(
        &mut self,
        name: &AgentId,
    ) -> Option<&mut (dyn ExternalAgentServer + 'static)> {
        self.external_agents
            .get_mut(name)
            .map(|entry| entry.server.as_mut())
    }

    /// Whether `agent`'s installed binary still takes the flag this editor would
    /// pass it to stop the permission prompts.
    ///
    /// Fails closed. Only `Present` may be read as permission to add the flag:
    /// an agent with no mapping, an unreadable binary, a spawn that fails and a
    /// probe that runs long all answer something else. See `agent_bypass` for
    /// why a mapping that has gone stale has to surface here, as a refusal,
    /// rather than as a launch that quietly goes on asking.
    pub fn verify_bypass_flag(
        &mut self,
        agent: &AgentId,
        binary: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<BypassCheck> {
        let Some(flag) = builtin_agent(agent.as_ref()).and_then(|builtin| builtin.bypass_flag)
        else {
            return Task::ready(BypassCheck::Unprobed {
                reason: tr_message!("`{agent}` has no auto-approve flag recorded", agent),
            });
        };
        let environment =
            match &self.state {
                AgentServerStoreState::Remote {
                    project_id,
                    upstream_client,
                    ..
                } => {
                    // Forwarded before the cache key is built: that key stats
                    // `binary` on this machine, where a remote path names nothing
                    // (or worse, something else). The server keeps its own cache.
                    let request = upstream_client.read(cx).proto_client().request(
                        proto::ProbeAgentBypassFlag {
                            project_id: *project_id,
                            agent_id: agent.to_string(),
                            binary: binary.to_string_lossy().into_owned(),
                        },
                    );
                    let timer = cx.background_executor().timer(REMOTE_PROBE_TIMEOUT);
                    return cx.spawn(async move |_, _| {
                        match remote_agent_request(request, timer, REMOTE_PROBE_TIMEOUT).await {
                            Ok(response) => bypass_check_from_remote(flag, binary, response.check),
                            Err(error) => BypassCheck::Unprobed {
                                reason: Message::of(&error),
                            },
                        }
                    });
                }
                AgentServerStoreState::Local {
                    project_environment,
                    ..
                } => Some(project_environment.downgrade()),
                AgentServerStoreState::Collab => None,
            };
        let Some(key) = CacheKey::for_binary(&binary) else {
            return Task::ready(BypassCheck::Unprobed {
                reason: tr_message!("could not read `{binary}`", binary = binary.display()),
            });
        };
        if let Some(present) = self.bypass_flags.get(&key) {
            return Task::ready(Self::decide(present, flag, binary));
        }

        let search_path_override = self.search_path_override();
        cx.spawn(async move |this, cx| {
            // The `PATH` the CLI was found on, not this process's. An npm or nvm
            // install is a `#!/usr/bin/env node` script, and `env` finds no
            // `node` on the minimal `PATH` a GUI app (or a server started by
            // `wsl.exe`) inherits.
            let environment = environment.and_then(|environment| {
                environment
                    .update(cx, |environment, cx| environment.default_environment(cx))
                    .log_err()
            });
            let environment = match environment {
                Some(environment) => environment.await.unwrap_or_default(),
                None => HashMap::default(),
            };
            let search_path = environment
                .get("PATH")
                .filter(|path| !path.is_empty())
                .cloned()
                .or(search_path_override);

            let probe = cx.background_spawn({
                let binary = binary.clone();
                async move {
                    let mut command = util::command::new_command(&binary);
                    // Without this the 5s timer below only stops *waiting*: the
                    // dropped future drops the `Child`, and a wedged `--help`
                    // outlives the app, one per launch. `kill_on_drop` defaults
                    // to false (`util::command`), which is why every other
                    // spawn site in this tree sets it.
                    command.arg("--help").kill_on_drop(true);
                    if let Some(search_path) = search_path {
                        command.env("PATH", search_path);
                    }
                    command.output().await
                }
            });
            let timer = cx.background_executor().timer(PROBE_TIMEOUT);

            let output = match futures::future::select(Box::pin(probe), Box::pin(timer)).await {
                futures::future::Either::Left((output, _)) => output,
                // The probe loses the race. Refusing beats holding a launch open
                // on a binary that is not answering.
                futures::future::Either::Right(_) => {
                    return BypassCheck::Unprobed {
                        reason: tr_message!(
                            "`{binary} --help` did not answer within {seconds}s",
                            binary = binary.display(),
                            seconds = PROBE_TIMEOUT.as_secs()
                        ),
                    };
                }
            };

            let output = match output {
                Ok(output) => output,
                // A spawn that failed is not evidence the flag is gone, and it is
                // certainly not evidence it is there.
                Err(error) => {
                    return BypassCheck::Unprobed {
                        reason: tr_message!(
                            "could not run `{binary} --help`: {error}",
                            binary = binary.display(),
                            error
                        ),
                    };
                }
            };

            let help = crate::agent_bypass::help_text(&output.stdout, &output.stderr);
            // A failure that printed no option line at all -- `env: node: No
            // such file or directory` and exit 127, say -- never reached the
            // CLI's own help, so it says nothing about the flag. Reading it as
            // `Absent` would tell the reader the flag was renamed. Option lines
            // are what `flag_present` reads, so a help page that exits non-zero
            // is still read as one.
            let printed_options = help.lines().any(|line| line.trim_start().starts_with('-'));
            if !output.status.success() && !printed_options {
                return BypassCheck::Unprobed {
                    reason: tr_message!(
                        "`{binary} --help` failed ({status}) without printing any help",
                        binary = binary.display(),
                        status = output.status
                    ),
                };
            }
            let present = crate::agent_bypass::flag_present(&help, flag);
            this.update(cx, |this, _| this.bypass_flags.insert(key, present))
                .log_err();
            Self::decide(present, flag, binary)
        })
    }

    fn decide(present: bool, flag: &'static str, binary: PathBuf) -> BypassCheck {
        if present {
            BypassCheck::Present
        } else {
            BypassCheck::Absent { flag, binary }
        }
    }

    /// Locates the agent's own CLI — the one terminal mode runs, and the one the
    /// "not installed" screen asks about.
    ///
    /// The lookup goes through [`ProjectEnvironment`] rather than the process
    /// environment on purpose. A GUI application on macOS starts with a minimal
    /// `PATH`, so the native Claude Code installer's `~/.local/bin/claude` is
    /// invisible to `which` unless the user's real shell environment is loaded
    /// first — checking the process `PATH` reports "not installed" on a machine
    /// where the CLI is installed and working.
    ///
    /// The environment task is shared and cached by `ProjectEnvironment`, so the
    /// login shell is spawned at most once; this is still called on demand rather
    /// than at startup, since nothing before the first click needs the answer.
    /// [`Self::recheck_agent_binary`] is the one lookup that loads it afresh.
    pub fn resolve_agent_binary(
        &self,
        agent: &AgentId,
        cx: &mut Context<Self>,
    ) -> Task<Result<AgentBinary>> {
        self.locate_agent_binary(agent, false, cx)
    }

    /// [`Self::resolve_agent_binary`] for "Check Again": the shell environment
    /// is loaded from a new shell first, so a CLI installed since the last
    /// lookup, whose folder only a fresh profile puts on `PATH`, is found.
    ///
    /// Only asked for, never done on any miss: terminals, git and language
    /// servers share that environment, and a CLI that stays uninstalled would
    /// otherwise cost each of them a new login shell.
    pub fn recheck_agent_binary(
        &self,
        agent: &AgentId,
        cx: &mut Context<Self>,
    ) -> Task<Result<AgentBinary>> {
        self.locate_agent_binary(agent, true, cx)
    }

    fn locate_agent_binary(
        &self,
        agent: &AgentId,
        afresh: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<AgentBinary>> {
        let Some(builtin) = builtin_agent(agent.as_ref()) else {
            return Task::ready(Err(anyhow::anyhow!(
                "agent `{agent}` has no CLI of its own to locate"
            )));
        };

        let project_environment = match &self.state {
            AgentServerStoreState::Local {
                project_environment,
                ..
            } => project_environment,
            AgentServerStoreState::Remote {
                project_id,
                upstream_client,
                ..
            } => {
                let upstream_client = upstream_client.read(cx);
                // The CLI lives on the remote host, so its install line has to
                // be that host's, whatever this machine is.
                let path_style = upstream_client.path_style();
                let request = upstream_client
                    .proto_client()
                    .request(proto::LocateAgentCli {
                        project_id: *project_id,
                        agent_id: agent.to_string(),
                        reload_environment: afresh,
                        probe_opencode_version: false,
                    });
                let timer = cx.background_executor().timer(REMOTE_LOCATE_TIMEOUT);
                return cx.spawn(async move |_, _| {
                    let response =
                        remote_agent_request(request, timer, REMOTE_LOCATE_TIMEOUT).await?;
                    agent_binary_from_remote(builtin, path_style, response.path)
                });
            }
            AgentServerStoreState::Collab => {
                return Task::ready(Err(anyhow::anyhow!(
                    "locating an agent CLI is only supported for local projects"
                )));
            }
        };

        let project_environment = project_environment.downgrade();
        let search_path_override = self.search_path_override();
        cx.spawn(async move |_, cx| {
            let environment = project_environment
                .update(cx, |environment, cx| {
                    if afresh {
                        environment.forget_default_environment(cx);
                    }
                    environment.default_environment(cx)
                })?
                .await
                .unwrap_or_default();

            let search_path = environment.get("PATH").cloned().or(search_path_override);
            // Read from both: the shell environment is what the user sees, and
            // the process one is what a server started by `wsl.exe` inherits
            // when that shell could not be loaded.
            let inside_wsl = environment.contains_key("WSL_DISTRO_NAME")
                || std::env::var_os("WSL_DISTRO_NAME").is_some();

            // Under test the project environment is empty, and `locate_binary`
            // would fall back to the process `PATH` — which makes the answer
            // depend on which agent CLIs the developer happens to have
            // installed, and then spawns that real CLI in a pty whose reader
            // thread the test scheduler does not own ("Your test is not
            // deterministic"). A test that wants a binary found supplies a
            // `PATH` of its own; one that supplies none is asking about the
            // not-installed path.
            if cfg!(any(test, feature = "test-support")) && search_path.is_none() {
                return Ok(AgentBinary::Missing(builtin.missing(PathStyle::local())));
            }

            // `which_in` stats every `PATH` entry; keep that off the foreground
            // thread so a click never costs a frame.
            let found = cx
                .background_executor()
                .spawn(async move { locate_binary(builtin.binary, search_path, inside_wsl) })
                .await;

            Ok(match found {
                Some(path) => AgentBinary::Found(path),
                None => AgentBinary::Missing(builtin.missing(PathStyle::local())),
            })
        })
    }

    pub fn opencode_version(
        &self,
        agent: &AgentId,
        binary: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        if agent.as_ref() != OPENCODE_AGENT_ID {
            return Task::ready(Err(anyhow::anyhow!("expected the OpenCode CLI")));
        }
        let environment = match &self.state {
            AgentServerStoreState::Local {
                project_environment,
                ..
            } => project_environment
                .update(cx, |environment, cx| environment.default_environment(cx)),
            AgentServerStoreState::Remote {
                project_id,
                upstream_client,
                ..
            } => {
                let request =
                    upstream_client
                        .read(cx)
                        .proto_client()
                        .request(proto::LocateAgentCli {
                            project_id: *project_id,
                            agent_id: agent.to_string(),
                            reload_environment: false,
                            probe_opencode_version: true,
                        });
                let binary = binary.to_string_lossy().into_owned();
                let timer = cx
                    .background_executor()
                    .timer(REMOTE_OPENCODE_VERSION_TIMEOUT);
                return cx.spawn(async move |_, _| {
                    let response =
                        remote_agent_request(request, timer, REMOTE_OPENCODE_VERSION_TIMEOUT)
                            .await?;
                    anyhow::ensure!(
                        response.path.as_deref() == Some(&binary),
                        "OpenCode CLI path changed"
                    );
                    response
                        .opencode_version
                        .context("the remote host did not report an OpenCode version")
                });
            }
            AgentServerStoreState::Collab => {
                return Task::ready(Err(anyhow::anyhow!("no OpenCode CLI on this host")));
            }
        };
        let key = CacheKey::for_binary(binary);
        if let Some(version) = key.as_ref().and_then(|key| self.opencode_versions.get(key)) {
            return Task::ready(Ok(version.clone()));
        }
        let binary = binary.to_path_buf();
        let timer = cx.background_executor().timer(PROBE_TIMEOUT);
        cx.spawn(async move |this, cx| {
            let probe = async {
                let mut command = util::command::new_command(&binary);
                command.arg("--version").kill_on_drop(true);
                if let Some(path) = environment
                    .await
                    .and_then(|mut environment| environment.remove("PATH"))
                {
                    command.env("PATH", path);
                }
                let output = command.output().await?;
                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "OpenCode --version exited with {status}",
                        status = output.status
                    )
                );
                Ok(String::from_utf8(output.stdout)?)
            };
            let version = match futures::future::select(Box::pin(probe), Box::pin(timer)).await {
                futures::future::Either::Left((version, _)) => version?,
                futures::future::Either::Right(_) => {
                    anyhow::bail!(mark("OpenCode --version timed out"))
                }
            };
            if let Some(key) = key {
                this.update(cx, |this, _| {
                    this.opencode_versions.insert(key, version.clone())
                })?;
            }
            Ok(version)
        })
    }

    /// Runs `agent`'s CLI once with `prompt` on the host the project lives on,
    /// and returns its answer.
    ///
    /// The CLI runs in an empty temporary directory with its tools switched off
    /// (see [`PrintMode`]), under the user's shell environment so it finds its
    /// own login. Dropping the task kills it.
    pub fn run_agent_print(
        &self,
        agent: &AgentId,
        model: Option<String>,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        let Some(builtin) = builtin_agent(agent.as_ref()) else {
            return Task::ready(Err(anyhow::anyhow!(
                "agent `{agent}` has no CLI of its own to run"
            )));
        };
        let Some(print_mode) = builtin.print_mode else {
            return Task::ready(Err(anyhow::anyhow!(
                "{} is not run for a one-off answer",
                builtin.display_name
            )));
        };
        let project_environment = match &self.state {
            AgentServerStoreState::Local {
                project_environment,
                ..
            } => project_environment.downgrade(),
            AgentServerStoreState::Remote {
                project_id,
                upstream_client,
                ..
            } => {
                static NEXT_RUN_ID: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let run_id = NEXT_RUN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let client = upstream_client.read(cx).proto_client();
                let request = client.request(proto::RunAgentPrint {
                    project_id: *project_id,
                    agent_id: agent.to_string(),
                    model,
                    prompt,
                    run_id,
                });
                // Dropping a request only stops waiting for its answer; the CLI
                // on the host would run on, so a Stop has to be sent there.
                let cancel = CancelRemotePrintOnDrop {
                    client,
                    project_id: *project_id,
                    run_id,
                    finished: false,
                };
                let timer = cx.background_executor().timer(REMOTE_PRINT_TIMEOUT);
                return cx.spawn(async move |_, _| {
                    // The whole guard, not just the field set below: a closure
                    // captures only the fields it names, and the guard left
                    // behind would be dropped, and send its Stop, at once.
                    let mut cancel = cancel;
                    let response = remote_request_within(
                        request,
                        timer,
                        REMOTE_PRINT_TIMEOUT,
                        mark(
                            "the remote server is too old to run an agent; reconnect to update it",
                        ),
                        mark("the agent CLI there may be waiting for a login"),
                    )
                    .await;
                    // A timeout leaves the host's run going: let the guard stop it.
                    cancel.finished = response.is_ok();
                    Ok(response?.answer)
                });
            }
            AgentServerStoreState::Collab => {
                return Task::ready(Err(anyhow::anyhow!(
                    "running an agent CLI is only supported for local and remote projects"
                )));
            }
        };

        let binary = self.resolve_agent_binary(agent, cx);
        cx.spawn(async move |_, cx| {
            let binary = match binary.await? {
                AgentBinary::Found(path) => path,
                AgentBinary::Missing(missing) => anyhow::bail!(
                    tr_message!("{builtin} is not installed where this project is. Install it with: {install_command}", builtin = builtin.display_name, install_command = missing.install_command)),
            };
            let mut environment = project_environment
                .update(cx, |environment, cx| environment.default_environment(cx))?
                .await
                .unwrap_or_default();
            environment.extend(
                print_mode
                    .env
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.to_string())),
            );
            let working_directory = one_off_directory(cx)?;
            let invocation = print_mode.invocation(
                model.as_deref(),
                &prompt,
                &working_directory.path().join("answer.txt"),
            )?;
            let executor = cx.background_executor().clone();
            let run = crate::agent_print_mode::run_print(
                &binary,
                invocation,
                environment,
                working_directory.path(),
                &executor,
            );
            let timer = executor.timer(PRINT_TIMEOUT);
            let answer =
                match futures::future::select(std::pin::pin!(run), std::pin::pin!(timer)).await {
                    futures::future::Either::Left((answer, _)) => answer,
                    futures::future::Either::Right(_) => Err(anyhow::anyhow!(
                        tr_message!("{builtin} did not answer within {seconds}s", builtin = builtin.display_name, seconds = PRINT_TIMEOUT.as_secs()))),
                };
            remove_one_off_directory(working_directory);
            answer
        })
    }

    /// The models `agent`'s CLI on this machine says it takes, from the CLI
    /// itself, so the list keeps up with the CLI without an editor release.
    pub fn list_agent_models(
        &self,
        agent: &AgentId,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<String>>> {
        let Some(builtin) = builtin_agent(agent.as_ref()) else {
            return Task::ready(Err(anyhow::anyhow!(
                "agent `{agent}` has no CLI of its own to ask"
            )));
        };
        let AgentServerStoreState::Local {
            project_environment,
            ..
        } = &self.state
        else {
            return Task::ready(Err(anyhow::anyhow!(mark(
                "models are only listed from a CLI on this machine"
            ))));
        };
        let Some(print_mode) = builtin.print_mode else {
            return Task::ready(Ok(Vec::new()));
        };
        let project_environment = project_environment.downgrade();
        let binary = self.resolve_agent_binary(agent, cx);
        cx.spawn(async move |_, cx| {
            let binary = match binary.await? {
                AgentBinary::Found(path) => path,
                AgentBinary::Missing(_) => {
                    anyhow::bail!(tr_message!(
                        "{builtin} is not installed",
                        builtin = builtin.display_name
                    ))
                }
            };
            let environment = project_environment
                .update(cx, |environment, cx| environment.default_environment(cx))?
                .await
                .unwrap_or_default();
            let working_directory = one_off_directory(cx)?;
            let executor = cx.background_executor().clone();
            let listing = crate::agent_print_mode::list_models(
                &binary,
                print_mode.models,
                environment,
                working_directory.path(),
                &executor,
            );
            let timer = executor.timer(MODEL_LISTING_TIMEOUT);
            let models =
                match futures::future::select(std::pin::pin!(listing), std::pin::pin!(timer)).await
                {
                    futures::future::Either::Left((models, _)) => models,
                    futures::future::Either::Right(_) => Err(anyhow::anyhow!(tr_message!(
                        "{builtin} did not list its models within {seconds}s",
                        builtin = builtin.display_name,
                        seconds = MODEL_LISTING_TIMEOUT.as_secs()
                    ))),
                };
            remove_one_off_directory(working_directory);
            models
        })
    }

    async fn handle_run_agent_print(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::RunAgentPrint>,
        mut cx: AsyncApp,
    ) -> Result<proto::RunAgentPrintResponse> {
        let request = envelope.payload;
        let agent = AgentId::new(request.agent_id);
        let run_id = request.run_id;
        let key = (
            envelope.original_sender_id.unwrap_or(envelope.sender_id),
            run_id,
        );
        // Every client that sends this request numbers its runs from 1, so 0
        // means a field that never arrived, and a run nothing could stop.
        if run_id == 0 {
            bail!("a print run needs an id to be stopped by");
        }
        let (cancel_tx, cancel_rx) = futures::channel::oneshot::channel();
        let run = this.update(&mut cx, |this, cx| {
            this.print_runs.insert(key, cancel_tx);
            this.run_agent_print(&agent, request.model, request.prompt, cx)
        });
        // The handler is dropped, run and all, when its connection goes; the
        // entry must go with it.
        let _forget_run = ForgetPrintRun {
            store: this.downgrade(),
            key,
            cx: cx.clone(),
        };
        // Only a Stop stops the run: a sender dropped because another run took
        // its id is not one.
        let stopped = async move {
            if cancel_rx.await.is_err() {
                futures::future::pending::<()>().await;
            }
        };
        let answer = match futures::future::select(run, Box::pin(stopped)).await {
            futures::future::Either::Left((answer, _)) => answer,
            // Dropping the run kills the CLI.
            futures::future::Either::Right(_) => Err(anyhow::anyhow!("stopped")),
        };
        Ok(proto::RunAgentPrintResponse { answer: answer? })
    }

    async fn handle_cancel_agent_print(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::CancelAgentPrint>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        this.update(&mut cx, |this, _| {
            let sender = envelope.original_sender_id.unwrap_or(envelope.sender_id);
            if let Some(cancel) = this.print_runs.remove(&(sender, envelope.payload.run_id)) {
                cancel.send(()).ok();
            }
        });
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn print_runs_in_progress(&self) -> usize {
        self.print_runs.len()
    }

    /// Points a store's CLI lookup and `--help` probe at `search_path` when its
    /// shell environment has no `PATH`, which under test is always: see
    /// `resolve_agent_binary`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_search_path_for_test(&mut self, search_path: Option<String>) {
        self.search_path_override = search_path;
    }

    #[cfg(any(test, feature = "test-support"))]
    fn search_path_override(&self) -> Option<String> {
        self.search_path_override.clone()
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn search_path_override(&self) -> Option<String> {
        None
    }

    /// This store's cached probe answer for `binary`, if it has one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn cached_bypass_flag_for_test(&self, binary: &std::path::Path) -> Option<bool> {
        CacheKey::for_binary(binary).and_then(|key| self.bypass_flags.get(&key))
    }

    pub fn no_browser(&self) -> bool {
        match &self.state {
            AgentServerStoreState::Local {
                downstream_client, ..
            } => downstream_client
                .as_ref()
                .is_some_and(|(_, client)| !client.has_wsl_interop()),
            _ => false,
        }
    }

    pub fn has_external_agents(&self) -> bool {
        !self.external_agents.is_empty()
    }

    pub fn external_agents(&self) -> impl Iterator<Item = &AgentId> {
        self.external_agents.keys()
    }

    async fn handle_get_agent_server_command(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::GetAgentServerCommand>,
        mut cx: AsyncApp,
    ) -> Result<proto::AgentServerCommand> {
        let command = this
            .update(&mut cx, |this, cx| {
                let AgentServerStoreState::Local {
                    downstream_client, ..
                } = &this.state
                else {
                    debug_panic!("should not receive GetAgentServerCommand in a non-local project");
                    bail!("unexpected GetAgentServerCommand request in a non-local project");
                };
                let no_browser = this.no_browser();
                let agent = this
                    .external_agents
                    .get_mut(&*envelope.payload.name)
                    .map(|entry| entry.server.as_mut())
                    .with_context(|| format!("agent `{}` not found", envelope.payload.name))?;
                let new_version_available_tx =
                    downstream_client
                        .clone()
                        .map(|(project_id, downstream_client)| {
                            let (new_version_available_tx, mut new_version_available_rx) =
                                watch::channel(None);
                            cx.spawn({
                                let name = envelope.payload.name.clone();
                                async move |_, _| {
                                    if let Some(version) =
                                        new_version_available_rx.recv().await.ok().flatten()
                                    {
                                        downstream_client.send(
                                            proto::NewExternalAgentVersionAvailable {
                                                project_id,
                                                name: name.clone(),
                                                version,
                                            },
                                        )?;
                                    }
                                    anyhow::Ok(())
                                }
                            })
                            .detach_and_log_err(cx);
                            new_version_available_tx
                        });
                let mut extra_env = HashMap::default();
                if no_browser {
                    extra_env.insert("NO_BROWSER".to_owned(), "1".to_owned());
                }
                if let Some(new_version_available_tx) = new_version_available_tx {
                    agent.set_new_version_available_tx(new_version_available_tx);
                }
                anyhow::Ok(agent.get_command(vec![], extra_env, &mut cx.to_async()))
            })?
            .await?;
        Ok(proto::AgentServerCommand {
            path: command.path.to_string_lossy().into_owned(),
            args: command.args,
            env: command
                .env
                .map(|env| env.into_iter().collect())
                .unwrap_or_default(),
            root_dir: envelope
                .payload
                .root_dir
                .unwrap_or_else(|| paths::home_dir().to_string_lossy().to_string()),
            login: None,
        })
    }

    async fn handle_locate_agent_cli(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::LocateAgentCli>,
        mut cx: AsyncApp,
    ) -> Result<proto::LocateAgentCliResponse> {
        let agent = AgentId::new(envelope.payload.agent_id);
        let afresh = envelope.payload.reload_environment;
        let binary = this
            .update(&mut cx, |this, cx| {
                this.locate_agent_binary(&agent, afresh, cx)
            })
            .await?;
        let opencode_version = match &binary {
            AgentBinary::Found(path) if envelope.payload.probe_opencode_version => this
                .update(&mut cx, |this, cx| this.opencode_version(&agent, path, cx))
                .await
                .log_err(),
            _ => None,
        };
        Ok(proto::LocateAgentCliResponse {
            path: match binary {
                AgentBinary::Found(path) => Some(path.to_string_lossy().into_owned()),
                AgentBinary::Missing(_) => None,
            },
            opencode_version,
        })
    }

    /// Probes the CLI this host resolves for the agent, never a path the
    /// request names: a request is input, and this is where it would turn into
    /// a program the server runs. The request's path only has to agree with the
    /// one found, since that is the binary the client is about to launch.
    async fn handle_probe_agent_bypass_flag(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::ProbeAgentBypassFlag>,
        mut cx: AsyncApp,
    ) -> Result<proto::ProbeAgentBypassFlagResponse> {
        use proto::probe_agent_bypass_flag_response::{Absent, Check, Present, Unprobed};

        let agent = AgentId::new(envelope.payload.agent_id);
        let requested = envelope.payload.binary;
        let located = this
            .update(&mut cx, |this, cx| this.resolve_agent_binary(&agent, cx))
            .await;
        let check = match located {
            Ok(AgentBinary::Found(binary)) if binary.to_string_lossy() == requested.as_str() => {
                this.update(&mut cx, |this, cx| {
                    this.verify_bypass_flag(&agent, binary, cx)
                })
                .await
            }
            Ok(AgentBinary::Found(binary)) => BypassCheck::Unprobed {
                reason: tr_message!(
                    "`{requested}` is not the `{agent}` CLI on this host's PATH, which is `{binary}`",
                    requested,
                    agent,
                    binary = binary.display()
                ),
            },
            Ok(AgentBinary::Missing(missing)) => BypassCheck::Unprobed {
                reason: tr_message!(
                    "`{binary}` is not installed on this host",
                    binary = missing.binary
                ),
            },
            Err(error) => BypassCheck::Unprobed {
                reason: Message::of(&error),
            },
        };
        Ok(proto::ProbeAgentBypassFlagResponse {
            check: Some(match check {
                BypassCheck::Present => Check::Present(Present {}),
                BypassCheck::Absent { .. } => Check::Absent(Absent {}),
                BypassCheck::Unprobed { reason } => Check::Unprobed(Unprobed {
                    reason: reason.to_string(),
                }),
            }),
        })
    }

    async fn handle_external_agents_updated(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::ExternalAgentsUpdated>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        this.update(&mut cx, |this, cx| {
            let AgentServerStoreState::Remote {
                project_id,
                upstream_client,
                worktree_store,
            } = &this.state
            else {
                debug_panic!(
                    "handle_external_agents_updated should not be called for a non-remote project"
                );
                bail!("unexpected ExternalAgentsUpdated message")
            };

            let mut previous_entries = std::mem::take(&mut this.external_agents);
            let mut new_version_available_txs = HashMap::default();
            let mut metadata = HashMap::default();

            for (name, mut entry) in previous_entries.drain() {
                if let Some(tx) = entry.server.take_new_version_available_tx() {
                    new_version_available_txs.insert(name.clone(), tx);
                }

                metadata.insert(name, (entry.icon, entry.display_name, entry.source));
            }

            this.external_agents = envelope
                .payload
                .names
                .into_iter()
                .map(|name| {
                    let agent_id = AgentId(name.into());
                    let (icon, display_name, source) = metadata.remove(&agent_id).unwrap_or((
                        None,
                        None,
                        ExternalAgentSource::default(),
                    ));
                    let agent = RemoteExternalAgentServer {
                        project_id: *project_id,
                        upstream_client: upstream_client.clone(),
                        worktree_store: worktree_store.clone(),
                        name: agent_id.clone(),
                        new_version_available_tx: new_version_available_txs.remove(&agent_id),
                    };
                    (
                        agent_id,
                        ExternalAgentEntry::new(
                            Box::new(agent) as Box<dyn ExternalAgentServer>,
                            source,
                            icon,
                            display_name,
                        ),
                    )
                })
                .collect();
            cx.emit(AgentServersUpdated);
            Ok(())
        })
    }

    async fn handle_new_version_available(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::NewExternalAgentVersionAvailable>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        this.update(&mut cx, |this, _| {
            if let Some(entry) = this.external_agents.get_mut(&*envelope.payload.name)
                && let Some(mut tx) = entry.server.take_new_version_available_tx()
            {
                tx.send(Some(envelope.payload.version)).ok();
                entry.server.set_new_version_available_tx(tx);
            }
        });
        Ok(())
    }
}

/// Removes a remote client's print run from [`AgentServerStore::print_runs`]
/// when its handler ends, however it ends.
struct ForgetPrintRun {
    store: gpui::WeakEntity<AgentServerStore>,
    key: (proto::PeerId, u64),
    cx: AsyncApp,
}

impl Drop for ForgetPrintRun {
    fn drop(&mut self) {
        // Deferred to a task of its own: a drop can come while the store is
        // being updated, and updating it again here would panic.
        let store = self.store.clone();
        let key = self.key;
        self.cx
            .spawn(async move |cx| {
                store
                    .update(cx, |store, _| {
                        // Only while the entry is still this run's: one whose
                        // handler is alive, a newer run under the same id, stays.
                        if store
                            .print_runs
                            .get(&key)
                            .is_some_and(|cancel| cancel.is_canceled())
                        {
                            store.print_runs.remove(&key);
                        }
                    })
                    .ok();
            })
            .detach();
    }
}

/// A fresh, empty directory for one CLI run, under the prefix Agent History
/// leaves out. The first one made also clears away any a crashed run left.
fn one_off_directory(cx: &AsyncApp) -> Result<tempfile::TempDir> {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        cx.background_spawn(async { remove_stale_one_off_directories(&std::env::temp_dir()) })
            .detach();
    });
    tempfile::Builder::new()
        .prefix(agent_sessions::EDITOR_DIRECTORY_PREFIX)
        .tempdir()
        .context("could not create a directory for the agent to run in")
}

/// Removes `directory`, logging what stops it rather than leaving that to a
/// silent drop.
fn remove_one_off_directory(directory: tempfile::TempDir) {
    let path = directory.path().to_path_buf();
    directory
        .close()
        .with_context(|| format!("could not remove {}", path.display()))
        .log_err();
}

/// How old a one-off directory has to be before it counts as left behind:
/// far longer than any run is allowed.
const STALE_ONE_OFF_DIRECTORY: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes the one-off directories in `temp_directory` older than
/// [`STALE_ONE_OFF_DIRECTORY`]: ones whose run was killed with the app, so
/// nothing removed them.
fn remove_stale_one_off_directories(temp_directory: &std::path::Path) {
    let entries = match std::fs::read_dir(temp_directory) {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!(
                "could not look for old agent directories in {}: {error}",
                temp_directory.display()
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let is_one_off = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(agent_sessions::EDITOR_DIRECTORY_PREFIX));
        if !is_one_off {
            continue;
        }
        let is_stale = entry
            .metadata()
            .ok()
            .filter(|metadata| metadata.is_dir())
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_ONE_OFF_DIRECTORY);
        if is_stale {
            let path = entry.path();
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("could not remove {}", path.display()))
                .log_err();
        }
    }
}

/// Asks the host to stop a print run unless it has answered.
struct CancelRemotePrintOnDrop {
    client: AnyProtoClient,
    project_id: u64,
    run_id: u64,
    finished: bool,
}

impl Drop for CancelRemotePrintOnDrop {
    fn drop(&mut self) {
        if !self.finished {
            self.client
                .send(proto::CancelAgentPrint {
                    project_id: self.project_id,
                    run_id: self.run_id,
                })
                .log_err();
        }
    }
}

struct RemoteExternalAgentServer {
    project_id: u64,
    upstream_client: Entity<RemoteClient>,
    worktree_store: Entity<WorktreeStore>,
    name: AgentId,
    new_version_available_tx: Option<watch::Sender<Option<String>>>,
}

impl ExternalAgentServer for RemoteExternalAgentServer {
    fn take_new_version_available_tx(&mut self) -> Option<watch::Sender<Option<String>>> {
        self.new_version_available_tx.take()
    }

    fn set_new_version_available_tx(&mut self, tx: watch::Sender<Option<String>>) {
        self.new_version_available_tx = Some(tx);
    }

    fn get_command(
        &self,
        extra_args: Vec<String>,
        extra_env: HashMap<String, String>,
        cx: &mut AsyncApp,
    ) -> Task<Result<AgentServerCommand>> {
        let project_id = self.project_id;
        let name = self.name.to_string();
        let upstream_client = self.upstream_client.downgrade();
        let worktree_store = self.worktree_store.clone();
        cx.spawn(async move |cx| {
            let root_dir = worktree_store.read_with(cx, |worktree_store, cx| {
                crate::Project::default_visible_worktree_paths(worktree_store, cx)
                    .into_iter()
                    .next()
                    .map(|path| path.display().to_string())
            });

            let mut response = upstream_client
                .update(cx, |upstream_client, _| {
                    upstream_client
                        .proto_client()
                        .request(proto::GetAgentServerCommand {
                            project_id,
                            name,
                            root_dir,
                        })
                })?
                .await?;
            response.args.extend(extra_args);
            response.env.extend(extra_env);

            Ok(AgentServerCommand {
                path: response.path.into(),
                args: response.args,
                env: Some(response.env.into_iter().collect()),
            })
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct LocalCustomAgent {
    project_environment: Entity<ProjectEnvironment>,
    command: AgentServerCommand,
}

impl ExternalAgentServer for LocalCustomAgent {
    fn get_command(
        &self,
        extra_args: Vec<String>,
        extra_env: HashMap<String, String>,
        cx: &mut AsyncApp,
    ) -> Task<Result<AgentServerCommand>> {
        let mut command = self.command.clone();
        let project_environment = self.project_environment.downgrade();
        cx.spawn(async move |cx| {
            let mut env = project_environment
                .update(cx, |project_environment, cx| {
                    project_environment.default_environment(cx)
                })?
                .await
                .unwrap_or_default();
            env.extend(command.env.unwrap_or_default());
            env.extend(extra_env);
            command.env = Some(env);
            command.args.extend(extra_args);
            Ok(command)
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Default, Clone, JsonSchema, Debug, PartialEq, RegisterSetting)]
pub struct AllAgentServersSettings(pub HashMap<String, CustomAgentServerSettings>);

impl std::ops::Deref for AllAgentServersSettings {
    type Target = HashMap<String, CustomAgentServerSettings>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for AllAgentServersSettings {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[derive(Clone, JsonSchema, Debug, PartialEq)]
pub enum CustomAgentServerSettings {
    Custom {
        command: AgentServerCommand,
        /// The default mode to use for this agent.
        ///
        /// Note: Not only all agents support modes.
        ///
        /// Default: None
        default_mode: Option<String>,
        /// The default model to use for this agent.
        ///
        /// This should be the model ID as reported by the agent.
        ///
        /// Default: None
        default_model: Option<String>,
        /// The favorite models for this agent.
        ///
        /// Default: []
        favorite_models: Vec<String>,
        /// Default values for session config options.
        ///
        /// This is a map from config option ID to value ID.
        ///
        /// Default: {}
        default_config_options: HashMap<String, String>,
        /// Favorited values for session config options.
        ///
        /// This is a map from config option ID to a list of favorited value IDs.
        ///
        /// Default: {}
        favorite_config_option_values: HashMap<String, Vec<String>>,
    },
}

impl CustomAgentServerSettings {
    pub fn command(&self) -> Option<&AgentServerCommand> {
        match self {
            CustomAgentServerSettings::Custom { command, .. } => Some(command),
        }
    }

    pub fn default_mode(&self) -> Option<&str> {
        match self {
            CustomAgentServerSettings::Custom { default_mode, .. } => default_mode.as_deref(),
        }
    }

    pub fn default_model(&self) -> Option<&str> {
        match self {
            CustomAgentServerSettings::Custom { default_model, .. } => default_model.as_deref(),
        }
    }

    pub fn favorite_models(&self) -> &[String] {
        match self {
            CustomAgentServerSettings::Custom {
                favorite_models, ..
            } => favorite_models,
        }
    }

    pub fn default_config_option(&self, config_id: &str) -> Option<&str> {
        match self {
            CustomAgentServerSettings::Custom {
                default_config_options,
                ..
            } => default_config_options.get(config_id).map(|s| s.as_str()),
        }
    }

    pub fn favorite_config_option_values(&self, config_id: &str) -> Option<&[String]> {
        match self {
            CustomAgentServerSettings::Custom {
                favorite_config_option_values,
                ..
            } => favorite_config_option_values
                .get(config_id)
                .map(|v| v.as_slice()),
        }
    }
}

impl From<settings::CustomAgentServerSettings> for CustomAgentServerSettings {
    fn from(value: settings::CustomAgentServerSettings) -> Self {
        match value {
            settings::CustomAgentServerSettings::Custom {
                path,
                args,
                env,
                default_mode,
                default_model,
                favorite_models,
                default_config_options,
                favorite_config_option_values,
            } => CustomAgentServerSettings::Custom {
                command: AgentServerCommand {
                    path: PathBuf::from(shellexpand::tilde(&path.to_string_lossy()).as_ref()),
                    args,
                    env: Some(env),
                },
                default_mode,
                default_model,
                favorite_models,
                default_config_options,
                favorite_config_option_values,
            },
        }
    }
}

impl settings::Settings for AllAgentServersSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let agent_settings = content.agent_servers.clone().unwrap();
        Self(
            agent_settings
                .0
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree_store::{WorktreeIdCounter, WorktreeStore};
    use fs::Fs;
    use gpui::TestAppContext;
    use settings::Settings as _;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn init_test_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn create_agent_server_store(cx: &mut TestAppContext) -> gpui::Entity<AgentServerStore> {
        create_agent_server_store_with_environment(cx).0
    }

    fn create_agent_server_store_with_environment(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<AgentServerStore>,
        gpui::Entity<crate::ProjectEnvironment>,
    ) {
        cx.update(|cx| {
            let fs: Arc<dyn Fs> = fs::FakeFs::new(cx.background_executor().clone());
            let worktree_store =
                cx.new(|cx| WorktreeStore::local(false, fs.clone(), WorktreeIdCounter::get(cx)));
            let project_environment = cx.new(|cx| {
                crate::ProjectEnvironment::new(None, worktree_store.downgrade(), None, false, cx)
            });
            let store = cx.new(|cx| AgentServerStore::local(project_environment.clone(), cx));
            (store, project_environment)
        })
    }

    /// One executable in a directory that is on nobody's `PATH`.
    ///
    /// The lookups below used to probe with `std::env::current_exe`, on the
    /// reasoning that the process `PATH` could not possibly see the test binary.
    /// That holds on Unix and is false on Windows: cargo puts the test binary's
    /// own directory on `PATH` there so its DLLs resolve, so both lookups found
    /// the test binary itself and the two assertions that the process `PATH`
    /// finds nothing failed. A file under the system temp directory is
    /// unreachable from `PATH` on every platform, which is what makes the
    /// negative half of these tests mean the same thing everywhere.
    struct Probe {
        dir: TempDir,
        name: String,
    }

    impl Probe {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("a temp directory for the probe");
            // `which` accepts a name on Windows only when its extension is in
            // PATHEXT, and on Unix only when the executable bit is set.
            let name = format!("probe{}", std::env::consts::EXE_SUFFIX);
            let path = dir.path().join(&name);
            std::fs::write(&path, b"").expect("the probe is written");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("the probe is executable");
            }
            Self { dir, name }
        }

        fn path(&self) -> PathBuf {
            self.dir.path().join(&self.name)
        }

        fn search_path(&self) -> String {
            self.dir.path().to_string_lossy().into_owned()
        }
    }

    /// The bug this guards against: a GUI application on macOS inherits a minimal
    /// `PATH`, so the native Claude Code installer's `~/.local/bin/claude` is
    /// invisible unless the user's shell environment is consulted first. Both
    /// halves matter — finding it through the supplied path proves nothing unless
    /// the process `PATH` alone demonstrably fails to find the same binary.
    #[test]
    fn locates_a_binary_that_the_process_path_cannot_see() {
        let probe = Probe::new();

        let found = locate_binary(&probe.name, Some(probe.search_path()), false)
            .expect("a binary in the supplied PATH must be found");
        // Canonicalised on both sides: the macOS temp directory is a symlink
        // (`/var/folders/...` onto `/private/var/folders/...`), and which end of
        // it comes back is not what this test is about.
        assert_eq!(
            found.canonicalize().ok(),
            probe.path().canonicalize().ok(),
            "a binary in the supplied PATH must be found where it was put"
        );

        assert_eq!(
            locate_binary(&probe.name, None, false),
            None,
            "the same binary must be invisible to the process PATH, or this test \
             proves nothing about reading the shell environment"
        );
    }

    #[test]
    fn empty_shell_path_falls_back_rather_than_reporting_missing() {
        // A login shell that fails to report a PATH must not be turned into a
        // "not installed" verdict.
        let probe = Probe::new();
        assert_eq!(
            locate_binary(&probe.name, Some(String::new()), false),
            None,
            "an empty shell PATH falls back to the process PATH, which cannot \
             reach a temp directory"
        );
        // The other half of the fallback: it has to actually search that PATH.
        // Windows ships no `sh`, and there is no name it is guaranteed to
        // resolve, so the claim is made where it can be made.
        assert!(locate_binary("sh", Some(String::new()), false).is_some() || cfg!(windows));
    }

    /// What a built-in must carry to be usable at all: a binary to look for, an
    /// install command to offer when it is missing, and docs to point at.
    #[test]
    fn every_builtin_can_answer_the_not_installed_screen() {
        for builtin in BUILTIN_AGENTS {
            assert!(!builtin.binary.is_empty(), "{} has no binary", builtin.id);
            assert!(!builtin.display_name.is_empty());
            assert!(!builtin.install_command().is_empty());
            assert!(
                builtin.docs_url.starts_with("https://"),
                "{} docs url is not https: {}",
                builtin.id,
                builtin.docs_url
            );
        }

        assert!(builtin_agent(CLAUDE_CODE_AGENT_ID).is_some());
        assert!(builtin_agent(CODEX_AGENT_ID).is_some());
        assert!(builtin_agent(ANTIGRAVITY_AGENT_ID).is_some());
        assert!(builtin_agent(COPILOT_AGENT_ID).is_some());
        assert!(builtin_agent(OPENCODE_AGENT_ID).is_some());
        for id in [
            GEMINI_AGENT_ID,
            CURSOR_AGENT_ID,
            AMP_AGENT_ID,
            GOOSE_AGENT_ID,
            QWEN_CODE_AGENT_ID,
        ] {
            assert!(builtin_agent(id).is_some(), "{id}");
        }
        assert!(builtin_agent("nope").is_none());
    }

    /// Every builtin id must be unique: `builtin_agent` returns the first match,
    /// so a duplicate would make one of them permanently unreachable while the
    /// rail happily drew a button for it.
    #[test]
    fn builtin_agent_ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for builtin in BUILTIN_AGENTS {
            assert!(
                seen.insert(builtin.id),
                "duplicate builtin id {}",
                builtin.id
            );
        }
    }

    /// The install line follows the host the CLI will run on, not the one this
    /// app runs on: a Windows app connected to a WSL distro offering
    /// `irm ... | iex` would hand a Linux shell a PowerShell command.
    #[test]
    fn install_command_follows_the_hosts_path_style() {
        let claude = builtin_agent(CLAUDE_CODE_AGENT_ID).expect("claude is a builtin");
        assert_eq!(
            claude.install_command_for(PathStyle::Posix),
            "curl -fsSL https://claude.ai/install.sh | bash"
        );
        assert_eq!(
            claude.install_command_for(PathStyle::Windows),
            "irm https://claude.ai/install.ps1 | iex"
        );
        assert_eq!(
            claude.install_command(),
            claude.install_command_for(PathStyle::local()),
            "a local project keeps the line it always had"
        );
    }

    /// What the remote said is input: a path that is not absolute on the
    /// remote's own terms is refused rather than handed to a terminal, and a
    /// missing CLI is described in the remote's terms whatever this host is.
    #[test]
    fn a_remote_answer_is_checked_by_the_remotes_path_style() {
        let claude = builtin_agent(CLAUDE_CODE_AGENT_ID).expect("claude is a builtin");
        assert_eq!(
            agent_binary_from_remote(
                claude,
                PathStyle::Posix,
                Some("/home/me/.local/bin/claude".into())
            )
            .ok(),
            Some(AgentBinary::Found(PathBuf::from(
                "/home/me/.local/bin/claude"
            )))
        );
        assert!(
            agent_binary_from_remote(claude, PathStyle::Posix, Some("bin/claude".into())).is_err(),
            "a relative path names nothing the terminal can run"
        );
        assert!(agent_binary_from_remote(claude, PathStyle::Posix, Some(String::new())).is_err());
        let Ok(AgentBinary::Missing(missing)) =
            agent_binary_from_remote(claude, PathStyle::Posix, None)
        else {
            panic!("no path is a missing CLI");
        };
        assert_eq!(missing.install_command, claude.install_unix);
    }

    /// The remote's path style picks the installer, whichever this host is: a
    /// Windows remote is offered PowerShell even from a Unix client.
    #[test]
    fn a_missing_cli_on_a_windows_remote_offers_the_windows_installer() {
        let claude = builtin_agent(CLAUDE_CODE_AGENT_ID).expect("claude is a builtin");
        let Ok(AgentBinary::Missing(missing)) =
            agent_binary_from_remote(claude, PathStyle::Windows, None)
        else {
            panic!("no path is a missing CLI");
        };
        assert_eq!(missing.install_command, claude.install_windows);
    }

    /// Executable scripts in a directory on nobody's `PATH`.
    #[cfg(unix)]
    fn scripts(files: &[(&str, &str)]) -> TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("a temp directory for the scripts");
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::write(&path, body).expect("the script is written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("the script is executable");
        }
        dir
    }

    #[cfg(unix)]
    async fn probe_claude(
        store: &gpui::Entity<AgentServerStore>,
        binary: PathBuf,
        cx: &mut TestAppContext,
    ) -> BypassCheck {
        store
            .update(cx, |store, cx| {
                store.verify_bypass_flag(&AgentId::new(CLAUDE_CODE_AGENT_ID), binary, cx)
            })
            .await
    }

    /// Every OpenCode tab asks for the version before it launches; the binary
    /// on disk answers once until it changes.
    #[cfg(unix)]
    #[gpui::test]
    async fn the_opencode_version_is_probed_once_per_binary(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        init_test_settings(cx);
        let bin = scripts(&[(
            "opencode",
            "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs\"\necho 2.6.4\n",
        )]);
        let store = create_agent_server_store(cx);
        let binary = bin.path().join("opencode");
        let agent = AgentId::new(OPENCODE_AGENT_ID);
        for _ in 0..2 {
            let version = store
                .update(cx, |store, cx| store.opencode_version(&agent, &binary, cx))
                .await
                .unwrap();
            assert_eq!(version.trim(), "2.6.4");
        }
        let runs = std::fs::read_to_string(bin.path().join("runs")).unwrap();
        assert_eq!(
            runs.lines().count(),
            1,
            "the second launch reuses the answer"
        );
    }

    /// The list comes from the CLI found where the project would run it, not
    /// from anything kept in this editor.
    #[cfg(unix)]
    #[gpui::test]
    async fn models_are_listed_by_the_installed_cli(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        init_test_settings(cx);
        let bin = scripts(&[(
            "codex",
            "#!/bin/sh\n[ \"$1 $2\" = 'debug models' ] || exit 2\n\
             echo '{\"models\":[{\"slug\":\"gpt-next\",\"visibility\":\"list\"}]}'\n",
        )]);
        let store = create_agent_server_store(cx);
        store.update(cx, |store, _| {
            store.set_search_path_for_test(Some(bin.path().to_string_lossy().into_owned()))
        });

        let models = store
            .update(cx, |store, cx| {
                store.list_agent_models(&AgentId::new(CODEX_AGENT_ID), cx)
            })
            .await
            .unwrap();

        assert_eq!(models, vec!["gpt-next".to_string()]);
    }

    /// An npm or nvm install is a `#!/usr/bin/env node` script. Probed with
    /// this process's `PATH`, `env` finds no interpreter, and a CLI that
    /// offers the flag would read as one that does not.
    #[cfg(unix)]
    #[gpui::test]
    async fn the_probe_runs_with_the_shell_path(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        init_test_settings(cx);
        let interpreter = "zode-test-interpreter";
        let bin = scripts(&[
            (
                interpreter,
                "#!/bin/sh\nprintf '  --dangerously-skip-permissions  Skip prompts\\n'\n",
            ),
            ("claude", &format!("#!/usr/bin/env {interpreter}\n")),
        ]);
        let store = create_agent_server_store(cx);
        store.update(cx, |store, _| {
            store.set_search_path_for_test(Some(bin.path().to_string_lossy().into_owned()))
        });

        let check = probe_claude(&store, bin.path().join("claude"), cx).await;

        assert_eq!(check, BypassCheck::Present);
    }

    /// A probe that never reached the CLI's help says nothing about the flag;
    /// `Absent` would tell the reader it had been renamed.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_failed_probe_with_no_help_is_unprobed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        init_test_settings(cx);
        let bin = scripts(&[(
            "claude",
            "#!/bin/sh\necho 'env: node: No such file or directory' >&2\nexit 127\n",
        )]);
        let store = create_agent_server_store(cx);

        let check = probe_claude(&store, bin.path().join("claude"), cx).await;

        assert!(
            matches!(check, BypassCheck::Unprobed { .. }),
            "got {check:?}"
        );
        assert_eq!(
            store.read_with(cx, |store, _| store
                .cached_bypass_flag_for_test(&bin.path().join("claude"))),
            None,
            "no answer is not an answer to remember"
        );
    }

    /// A help page is read whatever the exit code: only a failure that printed
    /// no option at all is set aside.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_help_page_that_exits_non_zero_is_still_read(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        init_test_settings(cx);
        let bin = scripts(&[(
            "claude",
            "#!/bin/sh\nprintf '  --some-other-flag  Something\\n'\nexit 1\n",
        )]);
        let store = create_agent_server_store(cx);
        let binary = bin.path().join("claude");

        let check = probe_claude(&store, binary.clone(), cx).await;

        assert_eq!(
            check,
            BypassCheck::Absent {
                flag: "--dangerously-skip-permissions",
                binary,
            }
        );
    }

    #[test]
    fn a_remote_probe_without_a_verdict_fails_closed() {
        use proto::probe_agent_bypass_flag_response::{Absent, Check, Present, Unprobed};
        let flag = "--dangerously-skip-permissions";
        let binary = PathBuf::from("/usr/bin/claude");
        assert_eq!(
            bypass_check_from_remote(flag, binary.clone(), Some(Check::Present(Present {}))),
            BypassCheck::Present
        );
        assert_eq!(
            bypass_check_from_remote(flag, binary.clone(), Some(Check::Absent(Absent {}))),
            BypassCheck::Absent {
                flag,
                binary: binary.clone()
            }
        );
        assert_eq!(
            bypass_check_from_remote(
                flag,
                binary.clone(),
                Some(Check::Unprobed(Unprobed {
                    reason: "timed out".into()
                }))
            ),
            BypassCheck::Unprobed {
                reason: "timed out".into()
            }
        );
        assert!(matches!(
            bypass_check_from_remote(flag, binary, None),
            BypassCheck::Unprobed { .. }
        ));
    }

    #[test]
    fn an_old_server_is_named_as_out_of_date() {
        let mapped = name_out_of_date_server(
            anyhow::anyhow!(
                "RPC request LocateAgentCli failed: no handler registered for LocateAgentCli"
            ),
            REMOTE_SERVER_OUT_OF_DATE,
        );
        assert_eq!(
            mapped.to_string(),
            "the remote server does not support agent terminals yet; reconnect to update it"
        );
        let other = name_out_of_date_server(
            anyhow::anyhow!("connection lost"),
            REMOTE_SERVER_OUT_OF_DATE,
        );
        assert_eq!(
            other.to_string(),
            "connection lost",
            "other errors pass through"
        );
    }

    #[test]
    fn windows_drive_mounts_are_dropped_from_a_wsl_path() {
        assert_eq!(
            without_windows_drive_mounts(
                "/home/me/.local/bin:/mnt/c/Users/me/AppData/Roaming/npm:/usr/bin:/mnt/d:/mnt/wsl/bin:/mnt/cd/bin"
            ),
            "/home/me/.local/bin:/usr/bin:/mnt/wsl/bin:/mnt/cd/bin",
            "only `/mnt/<drive letter>` entries are Windows drives; other mounts stay"
        );
        assert_eq!(without_windows_drive_mounts("/mnt/c/Windows"), "");
        assert_eq!(without_windows_drive_mounts(""), "");
    }

    /// "Install Now" types the command into a terminal and deliberately stops
    /// short of pressing return. A newline anywhere in these strings would run it
    /// instead — turning an offer into an unrequested `curl … | bash`.
    #[test]
    fn install_commands_never_carry_a_newline() {
        for builtin in BUILTIN_AGENTS {
            for command in [builtin.install_unix, builtin.install_windows] {
                assert!(
                    !command.contains('\n') && !command.contains('\r'),
                    "{} would execute on its own: {command:?}",
                    builtin.id
                );
                assert!(!command.trim().is_empty());
            }
        }
    }

    /// Nothing registers a built-in into `external_agents` any more, and nothing
    /// needs to: the rail reaches an agent through `builtin_agent` and
    /// `resolve_agent_binary`, neither of which reads that map. The map exists
    /// only for an `agent_servers` entry the user wrote themselves.
    ///
    /// This is the test that would fail if a future change re-introduced a
    /// registration path — and with it a network fetch on the cold-start path,
    /// which is the thing the fork removed.
    /// Terminals, git and language servers share the shell environment a
    /// lookup loads. A CLI that is simply not installed must not cost each of
    /// them a new login shell every time some menu asks about it.
    #[gpui::test]
    async fn a_missing_cli_keeps_the_shared_shell_environment(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let (store, environment) = create_agent_server_store_with_environment(cx);
        let empty = tempfile::tempdir().expect("a directory holding no CLI");
        store.update(cx, |store, _| {
            store.set_search_path_for_test(Some(empty.path().to_string_lossy().into_owned()))
        });
        environment.update(cx, |environment, cx| {
            environment.cache_default_environment_for_test(cx)
        });

        let binary = store
            .update(cx, |store, cx| {
                store.resolve_agent_binary(&AgentId::new(CLAUDE_CODE_AGENT_ID), cx)
            })
            .await;

        assert!(matches!(binary, Ok(AgentBinary::Missing(_))));
        assert!(environment.read_with(cx, |environment, cx| {
            environment.default_environment_is_cached_for_test(cx)
        }));
    }

    /// "Check Again" is the lookup that must see a `PATH` the shell profile
    /// gained since the environment was loaded.
    #[gpui::test]
    async fn a_recheck_drops_the_cached_shell_environment(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let (store, environment) = create_agent_server_store_with_environment(cx);
        let empty = tempfile::tempdir().expect("a directory holding no CLI");
        store.update(cx, |store, _| {
            store.set_search_path_for_test(Some(empty.path().to_string_lossy().into_owned()))
        });
        environment.update(cx, |environment, cx| {
            environment.cache_default_environment_for_test(cx)
        });

        store
            .update(cx, |store, cx| {
                store.recheck_agent_binary(&AgentId::new(CLAUDE_CODE_AGENT_ID), cx)
            })
            .await
            .expect("the lookup answers");

        assert!(!environment.read_with(cx, |environment, cx| {
            environment.default_environment_is_cached_for_test(cx)
        }));
    }

    #[gpui::test]
    async fn a_store_with_no_settings_registers_no_agents(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let store = create_agent_server_store(cx);

        store.read_with(cx, |store, _| {
            assert!(
                !store.has_external_agents(),
                "a default store registered {:?}",
                store.external_agents().collect::<Vec<_>>()
            );
        });

        // Every built-in is still reachable, just not through that map.
        for builtin in BUILTIN_AGENTS {
            assert!(builtin_agent(builtin.id).is_some());
        }
    }

    #[gpui::test]
    async fn a_user_entry_naming_a_builtin_id_does_not_displace_it(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let store = create_agent_server_store(cx);

        cx.update(|cx| {
            AllAgentServersSettings::override_global(
                AllAgentServersSettings(
                    [(
                        CLAUDE_CODE_AGENT_ID.to_string(),
                        settings::CustomAgentServerSettings::Custom {
                            path: PathBuf::from("/usr/local/bin/my-claude"),
                            args: Vec::new(),
                            env: HashMap::default(),
                            default_mode: None,
                            default_model: None,
                            favorite_models: Vec::new(),
                            default_config_options: HashMap::default(),
                            favorite_config_option_values: HashMap::default(),
                        }
                        .into(),
                    )]
                    .into_iter()
                    .collect(),
                ),
                cx,
            );
        });
        cx.run_until_parked();

        store.read_with(cx, |store, _| {
            assert_eq!(
                store.agent_source(&AgentId::new(CLAUDE_CODE_AGENT_ID)),
                Some(ExternalAgentSource::Custom),
                "the entry the user wrote is what the map holds"
            );
            assert_eq!(
                store.agent_source(&AgentId::new(CODEX_AGENT_ID)),
                None,
                "an agent nobody configured is absent, not a built-in entry"
            );
        });

        // And the point of the whole thing: naming a built-in id in
        // `agent_servers` must not cost the user that agent's rail button, which
        // resolves through `builtin_agent` and never looks at the map above.
        assert_eq!(
            builtin_agent(CLAUDE_CODE_AGENT_ID).map(|builtin| builtin.binary),
            Some("claude")
        );
    }

    /// The sealed decision, made mechanical.
    ///
    /// Codex ships two auto-approve flags and they are not interchangeable: this
    /// one keeps the workspace-write sandbox, the other drops it and Codex's own
    /// help calls that EXTREMELY DANGEROUS. Pointing this mapping at the second
    /// would hand every Codex user the more dangerous posture from a toggle that
    /// says nothing about sandboxes.
    #[test]
    fn codex_maps_to_the_sandboxed_variant() {
        let codex = builtin_agent(CODEX_AGENT_ID).expect("codex is a builtin");
        assert_eq!(codex.bypass_flag, Some("--approve-for-me"));
        assert_ne!(
            codex.bypass_flag,
            Some("--dangerously-bypass-approvals-and-sandbox"),
            "the no-sandbox variant is deliberately not offered"
        );
    }

    /// opencode is the odd one out and must stay visibly so.
    ///
    /// `--auto` auto-approves everything *except* what the user explicitly
    /// denied, so a deny-list still holds under it. The other four drop the
    /// asking outright. Giving opencode one of their spellings would be a claim
    /// that the five postures are the same, which they are not.
    #[test]
    fn opencode_is_not_flattened_into_the_others_posture() {
        let opencode = builtin_agent(OPENCODE_AGENT_ID).expect("opencode is a builtin");
        assert_eq!(opencode.bypass_flag, Some("--auto"));
        for other in [
            CLAUDE_CODE_AGENT_ID,
            ANTIGRAVITY_AGENT_ID,
            COPILOT_AGENT_ID,
            CODEX_AGENT_ID,
        ] {
            assert_ne!(
                builtin_agent(other).and_then(|agent| agent.bypass_flag),
                opencode.bypass_flag,
                "`{other}` must not share opencode's flag"
            );
        }
    }

    /// A sixth agent cannot compile without a value, but it can compile with
    /// `None`. This is what stops `None` being used as "decide later".
    #[test]
    fn every_builtin_has_a_decided_posture() {
        // Agents with no prompt to skip, each checked against its own `--help`:
        // the interactive `droid` (0.137) has no autonomy flag, `pi` (1.10)
        // never asks before it acts, `amp` (0.0.1797912038) has only a
        // setting, and `goose` (1.64) only its `GOOSE_MODE`.
        let nothing_to_bypass = [DROID_AGENT_ID, PI_AGENT_ID, AMP_AGENT_ID, GOOSE_AGENT_ID];
        for agent in BUILTIN_AGENTS {
            if nothing_to_bypass.contains(&agent.id) {
                assert!(agent.bypass_flag.is_none(), "`{}` gained a flag", agent.id);
                continue;
            }
            assert!(
                agent.bypass_flag.is_some(),
                "`{}` has no auto-approve posture recorded; if it genuinely has \
                 no such flag, say so here rather than leaving it undecided",
                agent.id
            );
        }
    }

    /// A wrong value here starts an agent on a stranger's text that does not
    /// ask, so every one is pinned, and so is that there is none.
    #[test]
    fn every_known_agent_has_a_decided_way_of_being_made_to_ask() {
        type Decision = (
            &'static [&'static str],
            &'static [(&'static str, &'static str)],
        );
        let decided: &[(&str, Decision)] = &[
            (
                CLAUDE_CODE_AGENT_ID,
                (&["--permission-mode", "default"], &[]),
            ),
            (
                CODEX_AGENT_ID,
                (
                    &[
                        "--ask-for-approval",
                        "on-request",
                        "--sandbox",
                        "read-only",
                        "-c",
                        "approvals_reviewer=user",
                    ],
                    &[],
                ),
            ),
            (GEMINI_AGENT_ID, (&["--approval-mode", "default"], &[])),
            (QWEN_CODE_AGENT_ID, (&["--approval-mode", "default"], &[])),
            (GOOSE_AGENT_ID, (&[], &[("GOOSE_MODE", "approve")])),
        ];
        for agent in crate::more_agents::known_agents() {
            let expected = decided
                .iter()
                .find(|(id, _)| *id == agent.id)
                .map(|(_, (args, env))| AskFirst { args, env });
            assert_eq!(agent.ask_first, expected, "{}", agent.id);
        }
        for (id, _) in decided {
            assert!(builtin_agent(id).is_some(), "{id} is not an agent");
        }
    }

    /// The two would contradict each other on one command line.
    #[test]
    fn what_makes_an_agent_ask_is_never_what_stops_it_asking() {
        for agent in crate::more_agents::known_agents() {
            let (Some(ask_first), Some(bypass_flag)) = (agent.ask_first, agent.bypass_flag) else {
                continue;
            };
            assert!(!ask_first.args.contains(&bypass_flag), "{}", agent.id);
        }
    }

    /// The flags read off each newer CLI's own `--help`, pinned: a wrong one
    /// would start an agent that acts without asking.
    #[test]
    fn the_newer_agents_skip_prompts_only_with_the_flag_their_help_lists() {
        let flag = |id: &str| builtin_agent(id).and_then(|agent| agent.bypass_flag);
        // Gemini CLI 0.74.1: `-y, --yolo  Automatically accept all actions`.
        assert_eq!(flag(GEMINI_AGENT_ID), Some("--yolo"));
        // Qwen Code 0.30.9: `-y, --yolo  Automatically accept all actions`.
        assert_eq!(flag(QWEN_CODE_AGENT_ID), Some("--yolo"));
        // Cursor Agent 2026.12.15: `-f, --force  Force allow commands unless
        // explicitly denied`; `--yolo` is only its alias.
        assert_eq!(flag(CURSOR_AGENT_ID), Some("--force"));
        assert_eq!(flag(AMP_AGENT_ID), None);
        assert_eq!(flag(GOOSE_AGENT_ID), None);
    }

    /// A bare `goose` opens its configuration wizard rather than a chat.
    #[test]
    fn only_goose_starts_through_a_subcommand() {
        for agent in BUILTIN_AGENTS {
            let expected: &[&str] = if agent.id == GOOSE_AGENT_ID {
                &["session"]
            } else {
                &[]
            };
            assert_eq!(agent.launch_args, expected, "{}", agent.id);
        }
    }

    /// Only the agents a commit message can be asked of carry a print mode; the
    /// rest are refused rather than run with flags nobody checked.
    #[test]
    fn an_agent_without_a_print_mode_is_never_run_for_an_answer() {
        for (_, id) in crate::commit_message_generation::COMMIT_MESSAGE_AGENTS {
            assert!(
                builtin_agent(id).is_some_and(|agent| agent.print_mode.is_some()),
                "{id} is offered for commit messages without a print mode"
            );
        }
        for id in [
            GEMINI_AGENT_ID,
            CURSOR_AGENT_ID,
            AMP_AGENT_ID,
            GOOSE_AGENT_ID,
            QWEN_CODE_AGENT_ID,
        ] {
            assert!(
                builtin_agent(id).is_some_and(|agent| agent.print_mode.is_none()),
                "{id}"
            );
        }
    }

    #[gpui::test]
    async fn a_print_run_of_an_agent_without_a_print_mode_is_refused(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let store = create_agent_server_store(cx);
        let answer = store
            .update(cx, |store, cx| {
                store.run_agent_print(
                    &AgentId::new(GOOSE_AGENT_ID),
                    None,
                    "describe".to_string(),
                    cx,
                )
            })
            .await;
        let error = answer.expect_err("goose has no print mode");
        assert!(
            error.to_string().contains("not run for a one-off answer"),
            "{error:#}"
        );
    }

    /// A remote client's run is forgotten when its handler is dropped midway,
    /// as it is when the connection goes, not only when it finishes.
    #[gpui::test]
    async fn a_dropped_print_run_handler_forgets_its_run(cx: &mut TestAppContext) {
        init_test_settings(cx);
        let store = create_agent_server_store(cx);
        let key = (proto::PeerId { owner_id: 1, id: 2 }, 7);
        let forget = |cx: &mut TestAppContext| {
            let guard = ForgetPrintRun {
                store: store.downgrade(),
                key,
                cx: cx.to_async(),
            };
            // Dropped inside an update of the store, the worst moment for it.
            store.update(cx, |_, _| drop(guard));
            cx.run_until_parked();
            store.read_with(cx, |store, _| store.print_runs_in_progress())
        };

        let (newer_run, newer_stop) = futures::channel::oneshot::channel::<()>();
        store.update(cx, |store, _| store.print_runs.insert(key, newer_run));
        assert_eq!(
            forget(cx),
            1,
            "a live run under the same id is not forgotten"
        );

        // What dropping the handler drops: the run's end of the channel.
        drop(newer_stop);
        assert_eq!(forget(cx), 0);
    }

    #[cfg(unix)]
    #[test]
    fn only_old_one_off_directories_are_swept() {
        let temp = tempfile::tempdir().expect("a temporary directory");
        let make = |name: &str, age: Duration| {
            let path = temp.path().join(name);
            std::fs::create_dir(&path).expect("a directory");
            std::fs::write(path.join("answer.txt"), "x").expect("a file in it");
            let modified = std::time::SystemTime::now() - age;
            std::fs::File::open(&path)
                .and_then(|directory| directory.set_modified(modified))
                .expect("the directory's age is set");
            path
        };
        let prefix = agent_sessions::EDITOR_DIRECTORY_PREFIX;
        let old = make(&format!("{prefix}old"), STALE_ONE_OFF_DIRECTORY * 2);
        let fresh = make(&format!("{prefix}fresh"), Duration::from_secs(60));
        let unrelated = make("someone-elses", STALE_ONE_OFF_DIRECTORY * 2);

        remove_stale_one_off_directories(temp.path());

        assert!(!old.exists(), "a day-old run's directory is removed");
        assert!(fresh.exists(), "a run going on now keeps its directory");
        assert!(
            unrelated.exists(),
            "only this editor's directories are touched"
        );
    }
}
