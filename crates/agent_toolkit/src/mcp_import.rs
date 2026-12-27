//! The MCP servers in the agents' own settings, to be copied from there. Those
//! files are only ever read.

use i18n::{error_text, mark, tr_message};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::{
    accounts::{self, Provider},
    mcp_servers::{McpServer, McpTransport, clean_name, is_name, new_server, transport_from_json},
};

/// One file an agent keeps servers in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub agent: &'static str,
    pub file: PathBuf,
    /// It came with the project, so somebody else may have written what is in
    /// it, or it is kept for the project only.
    pub is_projects: bool,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// An `mcpServers` object.
    Servers,
    /// Claude Code's own list for the project, within its settings.
    ClaudeProject,
    Codex,
    OpenCode,
}

/// A server found. For how to show it see [`Found::shown`].
#[derive(Clone, Debug)]
pub struct Found {
    pub source: Source,
    pub server: McpServer,
    /// What will not be the same here, in words for the user.
    pub notes: Vec<String>,
}

impl Found {
    /// What it runs or where it is. From a file that came with the project all
    /// of it: any key in there is known to whoever has the project, and hiding
    /// one could hide what the server does.
    pub fn shown(&self) -> Vec<String> {
        if self.source.is_projects && self.source.kind != Kind::ClaudeProject {
            self.server.in_full()
        } else {
            self.server.masked()
        }
    }
}

/// What the agents have, and which of it could not be read and why.
#[derive(Clone, Debug, Default)]
pub struct Discovered {
    pub found: Vec<Found>,
    pub problems: Vec<String>,
}

/// Where the agents keep their servers on this machine, and in `project`.
pub fn sources(project: Option<&Path>) -> Vec<Source> {
    let named = |variable: &str| std::env::var_os(variable).and_then(accounts::home_named);
    let home = paths::home_dir();
    let copilot = named("COPILOT_HOME").unwrap_or_else(|| home.join(".copilot"));
    let config = named("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let claude = accounts::claude_state_file(
        &Provider::Claude.default_home(),
        std::env::var_os(Provider::Claude.home_variable()).as_deref(),
    );
    sources_in(
        &claude,
        &Provider::Codex.default_home(),
        &copilot,
        &config.join("opencode"),
        project,
    )
}

fn sources_in(
    claude: &Path,
    codex: &Path,
    copilot: &Path,
    opencode: &Path,
    project: Option<&Path>,
) -> Vec<Source> {
    let source = |agent, file, is_projects, kind| Source {
        agent,
        file,
        is_projects,
        kind,
    };
    let mut sources = vec![
        source("Claude Code", claude.to_path_buf(), false, Kind::Servers),
        source("Codex", codex.join("config.toml"), false, Kind::Codex),
        source(
            "GitHub Copilot",
            copilot.join("mcp-config.json"),
            false,
            Kind::Servers,
        ),
    ];
    for name in ["opencode.json", "opencode.jsonc"] {
        sources.push(source(
            "OpenCode",
            opencode.join(name),
            false,
            Kind::OpenCode,
        ));
    }
    if let Some(project) = project {
        sources.push(source(
            "Claude Code",
            claude.to_path_buf(),
            true,
            Kind::ClaudeProject,
        ));
        sources.push(source(
            "Claude Code",
            project.join(".mcp.json"),
            true,
            Kind::Servers,
        ));
    }
    sources
}

/// Reads `sources`. A file that is not there has nothing in it; one that is
/// broken, or a server in it, is told of and does not hide the others.
pub fn discover(sources: &[Source], project: Option<&Path>) -> Discovered {
    let mut discovered = Discovered::default();
    for source in sources {
        let entries = match entries(source, project) {
            Ok(entries) => entries,
            Err(error) => {
                let problem = format!("{}: {}", source.file.display(), error_text(&error));
                // One file can be two sources.
                if !discovered.problems.contains(&problem) {
                    discovered.problems.push(problem);
                }
                continue;
            }
        };
        for (name, entry) in entries {
            match server(&name, &entry) {
                Ok((server, notes)) => discovered.found.push(Found {
                    source: source.clone(),
                    server,
                    notes,
                }),
                Err(error) => discovered.problems.push(format!(
                    "{}, server {name:?}: {error:#}",
                    source.file.display()
                )),
            }
        }
    }
    discovered
}

