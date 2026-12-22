//! One list of MCP servers for every agent.
//!
//! The list is handed to an agent when it starts, never written into the
//! agent's own config, so removing a server here removes it everywhere.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The names of the servers Zode itself attaches, which a user's may not take.
pub const RESERVED_NAMES: [&str; 2] = ["zode", "zode_agents"];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Agents this server is kept from, by id. The exceptions rather than the
    /// members, so an agent added later gets the list like the others.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_agents: BTreeSet<String>,
    pub transport: McpTransport,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

/// Prints names only: the environment and the headers hold keys.
impl std::fmt::Debug for McpServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "McpServer({}, {})", self.name, self.summary())
    }
}

fn enabled_by_default() -> bool {
    true
}

impl McpServer {
    pub fn serves(&self, agent: &str) -> bool {
        self.enabled && !self.disabled_agents.contains(agent)
    }

    /// What the server runs or where it is, without its keys: neither the
    /// arguments of a command nor the query of a URL, which can carry one.
    pub fn summary(&self) -> String {
        match &self.transport {
            McpTransport::Stdio { command, .. } => command.clone(),
            McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => {
                let end = url.find(['?', '#']).unwrap_or(url.len());
                let url = &url[..end];
                let Some((scheme, rest)) = url.split_once("://") else {
                    return url.to_string();
                };
                // Only before the path: an `@` in it is part of a name.
                let host_end = rest.find('/').unwrap_or(rest.len());
                let host = rest[..host_end].rsplit('@').next().unwrap_or_default();
                format!("{scheme}://{host}{}", &rest[host_end..])
            }
        }
    }
}

pub fn file() -> PathBuf {
    paths::config_dir().join("agent_mcp_servers.json")
}

/// Runs the server described in `file` with this process's own standard
/// streams, and gives its exit code once it has ended.
#[allow(clippy::disallowed_methods, reason = "runs in a process of its own")]
pub fn run(file: &Path) -> Result<i32> {
    let transport: McpTransport = serde_json::from_slice(&std::fs::read(file)?)
        .with_context(|| format!("{} describes no server", file.display()))?;
    let McpTransport::Stdio { command, args, env } = transport else {
        anyhow::bail!("a remote server is not run");
    };
    // Found the way a shell would: on Windows `npx` is `npx.cmd`.
    let program = which::which(&command).unwrap_or_else(|_| command.into());
    let mut server = util::command::new_std_command(&program);
    server.args(args).envs(env);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        Err(server.exec()).with_context(|| format!("starting {}", program.display()))
    }
    #[cfg(not(unix))]
    {
        let status = server
            .status()
            .with_context(|| format!("starting {}", program.display()))?;
        Ok(status.code().unwrap_or(1))
    }
}

/// Adds `added`, replacing a server of the same name but keeping which agents
/// it was switched off for.
pub fn merge(servers: &mut Vec<McpServer>, added: Vec<McpServer>) {
    for mut server in added {
        match servers.iter_mut().find(|known| known.name == server.name) {
            Some(known) => {
                server.disabled_agents = std::mem::take(&mut known.disabled_agents);
                *known = server;
            }
            None => servers.push(server),
        }
    }
}

/// Reads what people have at hand: a URL, a command line, an `mcpServers`
/// block, or the `claude mcp add` / `codex mcp add` line a README gives.
pub fn parse(input: &str) -> Result<Vec<McpServer>> {
    let input = input.trim();
    ensure!(!input.is_empty(), "Nothing to add");
    let servers = if input.starts_with('{') {
        parse_json(input)?
    } else if is_url(input) {
        let url = input.to_string();
        vec![new_server(
            name_from_url(&url),
            McpTransport::Http {
                url,
                headers: BTreeMap::new(),
            },
        )?]
    } else {
        let words =
            split_words(input, cfg!(windows)).context("The command has an unclosed quote")?;
        vec![from_words(&words)?]
    };
    ensure!(!servers.is_empty(), "No MCP server found in that text");
    Ok(servers)
}

/// A line that adds a server to a CLI's own list is read for the server in it;
/// any other is the command that runs one.
fn from_words(words: &[String]) -> Result<McpServer> {
    let adds = words
        .windows(2)
        .take_while(|pair| pair[0] != "--")
        .position(|pair| pair[0] == "mcp" && (pair[1] == "add" || pair[1].starts_with("add-")));
    let Some(start) = adds else {
        return from_command_line(words);
    };
    let rest = &words[start + 2..];
    match words[start + 1].as_str() {
        "add" => parse_add_command(rest),
        "add-json" => parse_add_json_command(rest),
        other => bail!("`mcp {other}` is not a line that names a server"),
    }
}

