//! How Codex, Copilot and OpenCode take hooks for one launch, without a write
//! to their user configuration. See `agent_hooks` for what the hooks record.

use crate::agent_hooks::{
    AgentHooks, HookLaunch, HookedAgent, status_line::takes_status_line, status_line_launch::Launch,
};
use gpui::BackgroundExecutor;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

/// Where a Codex or Copilot hook appends its event's name. An environment
/// variable rather than a path in the command, so the command is the same for
/// every tab and Codex's trust hash for it can be a constant.
const EVENTS_ENV: &str = "ZODE_AGENT_HOOK_EVENTS";

/// The oldest CLIs the per-launch mechanisms below were proven on. An older
/// one may reject the flag outright and fail to start, so it goes without.
const CODEX_MIN_VERSION: (u64, u64, u64) = (0, 179, 0);
const COPILOT_MIN_VERSION: (u64, u64, u64) = (1, 0, 82);

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What each CLI answered, by its path, with when its file was written then: an
/// update writes it again. One entry for each agent CLI installed.
static VERSIONS: LazyLock<Mutex<HashMap<PathBuf, (SystemTime, (u64, u64, u64))>>> =
    LazyLock::new(Default::default);

/// Codex's hook payload names its own event. The first `"hook_event_name"`
/// is the payload's; the same text inside a string it carries has escaped
/// quotes and never matches. Stderr goes first so a missing variable fails
/// quietly too.
const CODEX_COMMAND: &str = r#"{ grep -o '"hook_event_name" *: *"[A-Za-z]*"' | head -n 1 | sed 's/.*"\([A-Za-z]*\)"$/\1/'; } 2>/dev/null >> "$ZODE_AGENT_HOOK_EVENTS" || true"#;

/// Codex runs a hook from `-c` only once its hash is trusted, and asks the
/// user to review it at startup otherwise. The trust goes in through `-c` as
/// well, keyed the way Codex keys hooks from the command line. Each hash is
/// SHA-256 over Codex's canonical JSON of the handler, as `codex app-server`'s
/// `hooks/list` reports it for [`CODEX_COMMAND`]: change the command and these
/// must be taken again from there.
const CODEX_HOOKS: [(&str, &str, &str); 6] = [
    (
        "UserPromptSubmit",
        "user_prompt_submit",
        "sha256:807efa9337b44f9356afaf9e348534c0325a4c3cb6a429168a3b6dce70dbbe0c",
    ),
    (
        "PreToolUse",
        "pre_tool_use",
        "sha256:02f52b1d0983f8d9df019b131231886a846a1113fb5716888e7a0004f7db5e55",
    ),
    (
        "PermissionRequest",
        "permission_request",
        "sha256:3370db26ff03369e08bb36d8b26e201cb3e64e9ef8039fbc69c94247a774dcfa",
    ),
    (
        "PostToolUse",
        "post_tool_use",
        "sha256:6cccc10f83999e6290d0e15ad2596f6fcf364c70ed33c9b5487820e154f61d1a",
    ),
    (
        "Stop",
        "stop",
        "sha256:fe0aba52bfdddc6f365f9a6c18e34ac0fb96d14e8ca0d99c423000cb6583e3eb",
    ),
    (
        "Interrupt",
        "interrupt",
        "sha256:c1547f6724d5f391c718aa38a34953460df03f64b05ec7af107b0031d0fcfdc5",
    ),
];

const COPILOT_EVENTS: [&str; 6] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
];

/// The hooks for a local `agent` launch, or `None` when it goes without:
/// its CLI is older than the mechanism, or preparing them failed. `status_line`
/// is what a Claude launch could be given one by.
pub(crate) async fn prepare(
    agent: HookedAgent,
    binary: &Path,
    status_line: Option<Launch>,
    executor: &BackgroundExecutor,
) -> Option<(AgentHooks, HookLaunch)> {
    let minimum = match agent {
        HookedAgent::Codex => Some(CODEX_MIN_VERSION),
        HookedAgent::Copilot => Some(COPILOT_MIN_VERSION),
        HookedAgent::Claude | HookedAgent::OpenCode => None,
    };
    if let Some(minimum) = minimum {
        match probe_version(binary, executor).await {
            Ok(version) if version >= minimum => {}
            Ok(version) => {
                log::info!("{agent:?} {version:?} predates per-launch hooks; reading the screen");
                return None;
            }
            Err(error) => {
                log::warn!("no hooks for {agent:?}: {error:#}");
                return None;
            }
        }
    }
    let status_line = match status_line {
        Some(launch) => free_status_line(launch, binary, executor).await,
        None => None,
    };
    AgentHooks::create_with_status_line(agent, status_line)
        .inspect_err(|error| log::warn!("preparing {agent:?}'s hooks failed: {error:#}"))
        .ok()
}

