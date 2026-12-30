//! One list of MCP servers for every agent.
//!
//! The list is handed to an agent when it starts, never written into the
//! agent's own config, so removing a server here removes it everywhere.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use i18n::{mark, tr_message};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The names of the servers Zode itself attaches, which a user's may not take.
pub const RESERVED_NAMES: [&str; 3] = ["zode", "zode_agents", "zode_devices"];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Agents this server is kept from, by id. The exceptions rather than the
    /// members, so an agent added later gets the list like the others.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_agents: BTreeSet<String>,
    /// The user signed in to it. The tokens are in the system's credential
    /// store, and agents reach the server through [`SignedInServer`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_in: bool,
    pub transport: McpTransport,
    /// Zode made the name up from the command or the address, so the name
    /// alone does not say which server of a list this is. Set on what
    /// [`parse`] gives and read by [`merge`] only: a list never keeps it.
    #[serde(skip)]
    pub name_is_derived: bool,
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

    /// The address, for a server that can be signed in to: one that is spoken
    /// to over HTTP and is not given a key of the user's.
    pub fn sign_in_address(&self) -> Option<&str> {
        match &self.transport {
            McpTransport::Http { url, headers }
                if !headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case("authorization")) =>
            {
                Some(url)
            }
            _ => None,
        }
    }

    /// How the forwarder is told about it, when the user has signed in.
    pub fn behind_sign_in(&self) -> Option<SignedInServer> {
        let url = self.sign_in_address().filter(|_| self.signed_in)?;
        let McpTransport::Http { headers, .. } = &self.transport else {
            return None;
        };
        Some(SignedInServer::new(url, headers, false))
    }

    /// How the forwarder is told about a server whose headers the agent is not
    /// to hold. Nobody has to be signed in to it.
    pub fn behind_headers(&self) -> Option<SignedInServer> {
        let McpTransport::Http { url, headers } = &self.transport else {
            return None;
        };
        (!headers.is_empty()).then(|| SignedInServer::new(url, headers, true))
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

    /// `text`, which the server or its program gave, without the values it was
    /// given to keep to itself.
    pub fn without_keys(&self, text: &str) -> String {
        let mut keys: Vec<&str> = Vec::new();
        let values = match &self.transport {
            McpTransport::Stdio { args, env, .. } => {
                let mut hidden = Vec::new();
                for (arg, masked) in args.iter().zip(masked_args(args, &mut hidden)) {
                    if *arg != masked {
                        keys.push(arg);
                    }
                }
                // The password of a sign-in in an address too.
                keys.extend(hidden.iter().flat_map(|key| key.split(':')));
                keys.extend(hidden);
                env
            }
            McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
                keys.push(url);
                keys.extend(url.split(['?', '&', '=', '@', '#']).skip(1));
                headers
            }
        };
        for value in values.values() {
            keys.push(value);
            keys.extend(value.split_whitespace());
        }
        keys.retain(|key| key.trim().len() >= SHORTEST_KEY);
        // A key that is part of another would leave the rest of that one.
        keys.sort_by_key(|key| std::cmp::Reverse(key.len()));
        keys.iter()
            .fold(text.to_string(), |text, key| text.replace(key.trim(), MASK))
    }

    /// All of it but the values of keys, a line for the command or address and
    /// one for each variable or header.
    pub fn masked(&self) -> Vec<String> {
        self.lines(true)
    }

    /// The same with nothing left out.
    pub fn in_full(&self) -> Vec<String> {
        self.lines(false)
    }

    fn lines(&self, masks_keys: bool) -> Vec<String> {
        let mut lines = Vec::new();
        match &self.transport {
            McpTransport::Stdio { command, args, env } => {
                let args = if masks_keys {
                    masked_args(args, &mut Vec::new())
                } else {
                    args.clone()
                };
                let words: Vec<String> = std::iter::once(command)
                    .chain(&args)
                    .map(|word| as_word(word))
                    .collect();
                lines.push(words.join(" "));
                lines.extend(env.iter().map(|(name, value)| {
                    let value = if !masks_keys {
                        value.clone()
                    } else if names_a_key(name) {
                        masked_key(value, &mut Vec::new())
                    } else {
                        masked_arg(value, &mut Vec::new())
                    };
                    format!("{name}={}", as_word(&value))
                }));
            }
            McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
                lines.push(if masks_keys {
                    masked_url(url, &mut Vec::new())
                } else {
                    url.clone()
                });
                lines.extend(headers.iter().map(|(name, value)| {
                    format!("{name}: {}", if masks_keys { MASK } else { value })
                }));
            }
        }
        lines.iter().map(|line| with_unseen_shown(line)).collect()
    }
}