/// Splits a command line as a shell does. On Windows a backslash is a path's
/// own unless it escapes a quote or continues the line.
fn split_words(line: &str, windows: bool) -> Option<Vec<String>> {
    let mut kept = String::with_capacity(line.len());
    let mut single_quoted = false;
    let mut double_quoted = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' && !single_quoted {
            match characters.peek() {
                // The line goes on in the next, which `shlex` takes for a word.
                Some('\r' | '\n') => {
                    characters.next_if_eq(&'\r');
                    characters.next_if_eq(&'\n');
                }
                Some('"') => {
                    kept.push(character);
                    kept.extend(characters.next());
                }
                _ if windows => kept.push_str(r"\\"),
                _ => {
                    kept.push(character);
                    kept.extend(characters.next());
                }
            }
            continue;
        }
        match character {
            '\'' if !double_quoted => single_quoted = !single_quoted,
            '"' if !single_quoted => double_quoted = !double_quoted,
            _ => {}
        }
        kept.push(character);
    }
    shlex::split(&kept)
}

fn is_url(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && !text.contains(char::is_whitespace)
}

/// Codex takes the name as a bare TOML key and the other CLIs build tool names
/// from it, so it is held to what all of them accept.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

fn new_server(name: String, transport: McpTransport) -> Result<McpServer> {
    ensure!(
        is_name(&name),
        "{name:?} cannot name an MCP server: use letters, digits, - and _"
    );
    ensure!(
        !RESERVED_NAMES.contains(&name.as_str()),
        "{name:?} is the name of a server Zode adds itself"
    );
    Ok(McpServer {
        name,
        enabled: true,
        disabled_agents: BTreeSet::new(),
        transport,
    })
}

fn clean_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    name.trim_matches('-').to_ascii_lowercase()
}

fn name_from_url(url: &str) -> String {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or_default();
    // `mcp.linear.app` is Linear's; the domain is the last part but one.
    let parts: Vec<&str> = host.split('.').collect();
    match parts[..] {
        [.., domain, _] if parts.iter().any(|part| part.parse::<u8>().is_err()) => {
            clean_name(domain)
        }
        _ => clean_name(host),
    }
}

fn from_command_line(words: &[String]) -> Result<McpServer> {
    let (command, args) = words.split_first().context("Nothing to add")?;
    // Kept as a server, it would change that CLI's own list at every launch.
    ensure!(
        !manages_servers(command, args),
        "That is not a line that adds a server"
    );
    // `npx -y @scope/server-github@1.2` is known by its package, not by npx.
    let named_by = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .unwrap_or(command);
    let last = named_by.rsplit(['/', '\\']).next().unwrap_or(named_by);
    let last = last.split('@').next().unwrap_or(last);
    let last = [".exe", ".js", ".py", ".ts"]
        .iter()
        .fold(last, |name, suffix| {
            name.strip_suffix(suffix).unwrap_or(name)
        });
    let name = clean_name(last);
    new_server(
        name,
        McpTransport::Stdio {
            command: command.clone(),
            args: args.to_vec(),
            env: BTreeMap::new(),
        },
    )
}

/// Whether this is an agent's CLI told to do something with its own list.
/// `claude mcp serve` is not: it makes Claude Code itself a server.
fn manages_servers(command: &str, args: &[String]) -> bool {
    const CLIS: [&str; 5] = ["claude", "codex", "copilot", "gemini", "opencode"];
    let program = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let program = program.split('.').next().unwrap_or(program);
    CLIS.iter().any(|cli| program.eq_ignore_ascii_case(cli))
        && args
            .windows(2)
            .any(|pair| pair[0] == "mcp" && pair[1] != "serve")
}

/// `--flag=value` as its two parts.
fn split_flag(word: &str) -> (&str, Option<String>) {
    match word.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
        _ => (word, None),
    }
}

fn parse_add_json_command(words: &[String]) -> Result<McpServer> {
    let mut transport = None;
    let mut given = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let (flag, inline) = split_flag(word);
        match flag {
            "-s" | "--scope" | "-t" | "--transport" => {
                let value = inline
                    .or_else(|| words.next().cloned())
                    .with_context(|| format!("{flag} needs a value"))?;
                if matches!(flag, "-t" | "--transport") {
                    transport = Some(value);
                }
            }
            _ if word.starts_with('-') => bail!("{flag} is not an option this understands"),
            _ => given.push(word),
        }
    }
    let [name, config] = given[..] else {
        bail!("`mcp add-json` takes a name and the server's JSON");
    };
    let mut config: Value =
        serde_json::from_str(config).context("The server's JSON is not valid")?;
    if let (Some(transport), Some(config)) = (transport, config.as_object_mut()) {
        config
            .entry("type")
            .or_insert_with(|| Value::String(transport));
    }
    new_server(name.clone(), transport_from_json(&config)?)
}