/// What a source has under each name, brought to the shape most agents use.
fn entries(source: &Source, project: Option<&Path>) -> Result<Vec<(String, Value)>> {
    let text = match std::fs::read_to_string(&source.file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => bail!(tr_message!("It could not be read: {error}", error)),
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let document = match source.kind {
        // A TOML error quotes the line it is on, which may be the one with the
        // key.
        Kind::Codex => {
            let document: toml_edit::DocumentMut = text
                .parse()
                .map_err(|_| anyhow!(mark("It is not valid TOML")))?;
            table_to_json(document.as_table())
        }
        Kind::Servers | Kind::ClaudeProject | Kind::OpenCode => {
            serde_json_lenient::from_str::<Value>(&text).map_err(|error| {
                anyhow!(tr_message!(
                    "It is not valid JSON, at line {line}",
                    line = error.line()
                ))
            })?
        }
    };
    let servers = match source.kind {
        Kind::Servers => document.get("mcpServers"),
        Kind::ClaudeProject => project
            .and_then(|project| document.get("projects")?.get(project.to_str()?))
            .and_then(|project| project.get("mcpServers")),
        Kind::Codex => document.get("mcp_servers"),
        Kind::OpenCode => {
            let servers = document.get("mcp");
            // Version 2 has them one level down.
            servers
                .and_then(|servers| servers.get("servers"))
                .filter(|nested| nested.get("type").is_none())
                .or(servers)
        }
    };
    let Some(servers) = servers.filter(|servers| !servers.is_null()) else {
        return Ok(Vec::new());
    };
    let servers = servers
        .as_object()
        .context(mark("Its MCP servers are not given by name"))?;
    Ok(servers
        .iter()
        .map(|(name, entry)| {
            let entry = match source.kind {
                Kind::Servers | Kind::ClaudeProject => entry.clone(),
                Kind::Codex => from_codex(entry),
                Kind::OpenCode => from_opencode(entry),
            };
            (name.clone(), entry)
        })
        .collect())
}

fn from_codex(entry: &Value) -> Value {
    let mut entry = entry.clone();
    if let Some(entry) = entry.as_object_mut()
        && let Some(headers) = entry.remove("http_headers")
    {
        entry.insert("headers".to_string(), headers);
    }
    entry
}

fn from_opencode(entry: &Value) -> Value {
    let mut entry = entry.clone();
    let Some(fields) = entry.as_object_mut() else {
        return entry;
    };
    if let Some(environment) = fields.remove("environment") {
        fields.insert("env".to_string(), environment);
    }
    if let Some(Value::Array(command)) = fields.get("command").cloned()
        && let Some((program, arguments)) = command.split_first()
    {
        fields.insert("command".to_string(), program.clone());
        fields.insert("args".to_string(), json!(arguments));
    }
    entry
}

fn table_to_json(table: &dyn toml_edit::TableLike) -> Value {
    table
        .iter()
        .map(|(key, item)| (key.to_string(), item_to_json(item)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn item_to_json(item: &toml_edit::Item) -> Value {
    if let Some(table) = item.as_table_like() {
        return table_to_json(table);
    }
    item.as_value().map_or(Value::Null, value_to_json)
}

fn value_to_json(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(text) => json!(text.value()),
        toml_edit::Value::Integer(number) => json!(number.value()),
        toml_edit::Value::Float(number) => json!(number.value()),
        toml_edit::Value::Boolean(flag) => json!(flag.value()),
        toml_edit::Value::Datetime(time) => json!(time.value().to_string()),
        toml_edit::Value::Array(values) => values.iter().map(value_to_json).collect(),
        toml_edit::Value::InlineTable(table) => table_to_json(table),
    }
}

fn server(name: &str, entry: &Value) -> Result<(McpServer, Vec<String>)> {
    let transport = transport_from_json(entry)?;
    let mut notes = Vec::new();
    let kept_name = if is_name(name) {
        name.to_string()
    } else {
        clean_name(name)
    };
    if kept_name != name {
        notes.push(format!("Will be called {kept_name}"));
    }
    if entry["enabled"] == false || entry["disabled"] == true {
        notes.push("Switched off there".to_string());
    }
    if entry.get("cwd").is_some_and(Value::is_string) {
        notes
            .push("Runs in a folder of its own there, and here in the agent's project".to_string());
    }
    let mut variables: Vec<&str> = Vec::new();
    variables.extend(entry["bearer_token_env_var"].as_str());
    if let Some(headers) = entry["env_http_headers"].as_object() {
        variables.extend(headers.values().filter_map(Value::as_str));
    }
    if !variables.is_empty() {
        notes.push(format!(
            "Takes its key from {}, which is not copied",
            variables.join(", ")
        ));
    }
    if has_placeholder(&transport) {
        notes.push(
            "Has a placeholder such as ${NAME}, which only the agent it is from may fill in"
                .to_string(),
        );
    }
    Ok((new_server(kept_name, transport)?, notes))
}

fn has_placeholder(transport: &McpTransport) -> bool {
    let is_one = |text: &String| text.contains("${") || text.contains("{env:");
    match transport {
        McpTransport::Stdio { command, args, env } => {
            is_one(command) || args.iter().any(is_one) || env.values().any(is_one)
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            is_one(url) || headers.values().any(is_one)
        }
    }
}

/// Whether the list has this very server.
pub fn is_in(server: &McpServer, servers: &[McpServer]) -> bool {
    servers
        .iter()
        .any(|known| known.transport == server.transport)
}

/// Adds `picked`, each under a name of its own: a server in the list is never
/// replaced by one from another program's settings.
pub fn add(servers: &mut Vec<McpServer>, picked: Vec<McpServer>) {
    for mut server in picked {
        if is_in(&server, servers) {
            continue;
        }
        let name = server.name.clone();
        let mut number = 2;
        while servers.iter().any(|known| known.name == server.name) {
            server.name = format!("{name}-{number}");
            number += 1;
        }
        servers.push(server);
    }
}

#[cfg(test)]
#[path = "mcp_import_tests.rs"]
mod tests;