/// `text` as one word of a line.
fn as_word(text: &str) -> String {
    if text.is_empty() || text.contains(char::is_whitespace) {
        format!("{text:?}")
    } else {
        text.to_string()
    }
}

/// `line` with each character that draws nothing, or reorders those around it,
/// written as its number.
fn with_unseen_shown(line: &str) -> String {
    let mut shown = String::with_capacity(line.len());
    for character in line.chars() {
        let is_odd_space = character.is_whitespace() && character != ' ';
        if character.is_control() || is_odd_space || is_unseen(character) {
            shown.extend(character.escape_unicode());
        } else {
            shown.push(character);
        }
    }
    shown
}

/// Unicode's default-ignorable code points, with the annotation separators.
fn is_unseen(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

const MASK: &str = "••••";
/// A shorter value is more likely `true` or a port than a key, and hiding it
/// would garble the text around it.
const SHORTEST_KEY: usize = 6;

fn names_a_key(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    // `GIT_ASKPASS` and its like name a program that is run.
    !name.contains("askpass")
        && ["key", "token", "secret", "pass", "auth", "credential"]
            .iter()
            .any(|word| name.contains(word))
}

/// Hides `value`, but only when it can be nothing but a key: what a shell would
/// take for more than one plain word may be a command.
fn mask<'a>(value: &'a str, hidden: &mut Vec<&'a str>) -> &'a str {
    let is_more = |character: char| {
        character.is_whitespace()
            || character.is_control()
            || matches!(
                character,
                '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '\\' | '"' | '\''
            )
    };
    if value.is_empty() || value.contains(is_more) {
        return value;
    }
    hidden.push(value);
    MASK
}

/// `value`, which is named like a key, with the key hidden and what goes before
/// one in a header left.
fn masked_key<'a>(value: &'a str, hidden: &mut Vec<&'a str>) -> String {
    let start = value.len() - value.trim_start().len();
    let start = match value[start..].split_once(' ') {
        Some((scheme, _))
            if ["bearer", "basic", "token"]
                .iter()
                .any(|known| scheme.eq_ignore_ascii_case(known)) =>
        {
            start + scheme.len() + 1
        }
        _ => start,
    };
    let (before, key) = value.split_at(start);
    format!("{before}{}", mask(key, hidden))
}

/// Arguments with what looks like a key left out: the value of an option or a
/// variable named like one, a header, and the parts of an address that hold
/// them. What was left out goes to `hidden`.
fn masked_args<'a>(args: &'a [String], hidden: &mut Vec<&'a str>) -> Vec<String> {
    let mut is_value_of_key = false;
    args.iter()
        .map(|arg| {
            if std::mem::take(&mut is_value_of_key) && !arg.starts_with('-') {
                return masked_key(arg, hidden);
            }
            is_value_of_key = arg.starts_with('-') && !arg.contains('=') && names_a_key(arg);
            masked_arg(arg, hidden)
        })
        .collect()
}

fn masked_arg<'a>(arg: &'a str, hidden: &mut Vec<&'a str>) -> String {
    if let Some((name, value)) = arg.split_once(':')
        && !value.starts_with("//")
        && !name.contains(char::is_whitespace)
        && names_a_key(name)
        && value.trim_start().len() < value.len()
    {
        return format!("{name}:{}", masked_key(value, hidden));
    }
    arg.split_inclusive(char::is_whitespace)
        .map(|part| {
            let word = part.trim_end();
            format!("{}{}", masked_word(word, hidden), &part[word.len()..])
        })
        .collect()
}