fn parse_add_command(words: &[String]) -> Result<McpServer> {
    let mut transport = None;
    let mut env = BTreeMap::new();
    let mut headers = BTreeMap::new();
    let mut rest = Vec::new();
    let mut url = None;
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let (flag, inline) = split_flag(word);
        let mut value = || {
            inline
                .clone()
                .or_else(|| words.next().cloned())
                .with_context(|| format!("{flag} needs a value"))
        };
        match flag {
            "--" => {
                rest.extend(words.cloned());
                break;
            }
            "-t" | "--transport" => transport = Some(value()?),
            "-s" | "--scope" => {
                value()?;
            }
            "-e" | "--env" => {
                let pair = value()?;
                let (key, value) = pair.split_once('=').context("--env takes NAME=value")?;
                env.insert(key.to_string(), value.to_string());
            }
            "-H" | "--header" => {
                let pair = value()?;
                let (key, value) = pair
                    .split_once(':')
                    .context("--header takes 'Name: value'")?;
                headers.insert(key.trim().to_string(), value.trim().to_string());
            }
            "--url" => url = Some(value()?),
            // Once the command has begun its flags are its own.
            _ if word.starts_with('-') && rest.len() < 2 => {
                bail!("{flag} is not an option this understands")
            }
            _ => rest.push(word.clone()),
        }
    }
    let mut rest = rest.into_iter();
    let name = rest.next().context("The line names no server")?;
    let named_url = url.is_some();
    let target = match url {
        Some(url) => url,
        None => rest.next().context("The line has no command or URL")?,
    };
    let more: Vec<String> = rest.collect();
    let kind = match transport.as_deref() {
        Some(kind) => kind,
        None if named_url || is_url(&target) => "http",
        None => "stdio",
    };
    let transport = match kind {
        "sse" => McpTransport::Sse {
            url: target,
            headers,
        },
        "http" | "streamable-http" => McpTransport::Http {
            url: target,
            headers,
        },
        "stdio" => {
            return new_server(
                name,
                McpTransport::Stdio {
                    command: target,
                    args: more,
                    env,
                },
            );
        }
        other => bail!("{other:?} is not an MCP transport"),
    };
    ensure!(
        more.is_empty(),
        "There is more after the URL than this understands"
    );
    if let McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } = &transport {
        ensure!(is_url(url), "{url:?} is not an http(s) URL");
    }
    new_server(name, transport)
}

fn parse_json(input: &str) -> Result<Vec<McpServer>> {
    let document: Value = serde_json::from_str(input).context("That is not valid JSON")?;
    let servers = ["mcpServers", "mcp_servers", "servers", "context_servers"]
        .iter()
        .find_map(|key| document.get(key))
        .unwrap_or(&document);
    let servers = servers
        .as_object()
        .context("Expected an object of servers by name")?;
    ensure!(
        !servers.contains_key("command") && !servers.contains_key("url"),
        "The server has no name: wrap it as {{\"mcpServers\": {{\"name\": …}}}}"
    );
    servers
        .iter()
        .map(|(name, config)| {
            let transport =
                transport_from_json(config).with_context(|| format!("Server {name:?}"))?;
            new_server(name.clone(), transport)
        })
        .collect()
}

