//! Points an agent at Zode's browser tools: each CLI learns about an MCP
//! server its own way, so this says what its command line, environment and
//! config files gain. The server is reached with `zode --nc <socket>`.

use project::agent_server_store::{
    AgentId, CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, OPENCODE_AGENT_ID,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use workspace::AGENT_BROWSER_MCP_SERVER_NAME as SERVER;

/// What an agent's launch gains to reach the browser tools.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct McpLaunch {
    /// Appended after every other argument.
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    /// Config files to write before the agent starts.
    pub(crate) files: Vec<(PathBuf, String)>,
}

/// Whether the agent can be handed an MCP server for one session only.
/// Antigravity cannot: its only way is `agy mcp add`, which edits the user's
/// own config for every session after.
pub(crate) fn takes_session_mcp_server(agent: &AgentId) -> bool {
    [
        CLAUDE_CODE_AGENT_ID,
        CODEX_AGENT_ID,
        COPILOT_AGENT_ID,
        OPENCODE_AGENT_ID,
    ]
    .contains(&agent.as_ref())
}

/// How `agent` is told about the server at `socket`, run by `zode` (as the
/// agent names it), with `config_dir` a private directory for any file it
/// reads, which the agent names `agent_config_dir` when it is elsewhere. The
/// socket stays this machine's: `zode` always runs here.
pub(crate) fn mcp_launch(
    agent: &AgentId,
    zode: &str,
    socket: &Path,
    config_dir: &Path,
    agent_config_dir: Option<&str>,
    opencode_standalone: bool,
) -> Option<McpLaunch> {
    let command = zode.to_string();
    let args = vec!["--nc".to_string(), socket.to_string_lossy().into_owned()];
    let config_file = |name: &str| {
        let agent_path = match agent_config_dir {
            Some(dir) => format!("{}/{name}", dir.trim_end_matches('/')),
            None => config_dir.join(name).display().to_string(),
        };
        (config_dir.join(name), agent_path)
    };
    match agent.as_ref() {
        CLAUDE_CODE_AGENT_ID => {
            let (path, agent_path) = config_file("claude-mcp.json");
            let config = json!({ "mcpServers": { SERVER: {
                "type": "stdio", "command": command, "args": args,
            }}});
            Some(McpLaunch {
                // One `=` form value: `--mcp-config` takes several, and would
                // swallow an argument after it otherwise.
                args: vec![format!("--mcp-config={agent_path}")],
                files: vec![(path, config.to_string())],
                ..McpLaunch::default()
            })
        }
        COPILOT_AGENT_ID => {
            let (path, agent_path) = config_file("copilot-mcp.json");
            let config = json!({ "mcpServers": { SERVER: {
                "type": "local", "command": command, "args": args, "tools": ["*"],
            }}});
            Some(McpLaunch {
                args: vec![
                    "--additional-mcp-config".to_string(),
                    format!("@{agent_path}"),
                ],
                files: vec![(path, config.to_string())],
                ..McpLaunch::default()
            })
        }
        CODEX_AGENT_ID => Some(McpLaunch {
            args: vec![
                "-c".to_string(),
                format!("mcp_servers.{SERVER}.command={}", toml_string(&command)),
                "-c".to_string(),
                format!(
                    "mcp_servers.{SERVER}.args=[{}]",
                    args.iter()
                        .map(|arg| toml_string(arg))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ],
            ..McpLaunch::default()
        }),
        OPENCODE_AGENT_ID => {
            let (path, agent_path) = config_file("opencode.json");
            let command: Vec<String> = std::iter::once(command).chain(args).collect();
            let config = if opencode_standalone {
                json!({ "mcp": { "servers": { SERVER: {
                    "type": "local", "command": command, "protocol": "legacy",
                }}}})
            } else {
                json!({ "mcp": { SERVER: {
                    "type": "local", "command": command, "enabled": true,
                }}})
            };
            Some(McpLaunch {
                // A path rather than the JSON itself: an environment value
                // full of quotes and backslashes is mangled on its way
                // through `wsl.exe` into WSL.
                env: vec![("OPENCODE_CONFIG".to_string(), agent_path)],
                files: vec![(path, config.to_string())],
                ..McpLaunch::default()
            })
        }
        _ => None,
    }
}

/// `value` as a TOML string, which Codex's `-c` parses its values as. A
/// literal string where it can be one: a Windows path then reaches Codex with
/// its backslashes as they are and no double quotes for a shell to strip.
fn toml_string(value: &str) -> String {
    if !value.contains('\'') && !value.chars().any(char::is_control) {
        return format!("'{value}'");
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            ch if ch.is_control() => quoted.push_str(&format!("\\u{:04X}", ch as u32)),
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(agent: &'static str) -> Option<McpLaunch> {
        mcp_launch(
            &AgentId(agent.into()),
            r"C:\Program Files\Zode\Zode.exe",
            Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            Path::new(r"C:\Temp\zed-mcp1"),
            None,
            false,
        )
    }

    /// The same server, for an agent inside WSL.
    fn launch_in_wsl(agent: &'static str) -> Option<McpLaunch> {
        mcp_launch(
            &AgentId(agent.into()),
            "/mnt/c/Program Files/Zode/Zode.exe",
            Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            Path::new(r"C:\Temp\zed-mcp1"),
            Some("/mnt/c/Temp/zed-mcp1/"),
            false,
        )
    }

    #[test]
    fn an_agent_in_wsl_runs_the_windows_bridge_against_the_windows_socket() {
        let launch = launch_in_wsl(CLAUDE_CODE_AGENT_ID).unwrap();
        assert_eq!(
            launch.args,
            ["--mcp-config=/mnt/c/Temp/zed-mcp1/claude-mcp.json"]
        );
        assert_eq!(
            launch.files[0].0,
            Path::new(r"C:\Temp\zed-mcp1").join("claude-mcp.json"),
            "the file is written here, where Zode runs"
        );
        let server = server_in(&launch.files[0].1, "mcpServers");
        assert_eq!(server["command"], "/mnt/c/Program Files/Zode/Zode.exe");
        assert_eq!(
            server["args"],
            json!(["--nc", r"C:\Temp\zed-mcp1\mcp.sock"])
        );

        let copilot = launch_in_wsl(COPILOT_AGENT_ID).unwrap();
        assert_eq!(copilot.args[1], "@/mnt/c/Temp/zed-mcp1/copilot-mcp.json");
        let codex = launch_in_wsl(CODEX_AGENT_ID).unwrap();
        assert_eq!(
            codex.args[1],
            "mcp_servers.zode.command='/mnt/c/Program Files/Zode/Zode.exe'"
        );
    }

    fn server_in(file: &str, servers_key: &str) -> serde_json::Value {
        let config: serde_json::Value = serde_json::from_str(file).unwrap();
        config[servers_key][SERVER].clone()
    }

    #[test]
    fn claude_reads_a_config_file_given_as_one_argument() {
        let launch = launch(CLAUDE_CODE_AGENT_ID).unwrap();
        let path = Path::new(r"C:\Temp\zed-mcp1").join("claude-mcp.json");
        assert_eq!(launch.args, [format!("--mcp-config={}", path.display())]);
        assert_eq!(launch.files.len(), 1);
        assert_eq!(launch.files[0].0, path);
        let server = server_in(&launch.files[0].1, "mcpServers");
        assert_eq!(server["command"], r"C:\Program Files\Zode\Zode.exe");
        assert_eq!(
            server["args"],
            json!(["--nc", r"C:\Temp\zed-mcp1\mcp.sock"])
        );
    }

    #[test]
    fn copilot_reads_an_extra_config_file_with_every_tool_allowed() {
        let launch = launch(COPILOT_AGENT_ID).unwrap();
        assert_eq!(launch.args[0], "--additional-mcp-config");
        assert!(launch.args[1].starts_with('@'));
        let server = server_in(&launch.files[0].1, "mcpServers");
        assert_eq!(server["type"], "local");
        assert_eq!(server["tools"], json!(["*"]));
    }

    #[test]
    fn codex_gets_literal_toml_strings_that_keep_windows_backslashes() {
        let launch = launch(CODEX_AGENT_ID).unwrap();
        assert_eq!(
            launch.args,
            [
                "-c",
                r"mcp_servers.zode.command='C:\Program Files\Zode\Zode.exe'",
                "-c",
                r"mcp_servers.zode.args=['--nc', 'C:\Temp\zed-mcp1\mcp.sock']",
            ]
        );
        assert!(launch.files.is_empty());
    }

    #[test]
    fn opencode_is_pointed_at_a_config_file_by_the_environment() {
        let launch = launch(OPENCODE_AGENT_ID).unwrap();
        assert!(launch.args.is_empty());
        let path = Path::new(r"C:\Temp\zed-mcp1").join("opencode.json");
        assert_eq!(
            launch.env,
            [("OPENCODE_CONFIG".to_string(), path.display().to_string())]
        );
        let server = server_in(&launch.files[0].1, "mcp");
        assert_eq!(
            server["command"],
            json!([
                r"C:\Program Files\Zode\Zode.exe",
                "--nc",
                r"C:\Temp\zed-mcp1\mcp.sock"
            ])
        );
        let in_wsl = launch_in_wsl(OPENCODE_AGENT_ID).unwrap();
        assert_eq!(in_wsl.env[0].1, "/mnt/c/Temp/zed-mcp1/opencode.json");
    }

    #[test]
    fn opencode_v2_reads_its_nested_mcp_config() {
        let launch = mcp_launch(
            &AgentId(OPENCODE_AGENT_ID.into()),
            "/mnt/c/Program Files/Zode/Zode.exe",
            Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            Path::new(r"C:\Temp\zed-mcp1"),
            Some("/mnt/c/Temp/zed-mcp1/"),
            true,
        )
        .unwrap();
        assert_eq!(launch.env[0].1, "/mnt/c/Temp/zed-mcp1/opencode.json");
        let config: serde_json::Value = serde_json::from_str(&launch.files[0].1).unwrap();
        assert_eq!(
            config,
            json!({ "mcp": { "servers": { SERVER: {
                "type": "local",
                "command": ["/mnt/c/Program Files/Zode/Zode.exe", "--nc", r"C:\Temp\zed-mcp1\mcp.sock"],
                "protocol": "legacy",
            }}}})
        );
    }

    #[test]
    fn an_agent_without_a_per_session_server_gets_nothing() {
        assert!(!takes_session_mcp_server(&AgentId(
            project::agent_server_store::ANTIGRAVITY_AGENT_ID.into()
        )));
        assert!(launch(project::agent_server_store::ANTIGRAVITY_AGENT_ID).is_none());
        assert!(launch("my-custom-agent").is_none());
        assert!(takes_session_mcp_server(&AgentId(
            CLAUDE_CODE_AGENT_ID.into()
        )));
    }

    #[test]
    fn toml_strings_escape_quotes_and_controls() {
        assert_eq!(toml_string(r#"a"b"#), r#"'a"b'"#);
        assert_eq!(toml_string("it's"), r#""it's""#);
        assert_eq!(toml_string("a\nb"), r#""a\u000Ab""#);
    }
}