fn masked_word<'a>(word: &'a str, hidden: &mut Vec<&'a str>) -> String {
    if word.contains("://") {
        return masked_url(word, hidden);
    }
    // The first that ends such a name: a key can hold either character itself.
    let named = word
        .match_indices(['=', ':'])
        .find(|(at, _)| names_a_key(&word[..*at]));
    match named {
        Some((at, separator)) => {
            let (name, value) = word.split_at(at + separator.len());
            format!("{name}{}", mask(value, hidden))
        }
        None => word.to_string(),
    }
}

/// `url` without a sign-in, the values of its query and its fragment. Taken
/// apart as text: a parser would also change what it is given, and drop some.
fn masked_url<'a>(url: &'a str, hidden: &mut Vec<&'a str>) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (host, rest) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (rest, fragment) = rest.split_at(rest.find('#').unwrap_or(rest.len()));
    let (path, query) = rest.split_at(rest.find('?').unwrap_or(rest.len()));

    let mut shown = format!("{scheme}://");
    match host.rsplit_once('@') {
        Some((sign_in, host)) => {
            shown.push_str(mask(sign_in, hidden));
            shown.push('@');
            shown.push_str(host);
        }
        None => shown.push_str(host),
    }
    shown.push_str(path);
    for pair in query.split_inclusive('&') {
        let (pair, end) = pair.split_at(pair.len() - usize::from(pair.ends_with('&')));
        match pair.split_once('=') {
            Some((name, value)) => {
                shown.push_str(name);
                shown.push('=');
                shown.push_str(mask(value, hidden));
            }
            None => shown.push_str(pair),
        }
        shown.push_str(end);
    }
    if let Some(fragment) = fragment.strip_prefix('#') {
        shown.push('#');
        shown.push_str(mask(fragment, hidden));
    }
    shown
}

pub fn file() -> PathBuf {
    paths::config_dir().join("agent_mcp_servers.json")
}

/// Holds a file for each sign-in that is locked while its tokens change, and one
/// that tells of the last sign-in or sign-out. No tokens are in them.
pub fn sign_in_locks() -> PathBuf {
    paths::data_dir().join("agent_mcp_sign_ins")
}

/// A server that `zode --run-mcp` speaks to for an agent, adding what the agent
/// is not shown: the token of a sign-in, or the user's headers.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "signed_in")]
pub struct SignedInServer {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// What this Zode was started with as `--user-data-dir`, where the locks
    /// are.
    #[serde(default)]
    pub user_data_dir: Option<PathBuf>,
    /// The server is forwarded to for its headers alone, which then all go as
    /// they are.
    #[serde(default)]
    pub without_sign_in: bool,
}

impl SignedInServer {
    fn new(url: &str, headers: &BTreeMap<String, String>, without_sign_in: bool) -> Self {
        // The one way to tell from outside that a directory was given.
        let data_dir = paths::data_dir();
        let is_custom = *paths::config_dir() == data_dir.join("config");
        Self {
            url: url.to_string(),
            headers: headers.clone(),
            user_data_dir: is_custom.then(|| data_dir.clone()),
            without_sign_in,
        }
    }
}

/// What became of a described server.
pub enum Started {
    /// It ran and gave this exit code.
    Ended(i32),
    /// It is for the caller to forward to.
    Forward(SignedInServer),
}