/// `launch` back when nobody else's status line is in the way of Zode's and its
/// CLI is new enough to report through one.
async fn free_status_line(
    launch: Launch,
    binary: &Path,
    executor: &BackgroundExecutor,
) -> Option<Launch> {
    let places = launch.places.clone();
    if executor
        .spawn(async move { places.holds_a_status_line() })
        .await
    {
        return None;
    }
    takes_status_line(probe_version(binary, executor).await).then_some(launch)
}

/// The version `binary` says it is, asked of it once for each time its file is
/// written.
async fn probe_version(
    binary: &Path,
    executor: &BackgroundExecutor,
) -> anyhow::Result<(u64, u64, u64)> {
    let written = executor
        .spawn({
            let binary = binary.to_path_buf();
            async move { std::fs::metadata(binary).and_then(|metadata| metadata.modified()) }
        })
        .await
        .ok();
    let versions = || VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(written) = written
        && let Some((then, version)) = versions().get(binary)
        && *then == written
    {
        return Ok(*version);
    }
    let version = ask_version(binary, executor).await?;
    if let Some(written) = written {
        versions().insert(binary.to_path_buf(), (written, version));
    }
    Ok(version)
}

pub(crate) async fn ask_version(
    binary: &Path,
    executor: &BackgroundExecutor,
) -> anyhow::Result<(u64, u64, u64)> {
    let mut command = util::command::new_command(binary);
    // A CLI given up on must not be left running.
    command.arg("--version").kill_on_drop(true);
    // Copilot is a Node script started through `env node`; the `node` beside
    // it (nvm, Homebrew) is the one its own shell would find.
    if let Some(dir) = binary.parent() {
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(
            std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths),
        );
        command.env("PATH", std::env::join_paths(paths)?);
    }
    let probe = async {
        let output = command.output().await?;
        anyhow::ensure!(
            output.status.success(),
            "`--version` exited with {}",
            output.status
        );
        parse_version(&String::from_utf8_lossy(&output.stdout))
            .ok_or_else(|| anyhow::anyhow!("no version in the `--version` output"))
    };
    let timeout = async {
        executor.timer(VERSION_PROBE_TIMEOUT).await;
        Err(anyhow::anyhow!("`--version` took too long"))
    };
    futures::future::select(Box::pin(probe), Box::pin(timeout))
        .await
        .factor_first()
        .0
}

/// The first `major.minor.patch` in a CLI's `--version` output.
pub(crate) fn parse_version(output: &str) -> Option<(u64, u64, u64)> {
    output
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find_map(|word| {
            let mut parts = word.split('.').map(str::parse::<u64>);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch))) => Some((major, minor, patch)),
                _ => None,
            }
        })
}

/// `-c` overrides: one hook table per event, then the trust for all of them.
/// Codex merges `-c` tables into the user's, so their own hooks and trust
/// stay as they are.
pub(crate) fn codex_launch(events: &Path) -> HookLaunch {
    let command = toml_string(CODEX_COMMAND);
    let mut args = Vec::with_capacity(CODEX_HOOKS.len() * 2 + 2);
    let mut trust = Vec::with_capacity(CODEX_HOOKS.len());
    for (event, label, hash) in CODEX_HOOKS {
        args.push("-c".to_string());
        args.push(format!(
            r#"hooks.{event}=[{{hooks=[{{type="command",command={command}}}]}}]"#
        ));
        trust.push(format!(
            r#""/<session-flags>/config.toml:{label}:0:0"={{trusted_hash="{hash}"}}"#
        ));
    }
    args.push("-c".to_string());
    args.push(format!("hooks.state={{{}}}", trust.join(",")));
    HookLaunch {
        args,
        env: vec![(
            EVENTS_ENV.to_string(),
            events.to_string_lossy().into_owned(),
        )],
    }
}

/// A TOML basic string. JSON's escapes are TOML's for text with no control
/// characters, which a constant command has none of.
fn toml_string(value: &str) -> String {
    serde_json::Value::from(value).to_string()
}

