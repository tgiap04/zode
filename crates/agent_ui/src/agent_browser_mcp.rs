//! Points an agent at MCP servers, Zode's own and the user's: each CLI learns
//! about one its own way, so this says what its command line, environment and
//! config files gain.

use agent_toolkit::mcp_servers::{McpServer, McpTransport, RESERVED_NAMES};
use project::agent_server_store::{
    AgentId, CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, OPENCODE_AGENT_ID,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use util::ResultExt as _;

/// What an agent's launch gains to reach its MCP servers.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct McpLaunch {
    /// Appended after every other argument.
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    /// Config files to write before the agent starts.
    pub(crate) files: Vec<(PathBuf, String)>,
    /// Servers of the user's that this launch could not be given safely.
    pub(crate) left_out: Vec<String>,
}

/// What a launch on a command line has to work with.
#[derive(Clone, Copy, Default)]
pub(crate) struct CommandLine<'a> {
    /// Zode's own program, for an agent on this machine: `zode --run-mcp` runs
    /// a server described in a file, which keeps it off the command line.
    pub(crate) zode: Option<&'a str>,
    /// Whether `cmd.exe` reads the command line first.
    pub(crate) through_cmd: bool,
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

/// One of Zode's own servers, reached with `zode --nc <socket>`. The socket
/// stays this machine's: `zode` always runs here.
pub(crate) fn zode_server(name: &str, zode: &str, socket: &Path) -> McpServer {
    McpServer {
        name: name.to_string(),
        enabled: true,
        disabled_agents: Default::default(),
        signed_in: false,
        transport: McpTransport::Stdio {
            command: zode.to_string(),
            args: vec!["--nc".to_string(), socket.to_string_lossy().into_owned()],
            env: Default::default(),
        },
        name_is_derived: false,
    }
}