/// Runs the server described in `file` with this process's own standard
/// streams until it has ended, unless it is one to be forwarded to.
#[allow(clippy::disallowed_methods, reason = "runs in a process of its own")]
pub fn run(file: &Path) -> Result<Started> {
    let described: Value = serde_json::from_slice(&std::fs::read(file)?)
        .with_context(|| tr_message!("{file} describes no server", file = file.display()))?;
    if described["type"] == "signed_in" {
        return Ok(Started::Forward(serde_json::from_value(described)?));
    }
    let transport: McpTransport = serde_json::from_value(described)
        .with_context(|| tr_message!("{file} describes no server", file = file.display()))?;
    let McpTransport::Stdio { command, args, env } = transport else {
        anyhow::bail!(mark("a remote server is not run"));
    };
    // Found the way a shell would: on Windows `npx` is `npx.cmd`.
    let program = which::which(&command).unwrap_or_else(|_| command.into());
    let mut server = util::command::new_std_command(&program);
    server.args(args).envs(env);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        Err(server.exec())
            .with_context(|| tr_message!("starting {program}", program = program.display()))
    }
    #[cfg(not(unix))]
    {
        let status = server
            .status()
            .with_context(|| tr_message!("starting {program}", program = program.display()))?;
        Ok(Started::Ended(status.code().unwrap_or(1)))
    }
}

/// Adds `added`, replacing a server of the same name but keeping which agents
/// it was switched off for, and the sign-in when the address is the same. A
/// name that [`parse`] made up replaces only the very same server: any other
/// one stays, and the new one is numbered.
pub fn merge(servers: &mut Vec<McpServer>, added: Vec<McpServer>) {
    for mut server in added {
        if std::mem::take(&mut server.name_is_derived) {
            let known = servers.iter().find(|known| {
                is_numbered_from(&known.name, &server.name)
                    && is_same_server(&known.transport, &server.transport)
            });
            server.name = match known {
                Some(known) => known.name.clone(),
                None => free_name(servers, &server.name),
            };
        }
        match servers.iter_mut().find(|known| known.name == server.name) {
            Some(known) => {
                server.disabled_agents = std::mem::take(&mut known.disabled_agents);
                server.signed_in = known.signed_in
                    && server.sign_in_address().is_some()
                    && server.sign_in_address() == known.sign_in_address();
                *known = server;
            }
            None => servers.push(server),
        }
    }
}

/// Whether both run the same command with the same arguments, or are at the
/// same address.
fn is_same_server(one: &McpTransport, other: &McpTransport) -> bool {
    use McpTransport::{Http, Sse, Stdio};
    match (one, other) {
        (
            Stdio { command, args, .. },
            Stdio {
                command: other_command,
                args: other_args,
                ..
            },
        ) => command == other_command && args == other_args,
        (
            Http { url, .. } | Sse { url, .. },
            Http { url: other_url, .. } | Sse { url: other_url, .. },
        ) => url == other_url,
        _ => false,
    }
}

/// `name`, or the first of `name-2`, `name-3` and so on that no server has.
pub(crate) fn free_name(servers: &[McpServer], name: &str) -> String {
    let mut candidate = name.to_string();
    let mut number = 2;
    while servers.iter().any(|known| known.name == candidate) {
        candidate = numbered_name(name, number);
        number += 1;
    }
    candidate
}

fn numbered_name(name: &str, number: usize) -> String {
    let suffix = format!("-{number}");
    let kept: String = name.chars().take(LONGEST_NAME - suffix.len()).collect();
    format!("{kept}{suffix}")
}

/// Whether [`free_name`] can have given `name` for `base`.
fn is_numbered_from(name: &str, base: &str) -> bool {
    name == base
        || name
            .rsplit_once('-')
            .and_then(|(_, number)| number.parse().ok())
            .is_some_and(|number| name == numbered_name(base, number))
}