/// A plugin directory for `--plugin-dir`, holding one hook per event. Copilot's
/// payload does not name its event, so each command prints its own; it answers
/// `{}`, which decides nothing.
pub(crate) fn copilot_launch(dir: &Path, events: &Path) -> anyhow::Result<HookLaunch> {
    let plugin = dir.join("copilot-plugin");
    std::fs::create_dir(&plugin)?;
    let hooks: serde_json::Map<String, serde_json::Value> = COPILOT_EVENTS
        .iter()
        .map(|event| {
            let command = format!(
                r#"cat >/dev/null 2>&1; {{ printf '%s\n' {event}; }} 2>/dev/null >> "$ZODE_AGENT_HOOK_EVENTS"; printf '%s\n' '{{}}'"#
            );
            (
                event.to_string(),
                serde_json::json!([{ "type": "command", "bash": command, "timeoutSec": 5 }]),
            )
        })
        .collect();
    std::fs::write(
        plugin.join("hooks.json"),
        serde_json::json!({ "version": 1, "hooks": hooks }).to_string(),
    )?;
    std::fs::write(
        plugin.join("plugin.json"),
        serde_json::json!({
            "name": "zode-agent-status",
            "version": "1.0.0",
            "description": "Tells Zode when this session works, asks and finishes.",
            "hooks": "hooks.json",
        })
        .to_string(),
    )?;
    Ok(HookLaunch {
        args: vec![format!("--plugin-dir={}", plugin.to_string_lossy())],
        env: vec![(
            EVENTS_ENV.to_string(),
            events.to_string_lossy().into_owned(),
        )],
    })
}

/// A plugin directory named in `OPENCODE_CONFIG_CONTENT`, which OpenCode
/// layers over the user's own configuration; `OPENCODE_CONFIG_DIR` would
/// replace their directory instead. Content the user set already is kept,
/// with the plugin added to it.
pub(crate) fn opencode_launch(
    dir: &Path,
    events: &Path,
    existing_content: Option<&str>,
) -> anyhow::Result<HookLaunch> {
    let plugin = dir.join("opencode-plugin");
    let content = opencode_config_content(existing_content, &plugin)?;
    std::fs::create_dir(&plugin)?;
    std::fs::write(plugin.join("index.js"), opencode_plugin_source(events))?;
    Ok(HookLaunch {
        args: Vec::new(),
        env: vec![("OPENCODE_CONFIG_CONTENT".to_string(), content)],
    })
}

fn opencode_config_content(existing: Option<&str>, plugin: &Path) -> anyhow::Result<String> {
    let mut config = match existing.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => match serde_json::from_str::<serde_json::Value>(text)? {
            serde_json::Value::Object(config) => config,
            _ => anyhow::bail!("OPENCODE_CONFIG_CONTENT is not a JSON object"),
        },
        None => serde_json::Map::new(),
    };
    let key = if config.contains_key("plugins") {
        "plugins"
    } else {
        "plugin"
    };
    let entry = serde_json::Value::from(plugin.to_string_lossy().into_owned());
    match config
        .entry(key)
        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
    {
        serde_json::Value::Array(plugins) => plugins.push(entry),
        _ => anyhow::bail!("OPENCODE_CONFIG_CONTENT's {key} is not a list"),
    }
    Ok(serde_json::Value::Object(config).to_string())
}