/// How `agent` is told about `servers`, all of them in one go: OpenCode reads
/// a single extra config file, so a second one would replace the first.
/// `config_dir` is a private directory for any file it reads, which the agent
/// names `agent_config_dir` when it is elsewhere.
pub(crate) fn mcp_launch(
    agent: &AgentId,
    servers: &[McpServer],
    config_dir: &Path,
    agent_config_dir: Option<&str>,
    opencode_standalone: bool,
    command_line: CommandLine,
) -> Option<McpLaunch> {
    if servers.is_empty() {
        return None;
    }
    let config_file = |name: &str| {
        let agent_path = match agent_config_dir {
            Some(dir) => format!("{}/{name}", dir.trim_end_matches('/')),
            None => config_dir.join(name).display().to_string(),
        };
        (config_dir.join(name), agent_path)
    };
    let all = |entry: &dyn Fn(&McpServer) -> Value| -> Value {
        servers
            .iter()
            .map(|server| (server.name.clone(), entry(server)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    match agent.as_ref() {
        CLAUDE_CODE_AGENT_ID => {
            let (path, agent_path) = config_file("claude-mcp.json");
            let config = json!({ "mcpServers": all(&|server| common_entry(server, "stdio")) });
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
            let config = json!({ "mcpServers": all(&|server| {
                let mut entry = common_entry(server, "local");
                entry["tools"] = json!(["*"]);
                entry
            }) });
            Some(McpLaunch {
                args: vec![
                    "--additional-mcp-config".to_string(),
                    format!("@{agent_path}"),
                ],
                files: vec![(path, config.to_string())],
                ..McpLaunch::default()
            })
        }
        CODEX_AGENT_ID => {
            let launch = codex_launch(servers, &config_file, command_line);
            (launch != McpLaunch::default()).then_some(launch)
        }
        OPENCODE_AGENT_ID => {
            let (path, agent_path) = config_file("opencode.json");
            let entries = all(&|server| opencode_entry(server, opencode_standalone));
            let config = if opencode_standalone {
                json!({ "mcp": { "servers": entries } })
            } else {
                json!({ "mcp": entries })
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

/// The shape Claude and Copilot share, but for what they call a local server.
fn common_entry(server: &McpServer, local: &str) -> Value {
    let remote = |kind: &str, url: &str, headers: &BTreeMap<String, String>| {
        let mut entry = json!({ "type": kind, "url": url });
        if !headers.is_empty() {
            entry["headers"] = json!(headers);
        }
        entry
    };
    match &server.transport {
        McpTransport::Stdio { command, args, env } => {
            let mut entry = json!({ "type": local, "command": command, "args": args });
            if !env.is_empty() {
                entry["env"] = json!(env);
            }
            entry
        }
        McpTransport::Http { url, headers } => remote("http", url, headers),
        McpTransport::Sse { url, headers } => remote("sse", url, headers),
    }
}

fn opencode_entry(server: &McpServer, standalone: bool) -> Value {
    let mut entry = match &server.transport {
        McpTransport::Stdio { command, args, env } => {
            let command: Vec<&String> = std::iter::once(command).chain(args).collect();
            let mut entry = json!({ "type": "local", "command": command });
            if !env.is_empty() {
                entry["environment"] = json!(env);
            }
            entry
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            let mut entry = json!({ "type": "remote", "url": url });
            if !headers.is_empty() {
                entry["headers"] = json!(headers);
            }
            entry
        }
    };
    if standalone {
        entry["protocol"] = json!("legacy");
    } else {
        entry["enabled"] = json!(true);
    }
    entry
}

/// Codex has no file to read servers from for one session, only `-c`. Every
/// process on the machine can read a command line and `cmd.exe` acts on parts
/// of one, so each of the user's servers is described in a file and started from
/// it: by `zode --run-mcp`, or inside WSL, where `zode` cannot start it, by `sh`.
/// Which of them hold a key is not guessed: any argument can be one.
///
/// A header Codex adds itself comes from its command line or from a variable of
/// its own, which what it starts can read. So `zode --run-mcp` speaks to a
/// server that has headers, and inside WSL, where it cannot, the server is left
/// out.
fn codex_launch(
    servers: &[McpServer],
    config_file: &dyn Fn(&str) -> (PathBuf, String),
    command_line: CommandLine,
) -> McpLaunch {
    let list = |values: &[String]| {
        let values: Vec<String> = values.iter().map(|value| toml_string(value)).collect();
        format!("[{}]", values.join(", "))
    };
    let is_safe = |text: &str| !(command_line.through_cmd && means_something_to_cmd(text));
    let mut launch = McpLaunch::default();
    for server in servers {
        if let McpTransport::Sse { .. } = &server.transport {
            log::warn!("Codex takes no SSE servers; leaving out {}", server.name);
            continue;
        }
        let entry = codex_entry(server, config_file, command_line, &list)
            // The name is part of a path and of the command line. The list can
            // be edited by hand.
            .filter(|_| agent_toolkit::mcp_servers::is_name(&server.name))
            .filter(|entry| entry.settings.iter().all(|(_, value)| is_safe(value)));
        let Some(entry) = entry else {
            launch.left_out.push(server.name.clone());
            continue;
        };
        for (key, value) in entry.settings {
            launch.args.push("-c".to_string());
            launch
                .args
                .push(format!("mcp_servers.{}.{key}={value}", server.name));
        }
        launch.files.extend(entry.file);
    }
    launch
}

#[derive(Default)]
struct CodexEntry {
    settings: Vec<(&'static str, String)>,
    file: Option<(PathBuf, String)>,
}

/// `None` for a server that cannot be described without a key of it on a
/// command line.
fn codex_entry(
    server: &McpServer,
    config_file: &dyn Fn(&str) -> (PathBuf, String),
    command_line: CommandLine,
    list: &dyn Fn(&[String]) -> String,
) -> Option<CodexEntry> {
    let mut entry = CodexEntry::default();
    // What has `zode` do what a file says.
    let run_mcp = |contents: String| {
        let (path, agent_path) = config_file(&format!("codex-{}.json", server.name));
        let args = vec!["--run-mcp".to_string(), agent_path];
        (args, path, contents)
    };
    let (runner, (args, path, contents)) = match &server.transport {
        McpTransport::Stdio { command, args, env } => {
            let misread = command_line.through_cmd
                && std::iter::once(command)
                    .chain(args)
                    .any(|text| means_something_to_cmd(text));
            if RESERVED_NAMES.contains(&server.name.as_str()) && !misread {
                entry.settings.push(("command", toml_string(command)));
                entry.settings.push(("args", list(args)));
                return Some(entry);
            }
            match command_line.zode {
                Some(zode) => (zode, run_mcp(json!(server.transport).to_string())),
                None => {
                    let (path, agent_path) = config_file(&format!("codex-{}.sh", server.name));
                    let script = shell_script(command, args, env)?;
                    ("sh", (vec![agent_path], path, script))
                }
            }
        }
        McpTransport::Http { url, headers } if headers.is_empty() => {
            if holds_a_key(url) {
                return None;
            }
            entry.settings.push(("url", toml_string(url)));
            return Some(entry);
        }
        McpTransport::Http { .. } => {
            let zode = command_line.zode?;
            let described = server.behind_headers()?;
            (zode, run_mcp(serde_json::to_string(&described).log_err()?))
        }
        McpTransport::Sse { .. } => return None,
    };
    entry.settings.push(("command", toml_string(runner)));
    entry.settings.push(("args", list(&args)));
    entry.file = Some((path, contents));
    Some(entry)
}

/// A script that becomes the server. `None` when a variable's name is not one
/// a shell can set.
fn shell_script(command: &str, args: &[String], env: &BTreeMap<String, String>) -> Option<String> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let mut script = String::new();
    for (name, value) in env {
        let is_name = name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_');
        if !is_name {
            return None;
        }
        script.push_str(&format!("export {name}={}\n", quote(value)));
    }
    script.push_str("exec");
    for word in std::iter::once(command).chain(args.iter().map(String::as_str)) {
        script.push(' ');
        script.push_str(&quote(word));
    }
    script.push('\n');
    Some(script)
}

/// Whether an address may carry a sign-in: as `user:password@`, or anywhere in
/// its query, where a key goes by `code`, `sig` and any other name. One in the
/// path cannot be told from a path.
fn holds_a_key(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return true;
    };
    !url.username().is_empty() || url.password().is_some() || url.query().is_some()
}

/// Whether `cmd.exe` would take part of `text` for something other than text,
/// even within quotes.
fn means_something_to_cmd(text: &str) -> bool {
    text.contains(['&', '|', '<', '>', '^', '%', '!', '"']) || text.contains(char::is_control)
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
    use agent_toolkit::mcp_servers::Started;
    use context_server::remote_server::RemoteServer;
    use http_client::{FakeHttpClient, Response};
    use std::sync::{Arc, Mutex};
    use workspace::AGENT_BROWSER_MCP_SERVER_NAME as SERVER;

    fn launch(agent: &'static str) -> Option<McpLaunch> {
        mcp_launch(
            &AgentId(agent.into()),
            &[zode_server(
                SERVER,
                r"C:\Program Files\Zode\Zode.exe",
                Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            )],
            Path::new(r"C:\Temp\zed-mcp1"),
            None,
            false,
            CommandLine::default(),
        )
    }

    /// The same server, for an agent inside WSL.
    fn launch_in_wsl(agent: &'static str) -> Option<McpLaunch> {
        mcp_launch(
            &AgentId(agent.into()),
            &[zode_server(
                SERVER,
                "/mnt/c/Program Files/Zode/Zode.exe",
                Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            )],
            Path::new(r"C:\Temp\zed-mcp1"),
            Some("/mnt/c/Temp/zed-mcp1/"),
            false,
            CommandLine::default(),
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
            &[zode_server(
                SERVER,
                "/mnt/c/Program Files/Zode/Zode.exe",
                Path::new(r"C:\Temp\zed-mcp1\mcp.sock"),
            )],
            Path::new(r"C:\Temp\zed-mcp1"),
            Some("/mnt/c/Temp/zed-mcp1/"),
            true,
            CommandLine::default(),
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

    fn user_servers() -> Vec<McpServer> {
        agent_toolkit::mcp_servers::parse(
            r#"{"mcpServers": {
                "db": {"command": "npx", "args": ["db"], "env": {"DB_KEY": "s3cret", "PATH": "/x"}},
                "web": {"url": "https://mcp.example.com", "headers": {"Authorization": "Bearer s3cret"}},
                "old": {"type": "sse", "url": "https://sse.example.com"}
            }}"#,
        )
        .unwrap()
    }

    fn launch_all(agent: &'static str, standalone: bool) -> McpLaunch {
        let mut servers = vec![zode_server(SERVER, "zode", Path::new("/s"))];
        servers.extend(user_servers());
        mcp_launch(
            &AgentId(agent.into()),
            &servers,
            Path::new("/tmp/x"),
            None,
            standalone,
            CommandLine::default(),
        )
        .unwrap()
    }

    #[test]
    fn the_users_servers_go_in_the_same_file_as_zodes_own() {
        let claude = launch_all(CLAUDE_CODE_AGENT_ID, false);
        let config: Value = serde_json::from_str(&claude.files[0].1).unwrap();
        assert_eq!(
            config["mcpServers"],
            json!({
                "zode": {"type": "stdio", "command": "zode", "args": ["--nc", "/s"]},
                "db": {"type": "stdio", "command": "npx", "args": ["db"],
                    "env": {"DB_KEY": "s3cret", "PATH": "/x"}},
                "web": {"type": "http", "url": "https://mcp.example.com",
                    "headers": {"Authorization": "Bearer s3cret"}},
                "old": {"type": "sse", "url": "https://sse.example.com"},
            })
        );
        let copilot = launch_all(COPILOT_AGENT_ID, false);
        let config: Value = serde_json::from_str(&copilot.files[0].1).unwrap();
        assert_eq!(config["mcpServers"]["db"]["type"], "local");
        assert_eq!(config["mcpServers"]["web"]["tools"], json!(["*"]));

        let opencode = launch_all(OPENCODE_AGENT_ID, false);
        assert_eq!(opencode.files.len(), 1);
        let config: Value = serde_json::from_str(&opencode.files[0].1).unwrap();
        assert_eq!(
            config["mcp"]["db"],
            json!({"type": "local", "command": ["npx", "db"], "enabled": true,
                "environment": {"DB_KEY": "s3cret", "PATH": "/x"}})
        );
        assert_eq!(config["mcp"]["old"]["type"], "remote");
        let v2 = launch_all(OPENCODE_AGENT_ID, true);
        let config: Value = serde_json::from_str(&v2.files[0].1).unwrap();
        assert_eq!(config["mcp"]["servers"]["web"]["protocol"], "legacy");
    }

    fn codex(servers: &[McpServer], zode: Option<&str>, through_cmd: bool) -> McpLaunch {
        let command_line = CommandLine { zode, through_cmd };
        let config_file = |name: &str| {
            let path = Path::new("/tmp/x").join(name);
            let agent_path = path.display().to_string();
            (path, agent_path)
        };
        codex_launch(servers, &config_file, command_line)
    }

    fn arguments_of<'a>(launch: &'a McpLaunch, server: &str) -> Vec<&'a str> {
        let prefix = format!("mcp_servers.{server}.");
        launch
            .args
            .iter()
            .filter_map(|arg| arg.strip_prefix(&prefix))
            .collect()
    }

    #[test]
    fn a_codex_server_with_keys_is_run_from_a_file() {
        let launch = codex(&user_servers(), Some("/bin/zode"), false);
        assert!(!launch.args.iter().any(|arg| arg.contains("s3cret")));
        assert!(
            launch.env.is_empty(),
            "what a server is given is not given to Codex: {:?}",
            launch.env
        );
        let file = Path::new("/tmp/x").join("codex-db.json");
        assert_eq!(
            arguments_of(&launch, "db"),
            [
                "command='/bin/zode'".to_string(),
                format!("args=['--run-mcp', '{}']", file.display()),
            ]
        );
        assert_eq!(launch.files[0].0, file);
        assert_eq!(
            serde_json::from_str::<Value>(&launch.files[0].1).unwrap(),
            json!({"type": "stdio", "command": "npx", "args": ["db"],
                "env": {"DB_KEY": "s3cret", "PATH": "/x"}})
        );
        let file = Path::new("/tmp/x").join("codex-web.json");
        assert_eq!(
            arguments_of(&launch, "web"),
            [
                "command='/bin/zode'".to_string(),
                format!("args=['--run-mcp', '{}']", file.display()),
            ]
        );
        assert!(arguments_of(&launch, "old").is_empty());
    }

    #[gpui::test]
    async fn a_codex_server_with_headers_gets_them_from_the_forwarder_alone() {
        let servers = agent_toolkit::mcp_servers::parse(
            r#"{"web": {"url": "https://mcp.example.com/mcp", "headers":
                    {"Authorization": "Bearer s3cret", "X-Key": "k3y"}},
                "open": {"url": "https://open.example.com/mcp"}}"#,
        )
        .unwrap();
        let launch = codex(&servers, Some("/bin/zode"), false);
        assert!(launch.env.is_empty(), "{:?}", launch.env);
        let command_line = launch.args.join(" ");
        for kept in ["s3cret", "k3y", "Authorization", "X-Key", "ZODE_MCP_HEADER"] {
            assert!(!command_line.contains(kept), "{kept}: {command_line}");
        }
        assert_eq!(
            arguments_of(&launch, "open"),
            ["url='https://open.example.com/mcp'"]
        );
        let [(path, contents)] = &launch.files[..] else {
            panic!("one description: {}", launch.files.len());
        };
        assert!(command_line.contains(&path.display().to_string()));

        // What `zode --run-mcp` does with that file.
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("web.json");
        std::fs::write(&file, contents).unwrap();
        let Started::Forward(server) = agent_toolkit::mcp_servers::run(&file).unwrap() else {
            panic!("it is not a program");
        };
        assert!(server.without_sign_in);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let http_client = FakeHttpClient::create({
            let asked = asked.clone();
            move |request| {
                asked
                    .lock()
                    .unwrap()
                    .push((request.uri().to_string(), request.headers().clone()));
                async {
                    anyhow::Ok(
                        Response::builder()
                            .header("content-type", "application/json")
                            .body(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.into())?,
                    )
                }
            }
        });
        let remote = RemoteServer::new(
            http_client,
            url::Url::parse(&server.url).unwrap(),
            &server.headers,
            None,
        )
        .unwrap();
        remote
            .send(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
                &mut |_| {},
            )
            .await
            .unwrap();
        let asked = asked.lock().unwrap();
        let (address, headers) = &asked[0];
        assert_eq!(address, "https://mcp.example.com/mcp");
        assert_eq!(headers["authorization"], "Bearer s3cret");
        assert_eq!(headers["x-key"], "k3y");
        let printed = format!("{headers:?}");
        assert!(
            !printed.contains("s3cret") && !printed.contains("k3y"),
            "a request written to a log hides them: {printed}"
        );
    }

    #[test]
    fn a_codex_server_with_headers_may_have_a_key_in_its_address() {
        let servers = agent_toolkit::mcp_servers::parse(
            r#"{"azure": {"url": "https://x.dev/mcp?code=s3cret", "headers": {"X-Key": "k3y"}}}"#,
        )
        .unwrap();
        let launch = codex(&servers, Some("/bin/zode"), false);
        assert!(launch.left_out.is_empty(), "{:?}", launch.left_out);
        assert!(
            !launch
                .args
                .iter()
                .any(|arg| arg.contains("s3cret") || arg.contains("x.dev"))
        );
        assert!(launch.files[0].1.contains("s3cret"));
    }

    #[test]
    fn no_agent_is_given_a_header_on_its_command_line_or_in_a_variable() {
        for agent in [
            CLAUDE_CODE_AGENT_ID,
            CODEX_AGENT_ID,
            COPILOT_AGENT_ID,
            OPENCODE_AGENT_ID,
        ] {
            let launch = launch_all(agent, false);
            let told = format!("{:?} {:?}", launch.args, launch.env);
            assert!(!told.contains("s3cret"), "{agent}: {told}");
        }
    }

    #[test]
    fn a_codex_in_wsl_runs_servers_with_keys_from_a_script() {
        let servers = agent_toolkit::mcp_servers::parse(
            r#"{"a": {"command": "a", "args": ["it's", "$HOME"], "env": {"KEY": "s3cret"}},
                "b": {"command": "b", "env": {"NOT-A-NAME": "s3cret"}},
                "web": {"url": "https://x.dev", "headers": {"Authorization": "s3cret"}},
                "open": {"url": "https://x.dev/mcp"}}"#,
        )
        .unwrap();
        let launch = codex(&servers, None, false);
        assert!(launch.env.is_empty(), "it would travel on a command line");
        assert!(!launch.args.iter().any(|arg| arg.contains("s3cret")));
        assert_eq!(launch.left_out, ["b", "web"]);
        assert_eq!(arguments_of(&launch, "a")[0], "command='sh'");
        assert_eq!(
            launch.files[0].1,
            "export KEY='s3cret'\nexec 'a' 'it'\\''s' '$HOME'\n"
        );
        assert_eq!(arguments_of(&launch, "open"), ["url='https://x.dev/mcp'"]);
    }

    #[test]
    fn a_codex_server_that_cannot_be_named_safely_is_left_out() {
        let mut servers = user_servers();
        for (server, name) in servers.iter_mut().zip(["a&calc", "../x", "old"]) {
            server.name = name.into();
        }
        let launch = codex(&servers, Some("/bin/zode"), false);
        assert!(
            launch.args.is_empty() && launch.files.is_empty(),
            "{launch:?}"
        );
        for url in [
            "https://x.dev/mcp?apiKey=1",
            "https://me:pw@x.dev/mcp",
            "https://x.dev/?access_token=1",
            "https://x.dev/mcp?code=1",
            "https://x.dev/mcp?sig=1",
        ] {
            assert!(holds_a_key(url), "{url}");
        }
        assert!(!holds_a_key("https://x.dev/mcp"));
    }

    #[test]
    fn nothing_of_a_server_reaches_cmd_as_a_command() {
        let servers = agent_toolkit::mcp_servers::parse(
            r#"{"web": {"url": "https://host/sse?a=1&calc"},
                "run": {"command": "npx", "args": ["x", "%PATH%&calc"]},
                "fine": {"command": "npx", "args": ["-y", "a b"]}}"#,
        )
        .unwrap();
        let launch = codex(&servers, Some(r"C:\Zode\zode.exe"), true);
        assert!(
            !launch.args.iter().any(|arg| arg.contains(['&', '%'])),
            "{:?}",
            launch.args
        );
        assert_eq!(launch.left_out, ["web"]);
        assert!(arguments_of(&launch, "run")[0].contains("zode.exe"));
        assert!(arguments_of(&launch, "fine")[0].contains("zode.exe"));
    }

    #[test]
    fn a_key_in_a_servers_arguments_or_address_never_reaches_the_command_line() {
        let servers = agent_toolkit::mcp_servers::parse(
            r#"{"base": {"command": "npx", "args": ["-y", "base", "--access-token", "s3cret"]},
                "azure": {"url": "https://x.dev/mcp?code=s3cret"}}"#,
        )
        .unwrap();
        for zode in [Some("/bin/zode"), None] {
            let launch = codex(&servers, zode, false);
            assert!(!launch.args.iter().any(|arg| arg.contains("s3cret")));
            assert!(launch.env.is_empty());
            assert_eq!(launch.left_out, ["azure"]);
            assert_eq!(arguments_of(&launch, "base").len(), 2);
            assert!(launch.files[0].1.contains("s3cret"));
        }
    }

    #[test]
    fn nothing_to_attach_changes_nothing() {
        assert!(
            mcp_launch(
                &AgentId(OPENCODE_AGENT_ID.into()),
                &[],
                Path::new("/tmp/x"),
                None,
                false,
                CommandLine::default(),
            )
            .is_none()
        );
    }
}