/// Reads what people have at hand: a URL, a command line, an `mcpServers`
/// block, or the `claude mcp add` / `codex mcp add` line a README gives.
pub fn parse(input: &str) -> Result<Vec<McpServer>> {
    let input = input.trim();
    ensure!(!input.is_empty(), mark("Nothing to add"));
    let servers = if input.starts_with('{') {
        parse_json(input)?
    } else if is_url(input) {
        let url = input.to_string();
        vec![new_server_with_derived_name(
            name_from_url(&url),
            McpTransport::Http {
                url,
                headers: BTreeMap::new(),
            },
        )?]
    } else {
        let words =
            split_words(input, cfg!(windows)).context(mark("The command has an unclosed quote"))?;
        vec![from_words(&words)?]
    };
    ensure!(
        !servers.is_empty(),
        mark("No MCP server found in that text")
    );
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
        other => bail!(tr_message!(
            "`mcp {other}` is not a line that names a server",
            other
        )),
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

const LONGEST_NAME: usize = 64;

/// Codex takes the name as a bare TOML key and the other CLIs build tool names
/// from it, so it is held to what all of them accept.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= LONGEST_NAME
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

pub(crate) fn new_server(name: String, transport: McpTransport) -> Result<McpServer> {
    ensure!(
        is_name(&name),
        tr_message!(
            "{name} cannot name an MCP server: use letters, digits, - and _",
            name = format_args!("{:?}", name)
        )
    );
    ensure!(
        !RESERVED_NAMES.contains(&name.as_str()),
        tr_message!(
            "{name} is the name of a server Zode adds itself",
            name = format_args!("{:?}", name)
        )
    );
    Ok(McpServer {
        name,
        enabled: true,
        disabled_agents: BTreeSet::new(),
        signed_in: false,
        transport,
        name_is_derived: false,
    })
}

fn new_server_with_derived_name(name: String, transport: McpTransport) -> Result<McpServer> {
    let mut server = new_server(name, transport)?;
    server.name_is_derived = true;
    Ok(server)
}

pub(crate) fn clean_name(raw: &str) -> String {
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
    let (command, args) = words.split_first().context(mark("Nothing to add"))?;
    // Kept as a server, it would change that CLI's own list at every launch.
    ensure!(
        !manages_servers(command, args),
        mark("That is not a line that adds a server")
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
    new_server_with_derived_name(
        clean_name(last),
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
                    .with_context(|| tr_message!("{flag} needs a value", flag))?;
                if matches!(flag, "-t" | "--transport") {
                    transport = Some(value);
                }
            }
            _ if word.starts_with('-') => bail!(tr_message!(
                "{flag} is not an option this understands",
                flag
            )),
            _ => given.push(word),
        }
    }
    let [name, config] = given[..] else {
        bail!(mark("`mcp add-json` takes a name and the server's JSON"));
    };
    let mut config: Value =
        serde_json::from_str(config).context(mark("The server's JSON is not valid"))?;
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
                .with_context(|| tr_message!("{flag} needs a value", flag))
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
                let (key, value) = pair
                    .split_once('=')
                    .context(mark("--env takes NAME=value"))?;
                env.insert(key.to_string(), value.to_string());
            }
            "-H" | "--header" => {
                let pair = value()?;
                let (key, value) = pair
                    .split_once(':')
                    .context(mark("--header takes 'Name: value'"))?;
                headers.insert(key.trim().to_string(), value.trim().to_string());
            }
            "--url" => url = Some(value()?),
            // Once the command has begun its flags are its own.
            _ if word.starts_with('-') && rest.len() < 2 => {
                bail!(tr_message!(
                    "{flag} is not an option this understands",
                    flag
                ))
            }
            _ => rest.push(word.clone()),
        }
    }
    let mut rest = rest.into_iter();
    let name = rest.next().context(mark("The line names no server"))?;
    let named_url = url.is_some();
    let target = match url {
        Some(url) => url,
        None => rest
            .next()
            .context(mark("The line has no command or URL"))?,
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
        other => bail!(tr_message!(
            "{other} is not an MCP transport",
            other = format_args!("{:?}", other)
        )),
    };
    ensure!(
        more.is_empty(),
        mark("There is more after the URL than this understands")
    );
    if let McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } = &transport {
        ensure!(is_url(url), mark("The address is not an http(s) URL"));
    }
    new_server(name, transport)
}