/// OpenCode 2's server plugin: the type of each event this tab follows, and
/// nothing of its payload. A subagent's session runs and ends inside the
/// parent's turn, so only a top-level session's execution counts.
fn opencode_plugin_source(events: &Path) -> String {
    let events = serde_json::Value::from(events.to_string_lossy().into_owned());
    format!(
        r#"import {{ appendFileSync }} from "node:fs";
const EVENTS = {events};
const FOLLOWED = new Set(["session.execution.started", "session.execution.succeeded", "session.execution.failed", "session.execution.interrupted", "permission.asked", "permission.replied", "form.created", "form.replied", "form.cancelled"]);
const childSessions = new Map();
const record = (type) => {{ try {{ appendFileSync(EVENTS, type + "\n"); }} catch {{}} }};
async function isChild(ctx, sessionID) {{
  if (typeof sessionID !== "string") return false;
  if (childSessions.has(sessionID)) return childSessions.get(sessionID);
  let child = false;
  try {{ child = Boolean((await ctx.session.get({{ sessionID }}))?.parentID); }} catch {{}}
  if (childSessions.size >= 256) childSessions.delete(childSessions.keys().next().value);
  childSessions.set(sessionID, child);
  return child;
}}
export default {{
  id: "zode-agent-status",
  setup: async (ctx) => {{
    if (ctx?.ui || typeof ctx?.event?.subscribe !== "function") return async () => {{}};
    const controller = new AbortController();
    (async () => {{
      for await (const input of ctx.event.subscribe({{ signal: controller.signal }})) {{
        const type = input?.type;
        if (!FOLLOWED.has(type)) continue;
        if (type.startsWith("session.execution.") && (await isChild(ctx, input.data?.sessionID))) continue;
        record(type);
      }}
    }})().catch(() => {{}});
    return async () => controller.abort();
  }},
}};
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CLI that runs `script` when asked anything.
    #[cfg(unix)]
    fn fake_cli(directory: &Path, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let path = directory.join("claude");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_version_is_asked_once_until_the_cli_changes(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let executor = cx.executor();
        let directory = tempfile::tempdir().unwrap();
        let asked = directory.path().join("asked");
        let binary = fake_cli(
            directory.path(),
            &format!(
                "echo asked >> '{}'\necho '2.1.80 (Claude Code)'",
                asked.display()
            ),
        );
        let times = || std::fs::read_to_string(&asked).unwrap().lines().count();

        for _ in 0..2 {
            let version = probe_version(&binary, &executor).await.unwrap();
            assert_eq!(version, (2, 1, 80));
        }
        assert_eq!(times(), 1, "a second tab asked again");

        // An update writes the file again.
        std::fs::File::options()
            .write(true)
            .open(&binary)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        probe_version(&binary, &executor).await.unwrap();
        assert_eq!(times(), 2);
    }

    /// A wrapper that hangs on `--version` must not be left running.
    #[cfg(unix)]
    // Blocking is what a test making its own pipe wants.
    #[allow(clippy::disallowed_methods)]
    #[gpui::test]
    async fn a_probe_given_up_on_is_killed(cx: &mut gpui::TestAppContext) {
        use std::{io::Read as _, sync::mpsc};

        cx.executor().allow_parking();
        let executor = cx.executor();
        let directory = tempfile::tempdir().unwrap();
        let running = directory.path().join("running");
        let made = std::process::Command::new("mkfifo").arg(&running).status();
        assert!(made.unwrap().success());
        // The pipe stays open for as long as the process lives.
        let binary = fake_cli(
            directory.path(),
            &format!("exec 3> '{}'\nexec sleep 30", running.display()),
        );
        let (opened, open) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || {
            let mut pipe = std::fs::File::open(running).unwrap();
            opened.send(()).unwrap();
            pipe.read_to_end(&mut Vec::new()).unwrap();
            ended.send(()).ok();
        });
        let probe = executor.spawn({
            let executor = executor.clone();
            async move { probe_version(&binary, &executor).await }
        });
        cx.run_until_parked();
        open.recv_timeout(Duration::from_secs(10))
            .expect("the probe started");

        cx.executor().advance_clock(VERSION_PROBE_TIMEOUT);
        assert!(probe.await.is_err());
        assert!(
            end.recv_timeout(Duration::from_secs(5)).is_ok(),
            "still running after it was given up on"
        );
    }

    #[test]
    fn versions_are_read_from_each_clis_output() {
        assert_eq!(parse_version("codex-cli 0.179.0\n"), Some((0, 179, 0)));
        assert_eq!(
            parse_version("GitHub Copilot CLI 1.0.82.\nRun 'copilot update'"),
            Some((1, 0, 82))
        );
        assert_eq!(parse_version("no version here"), None);
        assert!(parse_version("codex-cli 0.178.9").unwrap() < CODEX_MIN_VERSION);
    }

    #[test]
    fn codex_gets_every_hook_and_its_trust_on_the_command_line() {
        let launch = codex_launch(Path::new("/tmp/it's events"));
        assert_eq!(launch.args.len(), CODEX_HOOKS.len() * 2 + 2);
        assert!(launch.args.iter().step_by(2).all(|flag| flag == "-c"));
        assert!(
            launch.args[1]
                .starts_with(r#"hooks.UserPromptSubmit=[{hooks=[{type="command",command="{ grep"#)
        );
        let trust = launch.args.last().unwrap();
        for (_, label, hash) in CODEX_HOOKS {
            assert!(
                trust.contains(&format!(
                    r#""/<session-flags>/config.toml:{label}:0:0"={{trusted_hash="{hash}"}}"#
                )),
                "{trust}"
            );
        }
        assert_eq!(
            launch.env,
            [(EVENTS_ENV.to_string(), "/tmp/it's events".to_string())]
        );
    }

    /// The hashes were taken from Codex for exactly this text.
    #[test]
    fn the_codex_command_is_the_one_its_hashes_were_taken_for() {
        assert_eq!(
            CODEX_COMMAND,
            r#"{ grep -o '"hook_event_name" *: *"[A-Za-z]*"' | head -n 1 | sed 's/.*"\([A-Za-z]*\)"$/\1/'; } 2>/dev/null >> "$ZODE_AGENT_HOOK_EVENTS" || true"#
        );
    }

    #[test]
    fn opencode_keeps_config_content_the_user_set() {
        let plugin = Path::new("/tmp/hooks/opencode-plugin");
        let fresh: serde_json::Value =
            serde_json::from_str(&opencode_config_content(None, plugin).unwrap()).unwrap();
        assert_eq!(
            fresh,
            serde_json::json!({ "plugin": ["/tmp/hooks/opencode-plugin"] })
        );

        let merged: serde_json::Value = serde_json::from_str(
            &opencode_config_content(Some(r#"{"model":"m","plugin":["./theirs"]}"#), plugin)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            merged,
            serde_json::json!({ "model": "m", "plugin": ["./theirs", "/tmp/hooks/opencode-plugin"] })
        );

        assert!(opencode_config_content(Some("not json"), plugin).is_err());
        assert!(opencode_config_content(Some("[]"), plugin).is_err());
        assert!(opencode_config_content(Some(r#"{"plugin":"x"}"#), plugin).is_err());
    }

    #[test]
    fn the_opencode_plugin_names_the_tab_file_and_no_payload() {
        let source = opencode_plugin_source(Path::new("/tmp/it's \"events\""));
        assert!(
            source.contains(r#"const EVENTS = "/tmp/it's \"events\"";"#),
            "{source}"
        );
        assert!(source.contains(r#"appendFileSync(EVENTS, type + "\n")"#));
        assert!(!source.contains("properties"));
    }

    /// The Copilot hook run the way Copilot runs it: the payload on stdin, the
    /// file getting the event name, Copilot getting `{}`.
    #[test]
    #[cfg(unix)]
    fn the_copilot_hook_records_its_event_and_answers_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events");
        let launch = copilot_launch(dir.path(), &events).unwrap();
        assert_eq!(
            launch.args,
            [format!(
                "--plugin-dir={}",
                dir.path().join("copilot-plugin").display()
            )]
        );
        let hooks: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("copilot-plugin/hooks.json")).unwrap(),
        )
        .unwrap();
        let command = hooks["hooks"]["PermissionRequest"][0]["bash"]
            .as_str()
            .unwrap()
            .to_string();
        let output = smol::block_on(
            smol::process::Command::new("sh")
                .arg("-c")
                .arg(format!("echo '{{\"secret\":1}}' | {{ {command}; }}"))
                .env(EVENTS_ENV, &events)
                .output(),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "{}\n");
        assert_eq!(
            std::fs::read_to_string(&events).unwrap(),
            "PermissionRequest\n"
        );
    }

    #[test]
    #[cfg(unix)]
    fn the_codex_hook_keeps_the_event_name_and_drops_the_payload() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events");
        let payload = r#"{"hook_event_name": "PermissionRequest","tool_input":{"command":"SECRET \"hook_event_name\":\"Stop\""}}"#;
        let output = smol::block_on(
            smol::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf '%s' '{payload}' | {{ {CODEX_COMMAND}; }}"))
                .env(EVENTS_ENV, &events)
                .output(),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(
            std::fs::read_to_string(&events).unwrap(),
            "PermissionRequest\n"
        );

        let unset = smol::block_on(
            smol::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf '%s' '{payload}' | {{ {CODEX_COMMAND}; }}"))
                .env_remove(EVENTS_ENV)
                .output(),
        )
        .unwrap();
        assert!(unset.status.success());
        assert!(
            unset.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&unset.stderr)
        );
    }
}