fn transport_from_json(config: &Value) -> Result<McpTransport> {
    let text = |key: &str| config.get(key).and_then(Value::as_str).map(str::to_string);
    let map = |key: &str| -> Result<BTreeMap<String, String>> {
        let Some(value) = config.get(key).filter(|value| !value.is_null()) else {
            return Ok(BTreeMap::new());
        };
        value
            .as_object()
            .with_context(|| format!("{key:?} is not an object"))?
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::String(text) => text.clone(),
                    Value::Number(number) => number.to_string(),
                    Value::Bool(flag) => flag.to_string(),
                    _ => bail!("{name:?} in {key:?} is not text"),
                };
                Ok((name.clone(), value))
            })
            .collect()
    };
    if let Some(command) = text("command") {
        let args = match config.get("args") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(args)) => args
                .iter()
                .map(|arg| {
                    arg.as_str()
                        .map(str::to_string)
                        .context("An argument is not text")
                })
                .collect::<Result<_>>()?,
            Some(_) => bail!("\"args\" is not a list"),
        };
        return Ok(McpTransport::Stdio {
            command,
            args,
            env: map("env")?,
        });
    }
    let url = text("url")
        .or_else(|| text("serverUrl"))
        .or_else(|| text("httpUrl"))
        .context("It has neither a \"command\" nor a \"url\"")?;
    ensure!(is_url(&url), "{url:?} is not an http(s) URL");
    let headers = map("headers")?;
    Ok(match text("type").as_deref() {
        Some("sse") => McpTransport::Sse { url, headers },
        _ => McpTransport::Http { url, headers },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_path_keeps_its_backslashes() {
        let split = |line: &str, windows| split_words(line, windows).unwrap();
        assert_eq!(
            split(
                r#"C:\tools\new\server.exe "\\share\my dir" '{"a":"b\n"}' "say \"hi\"""#,
                true
            ),
            [
                r"C:\tools\new\server.exe",
                r"\\share\my dir",
                r#"{"a":"b\n"}"#,
                r#"say "hi""#
            ]
        );
        for windows in [true, false] {
            for line in ["claude mcp \\\n add x", "claude mcp \\\r\n add x"] {
                assert_eq!(split(line, windows), ["claude", "mcp", "add", "x"]);
            }
        }
        assert_eq!(split(r#""it's" C:\a"#, true), ["it's", r"C:\a"]);
        assert_eq!(split(r"it\'s 'a b'", false), ["it's", "a b"]);
        assert_eq!(split(r"a\ b", false), ["a b"]);
    }

    fn one(input: &str) -> McpServer {
        let mut servers = parse(input).unwrap();
        assert_eq!(servers.len(), 1);
        servers.remove(0)
    }

    fn stdio(command: &str, args: &[&str], env: &[(&str, &str)]) -> McpTransport {
        McpTransport::Stdio {
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: pairs(env),
        }
    }

    fn pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn a_url_is_named_after_its_domain() {
        let server = one("https://mcp.linear.app/mcp");
        assert_eq!(server.name, "linear");
        assert_eq!(one("http://localhost:3000/mcp").name, "localhost");
        assert_eq!(one("http://127.0.0.1:3000/mcp").name, "127-0-0-1");
    }

    #[test]
    fn a_command_is_named_after_the_package_it_runs() {
        let server = one("npx -y @modelcontextprotocol/server-github@1.2");
        assert_eq!(server.name, "server-github");
        assert!(
            server.transport
                == stdio(
                    "npx",
                    &["-y", "@modelcontextprotocol/server-github@1.2"],
                    &[]
                )
        );
        assert_eq!(one("/opt/tools/my-server.exe").name, "my-server");
    }

    #[test]
    fn the_add_lines_readmes_give_are_read() {
        let server = one("claude mcp add github -s user -e TOKEN=a=b -- npx -y server --flag");
        assert_eq!(server.name, "github");
        assert!(server.transport == stdio("npx", &["-y", "server", "--flag"], &[("TOKEN", "a=b")]));

        let server = one(
            "claude mcp add --transport sse asana https://mcp.asana.com/sse --header 'Authorization: Bearer x'",
        );
        assert!(
            server.transport
                == McpTransport::Sse {
                    url: "https://mcp.asana.com/sse".into(),
                    headers: pairs(&[("Authorization", "Bearer x")]),
                }
        );

        let server = one("codex mcp add figma --url https://mcp.figma.com/mcp");
        assert!(matches!(server.transport, McpTransport::Http { .. }));

        let server = one(r#"claude mcp add-json db '{"command":"db","args":["--ro"]}'"#);
        assert!(server.transport == stdio("db", &["--ro"], &[]));
    }

    #[test]
    fn a_config_block_adds_every_server_in_it() {
        let servers = parse(
            r#"{"mcpServers": {
                "a": {"command": "run", "args": ["x"], "env": {"PORT": 80}},
                "b": {"type": "http", "url": "https://b.dev/mcp", "headers": {"K": "v"}}
            }}"#,
        )
        .unwrap();
        assert_eq!(servers.len(), 2);
        assert!(servers[0].transport == stdio("run", &["x"], &[("PORT", "80")]));
        assert_eq!(servers[1].name, "b");
    }

    #[test]
    fn what_cannot_be_a_server_says_why() {
        for (input, expected) in [
            ("", "Nothing to add"),
            ("npx 'open", "unclosed quote"),
            ("{\"command\": \"x\"}", "has no name"),
            ("{\"a\": {}}", "Server \"a\""),
            ("{oops", "not valid JSON"),
            ("claude mcp add only-a-name", "no command or URL"),
            ("claude mcp add --what x y", "not an option"),
            ("claude mcp add 'a b' cmd", "cannot name"),
            ("claude mcp add zode cmd", "Zode adds itself"),
            ("claude mcp add -t http x ftp://nope", "not an http(s) URL"),
            ("{\"a.b\": {\"command\": \"x\"}}", "cannot name"),
        ] {
            let error = format!("{:#}", parse(input).expect_err(input));
            assert!(error.contains(expected), "{input}: {error}");
        }
    }

    #[test]
    fn adding_again_replaces_a_server_but_keeps_its_exceptions() {
        let mut servers = parse("claude mcp add x old").unwrap();
        servers[0].disabled_agents.insert("codex-acp".into());
        merge(&mut servers, parse("claude mcp add x new").unwrap());
        merge(&mut servers, parse("claude mcp add y other").unwrap());
        assert_eq!(servers.len(), 2);
        assert!(servers[0].transport == stdio("new", &[], &[]));
        assert!(!servers[0].serves("codex-acp"));
        assert!(servers[0].serves("claude-acp"));
        servers[0].enabled = false;
        assert!(!servers[0].serves("claude-acp"));
    }

    #[test]
    fn keys_are_neither_summarised_nor_printed() {
        let server = one("https://user:pw@x.dev/mcp?token=secret");
        assert_eq!(server.summary(), "https://x.dev/mcp");
        let server = one("claude mcp add a -e KEY=secret -- run --token secret");
        assert!(!format!("{server:?}").contains("secret"));
    }

    #[test]
    fn the_list_survives_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let servers = parse("claude mcp add a -e K=v -- run x").unwrap();
        crate::store::save(&path, &servers).unwrap();
        let loaded: Vec<McpServer> = crate::store::load(&path).unwrap();
        assert!(loaded == servers);
    }

    #[cfg(windows)]
    #[test]
    fn a_server_is_run_from_its_file_with_its_variables() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        let describe = |transport: serde_json::Value| {
            std::fs::write(&file, transport.to_string()).unwrap();
            run(&file)
        };
        let code = describe(serde_json::json!({
            "type": "stdio", "command": "cmd",
            "args": ["/C", "exit %ZODE_TEST_CODE%"], "env": {"ZODE_TEST_CODE": "7"},
        }));
        assert_eq!(code.unwrap(), 7);
        let missing = describe(serde_json::json!({"type": "stdio", "command": "no-such-program"}));
        assert!(missing.is_err());
        assert!(describe(serde_json::json!({"type": "http", "url": "https://x"})).is_err());
    }

    #[test]
    fn an_add_json_line_is_read_with_its_flags() {
        for line in [
            r#"claude mcp add-json db '{"command":"db","args":["--ro"]}' --scope user"#,
            r#"claude mcp add-json --scope=user db '{"command":"db","args":["--ro"]}'"#,
            r#"claude mcp add-json -s user -t stdio db '{"command":"db","args":["--ro"]}'"#,
            r#"claude --debug mcp add-json db '{"command":"db","args":["--ro"]}'"#,
        ] {
            let server = one(line);
            assert_eq!(server.name, "db", "{line}");
            assert!(
                server.transport == stdio("db", &["--ro"], &[]),
                "{line}: {server:?}"
            );
        }
        let server = one(r#"claude mcp add-json -t sse web '{"url":"https://x.dev"}'"#);
        assert!(matches!(server.transport, McpTransport::Sse { .. }));
    }

    #[test]
    fn a_line_that_changes_a_clis_own_list_is_never_kept_as_a_server() {
        for (line, expected) in [
            ("claude mcp add-json db", "a name and the server's JSON"),
            (
                "claude mcp add-json db {} more",
                "a name and the server's JSON",
            ),
            ("claude mcp add-json --what x db {}", "not an option"),
            ("claude mcp add-from-claude-desktop", "not a line"),
            ("claude mcp remove db", "not a line"),
            ("codex mcp login db", "not a line"),
            ("claude mcp add x https://x.dev/mcp more", "after the URL"),
            (
                "codex mcp add x --url https://x.dev/mcp more",
                "after the URL",
            ),
        ] {
            let error = format!("{:#}", parse(line).expect_err(line));
            assert!(error.contains(expected), "{line}: {error}");
        }
        // These run a server.
        assert!(one("claude mcp serve").transport == stdio("claude", &["mcp", "serve"], &[]));
        assert!(
            one("uvx mcp run server.py").transport
                == stdio("uvx", &["mcp", "run", "server.py"], &[])
        );
    }
}