fn parse_json(input: &str) -> Result<Vec<McpServer>> {
    let document: Value = serde_json::from_str(input).context(mark("That is not valid JSON"))?;
    let servers = ["mcpServers", "mcp_servers", "servers", "context_servers"]
        .iter()
        .find_map(|key| document.get(key))
        .unwrap_or(&document);
    let servers = servers
        .as_object()
        .context(mark("Expected an object of servers by name"))?;
    ensure!(
        !servers.contains_key("command") && !servers.contains_key("url"),
        mark("The server has no name: wrap it as {\"mcpServers\": {\"name\": …}}")
    );
    servers
        .iter()
        .map(|(name, config)| {
            let transport = transport_from_json(config)
                .with_context(|| tr_message!("Server {name}", name = format_args!("{:?}", name)))?;
            new_server(name.clone(), transport)
        })
        .collect()
}

pub(crate) fn transport_from_json(config: &Value) -> Result<McpTransport> {
    let text = |key: &str| config.get(key).and_then(Value::as_str).map(str::to_string);
    let map = |key: &str| -> Result<BTreeMap<String, String>> {
        let Some(value) = config.get(key).filter(|value| !value.is_null()) else {
            return Ok(BTreeMap::new());
        };
        value
            .as_object()
            .with_context(|| {
                tr_message!("{key} is not an object", key = format_args!("{:?}", key))
            })?
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::String(text) => text.clone(),
                    Value::Number(number) => number.to_string(),
                    Value::Bool(flag) => flag.to_string(),
                    _ => bail!(tr_message!(
                        "{name} in {key} is not text",
                        name = format_args!("{:?}", name),
                        key = format_args!("{:?}", key)
                    )),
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
                        .context(mark("An argument is not text"))
                })
                .collect::<Result<_>>()?,
            Some(_) => bail!(mark("\"args\" is not a list")),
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
        .context(mark("It has neither a \"command\" nor a \"url\""))?;
    ensure!(is_url(&url), mark("The address is not an http(s) URL"));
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
    fn a_sign_in_stays_with_its_address() {
        let mut servers = parse("https://mcp.linear.app/mcp").unwrap();
        servers[0].signed_in = true;
        merge(&mut servers, parse("https://mcp.linear.app/mcp").unwrap());
        assert!(servers[0].signed_in);
        add_line(
            &mut servers,
            "claude mcp add -t http linear https://mcp.linear.app/v2",
        );
        assert_eq!(names(&servers), ["linear"]);
        assert!(!servers[0].signed_in, "nobody signed in there");
    }

    fn add_line(servers: &mut Vec<McpServer>, line: &str) {
        merge(servers, parse(line).unwrap());
    }

    fn names(servers: &[McpServer]) -> Vec<&str> {
        servers.iter().map(|server| server.name.as_str()).collect()
    }

    #[test]
    fn two_commands_with_one_derived_name_both_stay() {
        let mut servers = parse("docker run -i --rm mcp/github").unwrap();
        servers[0].disabled_agents.insert("codex-acp".into());
        let McpTransport::Stdio { env, .. } = &mut servers[0].transport else {
            panic!("a command line");
        };
        env.insert("GITHUB_TOKEN".into(), "made-up".into());
        add_line(&mut servers, "docker run -i --rm mcp/postgres");

        assert_eq!(names(&servers), ["run", "run-2"]);
        assert!(
            servers[0].transport
                == stdio(
                    "docker",
                    &["run", "-i", "--rm", "mcp/github"],
                    &[("GITHUB_TOKEN", "made-up")]
                )
        );
        assert!(!servers[0].serves("codex-acp"));
        assert!(
            servers[1].serves("codex-acp"),
            "not the first one's exception"
        );
        assert!(
            servers[1].transport == stdio("docker", &["run", "-i", "--rm", "mcp/postgres"], &[])
        );
    }

    #[test]
    fn two_addresses_with_one_derived_name_both_stay() {
        let mut servers = parse("https://a.workers.dev/mcp").unwrap();
        servers[0].signed_in = true;
        add_line(&mut servers, "https://b.workers.dev/mcp");

        assert_eq!(names(&servers), ["workers", "workers-2"]);
        assert_eq!(
            servers[0].sign_in_address(),
            Some("https://a.workers.dev/mcp")
        );
        assert!(servers[0].signed_in);
        assert!(!servers[1].signed_in);
    }

    #[test]
    fn the_same_line_again_updates_its_server_in_place() {
        let mut servers = parse("docker run -i --rm mcp/github").unwrap();
        add_line(&mut servers, "docker run -i --rm mcp/postgres");
        assert_eq!(names(&servers), ["run", "run-2"]);
        servers[1].disabled_agents.insert("codex-acp".into());
        add_line(&mut servers, "docker run -i --rm mcp/postgres");
        assert_eq!(names(&servers), ["run", "run-2"]);
        assert!(!servers[1].serves("codex-acp"));

        // With the plain name free again, it is still the one already there.
        servers.remove(0);
        add_line(&mut servers, "docker run -i --rm mcp/postgres");
        assert_eq!(names(&servers), ["run-2"]);
        assert!(!servers[0].serves("codex-acp"));
    }

    #[test]
    fn a_derived_name_takes_the_next_that_is_free() {
        let mut servers = parse("docker run -i --rm mcp/github").unwrap();
        add_line(&mut servers, "claude mcp add run-2 other");
        add_line(&mut servers, "docker run -i --rm mcp/postgres");
        assert_eq!(names(&servers), ["run", "run-2", "run-3"]);
        assert!(servers[1].transport == stdio("other", &[], &[]));
    }

    #[test]
    fn a_numbered_name_is_no_longer_than_a_name_may_be() {
        let long = "a".repeat(64);
        let mut servers = parse(&format!("run {long}")).unwrap();
        add_line(&mut servers, &format!("walk {long}"));
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].name, format!("{}-2", "a".repeat(62)));
        add_line(&mut servers, &format!("walk {long}"));
        assert_eq!(servers.len(), 2);
    }

    #[test]
    fn a_name_its_author_gave_replaces_the_server_that_has_it() {
        for line in [
            "claude mcp add run other",
            "codex mcp add run other",
            r#"{"mcpServers": {"run": {"command": "other"}}}"#,
            r#"claude mcp add-json run '{"command":"other"}'"#,
        ] {
            let mut servers = parse("docker run -i --rm mcp/github").unwrap();
            add_line(&mut servers, line);
            assert_eq!(names(&servers), ["run"], "{line}");
            assert!(servers[0].transport == stdio("other", &[], &[]), "{line}");
        }
    }

    #[test]
    fn a_list_from_before_sign_ins_is_read_and_written_as_it_was() {
        let old = r#"[{"name":"a","enabled":true,"transport":{"type":"http","url":"https://a.dev","headers":{}}}]"#;
        let servers: Vec<McpServer> = serde_json::from_str(old).unwrap();
        assert!(!servers[0].signed_in);
        assert_eq!(serde_json::to_string(&servers).unwrap(), old);
    }

    #[test]
    fn an_address_that_is_none_is_not_repeated() {
        for input in [
            r#"{"a": {"url": "ftp://x.dev/?key=secret"}}"#,
            "claude mcp add -t http x ftp://x.dev/?key=secret",
        ] {
            let error = format!("{:#}", parse(input).unwrap_err());
            assert!(error.contains("not an http(s) URL"), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn a_server_with_headers_is_described_to_be_forwarded_with_no_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        let servers = parse(
            r#"{"web": {"url": "https://x.dev/mcp", "headers": {
                "Authorization": "Bearer s3cret", "X-Key": "k3y"}}}"#,
        )
        .unwrap();
        let described = servers[0].behind_headers().expect("it has headers");
        std::fs::write(&file, serde_json::to_string(&described).unwrap()).unwrap();
        let Started::Forward(read) = run(&file).unwrap() else {
            panic!("it is not a program");
        };
        assert!(read.without_sign_in);
        assert_eq!(read.url, "https://x.dev/mcp");
        assert_eq!(
            read.headers,
            BTreeMap::from([
                ("Authorization".to_string(), "Bearer s3cret".to_string()),
                ("X-Key".to_string(), "k3y".to_string()),
            ])
        );

        // Nothing to carry: the agent is given the address itself.
        assert!(one("https://x.dev/mcp").behind_headers().is_none());
        assert!(one("npx x").behind_headers().is_none());
    }

    #[test]
    fn a_description_from_before_the_flag_still_uses_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        std::fs::write(
            &file,
            r#"{"type":"signed_in","url":"https://x.dev/mcp","headers":{"X-Key":"k3y"}}"#,
        )
        .unwrap();
        let Started::Forward(read) = run(&file).unwrap() else {
            panic!("it is not a program");
        };
        assert!(!read.without_sign_in);

        let mut server = one("https://x.dev/mcp");
        server.signed_in = true;
        assert!(!server.behind_sign_in().unwrap().without_sign_in);
    }

    #[test]
    fn a_signed_in_server_is_described_for_the_forwarder_and_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        let mut server = one("https://mcp.linear.app/mcp");
        assert!(server.behind_sign_in().is_none());
        server.signed_in = true;
        let described = server.behind_sign_in().unwrap();
        std::fs::write(&file, serde_json::to_string(&described).unwrap()).unwrap();
        let Started::Forward(read) = run(&file).unwrap() else {
            panic!("it is not a program");
        };
        assert!(read == described);
        assert_eq!(read.url, "https://mcp.linear.app/mcp");

        // Only what can be forwarded.
        let mut old = one("claude mcp add -t sse x https://x.dev/sse");
        old.signed_in = true;
        assert!(old.behind_sign_in().is_none());
        std::fs::write(&file, r#"{"type":"http","url":"https://x"}"#).unwrap();
        assert!(run(&file).is_err());
    }

    #[test]
    fn keys_are_neither_summarised_nor_printed() {
        let server = one("https://user:pw@x.dev/mcp?token=secret");
        assert_eq!(server.summary(), "https://x.dev/mcp");
        let server = one("claude mcp add a -e KEY=secret -- run --token secret");
        assert!(!format!("{server:?}").contains("secret"));
    }

    #[test]
    fn a_whole_command_is_shown_but_for_its_keys() {
        for (line, expected) in [
            (
                "claude mcp add a -e KEY=secret -e PORT=80 -- npx -y pkg --dir '/my files' \
                 --api-key secret --token=secret --verbose",
                &[
                    "npx -y pkg --dir \"/my files\" --api-key •••• --token=•••• --verbose",
                    "KEY=••••",
                    "PORT=80",
                ][..],
            ),
            (
                "claude mcp add a -- mcp-remote 'https://me:secret@x.dev/mcp?k=secret' \
                 --header 'Authorization: Bearer secret' DB_PASSWORD=secret",
                &[
                    "mcp-remote https://••••@x.dev/mcp?k=•••• --header \"Authorization: Bearer ••••\" DB_PASSWORD=••••",
                ],
            ),
            (
                "claude mcp add -t http a https://x.dev/mcp?key=secret -H 'X-Key: secret'",
                &["https://x.dev/mcp?key=••••", "X-Key: ••••"],
            ),
        ] {
            assert_eq!(one(line).masked(), expected);
        }
    }

    #[test]
    fn what_a_server_says_loses_the_keys_it_was_given() {
        for (line, said, expected) in [
            (
                "claude mcp add a -e KEY=s3cret-one -e PORT=80 -- run --token s3cret-two",
                "80: s3cret-one and s3cret-two are bad",
                "80: •••• and •••• are bad",
            ),
            (
                "claude mcp add -t http a https://x.dev/mcp?k=s3cret-one -H 'X-Key: Bearer s3cret-two'",
                "no s3cret-one nor s3cret-two at x.dev",
                "no •••• nor •••• at x.dev",
            ),
            (
                "claude mcp add a -- run --header 'Authorization: Bearer s3cret-one' \
                 -c 'curl https://me:s3cret-two@x.dev'",
                "s3cret-one, me:s3cret-two",
                "••••, ••••",
            ),
        ] {
            assert_eq!(one(line).without_keys(said), expected);
        }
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
        assert!(matches!(code.unwrap(), Started::Ended(7)));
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
