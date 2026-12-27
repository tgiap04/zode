//! Terminal tabs, as `zode terminal` sees them. Agent tabs are not among them.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use agent_ui::cli_control as agent_tabs;
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use gpui::{App, AppContext as _, AsyncApp, Entity};
use serde_json::{Value, json};
use task::RevealStrategy;
use terminal::{ProcessInfo, TaskStatus, Terminal};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::Workspace;

use super::{Answer, line, open_workspaces, workspace_for};

const MAX_LINES: usize = 2000;
const MAX_BYTES: usize = 256 * 1024;
/// Between a paste and Enter: a program that takes both in one read treats
/// Enter as part of the paste.
const BEFORE_ENTER: Duration = Duration::from_millis(400);

/// The terminal tabs of every open project, in the panel and among the editors.
fn terminal_tabs(cx: &App) -> Vec<(Entity<TerminalView>, Entity<Workspace>)> {
    let mut seen = HashSet::default();
    let mut tabs = Vec::new();
    for (_, workspace) in open_workspaces(cx) {
        let read = workspace.read(cx);
        let in_panel = read
            .panel::<TerminalPanel>(cx)
            .into_iter()
            .flat_map(|panel| {
                panel
                    .read(cx)
                    .panes()
                    .into_iter()
                    .flat_map(|pane| pane.read(cx).items_of_type::<TerminalView>())
                    .collect::<Vec<_>>()
            });
        for view in in_panel.chain(read.items_of_type::<TerminalView>(cx)) {
            if seen.insert(view.entity_id()) {
                tabs.push((view, workspace.clone()));
            }
        }
    }
    tabs
}

/// The terminal of tab `id`, for `zode agent <action>` or `zode terminal`.
fn find(id: u64, action: &str, cx: &App) -> Result<(Entity<Terminal>, Entity<Workspace>)> {
    let found = terminal_tabs(cx)
        .into_iter()
        .find(|(view, _)| view.entity_id().as_u64() == id);
    match found {
        Some((view, workspace)) => Ok((view.read(cx).terminal().clone(), workspace)),
        None if agent_tabs::is_agent_tab(id, cx) => {
            bail!("Tab {id} is an agent's; use `zode agent {action} {id}`")
        }
        None => bail!("There is no terminal with id {id}"),
    }
}

pub(super) fn list(cx: &App) -> Answer {
    let mut json = Vec::new();
    let mut text = Vec::new();
    for (view, workspace) in terminal_tabs(cx) {
        let id = view.entity_id().as_u64();
        let view = view.read(cx);
        let terminal = view.terminal().read(cx);
        let title = view
            .custom_title()
            .map_or_else(|| terminal.title(false), str::to_string);
        let directory = terminal.working_directory();
        let project = workspace
            .read(cx)
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        text.push(line(&[
            &id.to_string(),
            &title,
            &directory
                .as_deref()
                .unwrap_or(Path::new(""))
                .to_string_lossy(),
        ]));
        json.push(json!({
            "id": id,
            "title": title,
            "directory": directory,
            "project": project,
        }));
    }
    Answer::new(Value::Array(json), text.join("\n"))
}

pub(super) async fn open(directory: PathBuf, cx: &mut AsyncApp) -> Result<Answer> {
    let room = cx.update(|cx| agent_tabs::RoomForTab::take(cx))?;
    let (window, workspace) = workspace_for(&directory, cx).await?;
    // `WindowHandle::update` would lease the root `MultiWorkspace`, which
    // opening a terminal reads.
    let opening = cx.update_window(window.into(), |_, window, cx| {
        match workspace.read(cx).panel::<TerminalPanel>(cx) {
            Some(panel) => panel.update(cx, |panel, cx| {
                panel.add_terminal_shell(Some(directory), RevealStrategy::NoFocus, window, cx)
            }),
            None => workspace.update(cx, |workspace, cx| {
                TerminalPanel::add_center_terminal(workspace, window, cx, |project, cx| {
                    project.create_terminal_shell(Some(directory), cx)
                })
            }),
        }
    })?;
    let terminal = opening.await?;
    let id = cx.update(|cx| {
        let (view, _) = terminal_tabs(cx)
            .into_iter()
            .find(|(view, _)| view.read(cx).terminal().entity_id() == terminal.entity_id())?;
        room.give_to(&view, cx);
        Some(view.entity_id().as_u64())
    });
    let id = id.context("The terminal was opened, but its tab is gone")?;
    Ok(Answer::new(json!({ "id": id }), id.to_string()))
}

pub(super) fn read(id: u64, lines: Option<usize>, cx: &App) -> Result<Answer> {
    let (terminal, _) = find(id, "read", cx)?;
    Ok(read_terminal(id, &terminal, lines, cx))
}

pub(super) fn read_terminal(
    id: u64,
    terminal: &Entity<Terminal>,
    lines: Option<usize>,
    cx: &App,
) -> Answer {
    let (text, truncated) = excerpt(&terminal.read(cx).get_content(), lines);
    Answer {
        note: truncated.then(|| "Earlier lines are left out".to_string()),
        ..Answer::new(
            json!({ "id": id, "text": text, "truncated": truncated }),
            text,
        )
    }
}

/// The end of `text` as `read` hands it over, and whether any was left out.
pub(super) fn excerpt(text: &str, lines: Option<usize>) -> (String, bool) {
    let text: String = text
        .chars()
        .filter(|&character| character == '\n' || character == '\t' || !character.is_control())
        .collect();
    let text = text.trim_end();
    let mut start = match lines.unwrap_or(MAX_LINES).min(MAX_LINES) {
        0 => text.len(),
        wanted => text
            .rmatch_indices('\n')
            .nth(wanted - 1)
            .map_or(0, |(at, _)| at + 1),
    };
    if text.len() - start > MAX_BYTES {
        start = text.len() - MAX_BYTES;
        while !text.is_char_boundary(start) {
            start += 1;
        }
    }
    (text.get(start..).unwrap_or_default().to_string(), start > 0)
}

fn stem(program: &str) -> Option<&str> {
    Path::new(program).file_stem()?.to_str()
}

fn agent_named(program: &str) -> Option<&'static str> {
    let stem = stem(program)?;
    project::known_agents()
        .find(|agent| agent.binary.eq_ignore_ascii_case(stem))
        .map(|agent| agent.binary)
}

/// What the program `runner` runs, when all it does is run another: any of its
/// `words` can be that one.
fn run_by<'a, T: AsRef<str>>(runner: &str, words: &'a [T]) -> impl Iterator<Item = &'a str> {
    const RUNNERS: [&str; 7] = ["doas", "env", "nice", "nohup", "sudo", "time", "timeout"];
    let runs = stem(runner).is_some_and(|runner| RUNNERS.contains(&runner));
    words
        .iter()
        .skip(1)
        .map(AsRef::as_ref)
        .filter(move |_| runs)
}

/// The agent whose package is called `package`, such as `gemini-cli@latest`.
fn agent_of_package(package: &str) -> Option<&'static str> {
    let package = package.split('@').next()?;
    project::known_agents()
        .find(|agent| {
            package
                .strip_prefix(agent.binary)
                .is_some_and(|rest| ["", "-cli", "-code", "-ai", "-coding-agent"].contains(&rest))
        })
        .map(|agent| agent.binary)
}

/// The agent that `script` belongs to, by its own name or by the folder it was
/// installed to: many are a `dist/index.js` in one.
fn agent_of_script(script: &str) -> Option<&'static str> {
    agent_named(script).or_else(|| {
        let folders: Vec<&str> = script.split(['/', '\\']).collect();
        let installed = folders
            .iter()
            .rposition(|folder| ["node_modules", "share", "Cellar"].contains(folder))?;
        // The maker's name comes first in some.
        folders
            .get(installed + 1..)?
            .iter()
            .take(2)
            .find_map(|folder| agent_of_package(folder))
    })
}

/// The agent CLI that `name` and `argv`, a terminal's foreground process, are.
fn agent_cli(name: &str, argv: &[String]) -> Option<&'static str> {
    // npm puts all of what it was asked for in the first.
    let words: Vec<&str> = match argv {
        [line] => line.split_whitespace().collect(),
        words => words.iter().map(String::as_str).collect(),
    };
    let program = words.first().copied();
    agent_named(name)
        .or_else(|| agent_named(program?))
        .or_else(|| run_by(program?, &words).find_map(agent_named))
        .or_else(|| {
            // One installed as a script runs under its interpreter, and one that
            // is not installed under what fetches it.
            const INTERPRETERS: [&str; 5] = ["bun", "deno", "node", "python", "python3"];
            const FETCHERS: [&str; 2] = ["npx", "bunx"];
            const PACKAGE_MANAGERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];
            let package_in = |mut words: std::slice::Iter<&str>| {
                let package = words.find(|word| !word.starts_with('-'))?;
                agent_of_package(package.rsplit_once('/').map_or(package, |(_, name)| name))
            };
            let mut words = words.iter();
            let mut program = stem(words.next()?)?;
            if INTERPRETERS.contains(&program) {
                let mut after = words.clone();
                let script = after.find(|word| !word.starts_with('-'))?;
                if let Some(agent) = agent_of_script(script) {
                    return Some(agent);
                }
                if !PACKAGE_MANAGERS.contains(&program) {
                    program = stem(script)?;
                    words = after;
                }
            }
            if FETCHERS.contains(&program) {
                return package_in(words);
            }
            if PACKAGE_MANAGERS.contains(&program)
                && words.any(|word| ["exec", "x", "dlx"].contains(word))
            {
                return package_in(words);
            }
            None
        })
}

/// What shows another terminal in this one, which Zode cannot look into:
/// multiplexers, remote shells, and containers and virtual machines.
const GO_BETWEENS: &str = "abduco byobu dtach expect screen script tmate tmux zellij \
    autossh dbclient et mosh mosh-client rlogin slogin ssh sshpass telnet \
    chroot colima container devcontainer distrobox docker docker-compose finch incus kubectl \
    lima limactl lxc machinectl multipass nerdctl nsenter oc orb podman prlctl systemd-nspawn \
    toolbox vagrant virsh wsl";

/// Which of [`GO_BETWEENS`] a terminal's foreground process is.
fn go_between(process: &ProcessInfo) -> Option<&'static str> {
    let known = |program: &str| {
        // tmux calls itself `tmux: client`.
        let program = stem(program)?.split(':').next()?;
        GO_BETWEENS
            .split_whitespace()
            .find(|known| *known == program)
    };
    let program = process.argv.first().map(String::as_str);
    known(&process.name)
        .or_else(|| known(program?))
        .or_else(|| run_by(program?, &process.argv).find_map(known))
}

/// Why Enter is not pressed in terminal `id`, where `process` runs in front, if
/// it is not: an agent that nobody saw there could be asking something.
fn why_not_enter(id: u64, process: Option<&ProcessInfo>, is_local: bool) -> Option<String> {
    let reason = if !is_local {
        format!("Terminal {id} belongs to a project on another machine")
    } else if let Some(process) = process {
        let program = go_between(process)?;
        format!("{program} is running in terminal {id}")
    } else {
        format!("Zode cannot tell what runs in terminal {id}")
    };
    Some(format!(
        "{reason}, so an agent could be asking something there that Enter would answer. Send the \
         text without --enter, then press Enter yourself"
    ))
}

/// A terminal and what runs in it as of now.
struct Typable {
    id: u64,
    terminal: Entity<Terminal>,
    is_local: bool,
    process: Option<ProcessInfo>,
}

impl Typable {
    async fn find(id: u64, cx: &mut AsyncApp) -> Result<Self> {
        let (terminal, workspace) = cx.update(|cx| find(id, "send", cx))?;
        let (is_local, pid) = cx.update(|cx| {
            let is_local = workspace.read(cx).project().read(cx).is_local();
            (is_local, terminal.read(cx).pid())
        });
        // On Windows that is the shell, whatever runs in front of it.
        let process = match pid.filter(|_| !cfg!(windows)) {
            Some(pid) => {
                cx.background_spawn(async move { terminal::running_process(pid.as_u32()) })
                    .await
            }
            None => None,
        };
        Ok(Self {
            id,
            terminal,
            is_local,
            process,
        })
    }

    /// Refuses a terminal where what is typed could answer an agent, or reaches
    /// nothing.
    fn check(&self, enter: bool, cx: &App) -> Result<()> {
        let Self { id, terminal, .. } = self;
        let terminal = terminal.read(cx);
        ensure!(
            terminal
                .task()
                .is_none_or(|task| task.status == TaskStatus::Running),
            "The task in terminal {id} has ended"
        );
        let last_seen = terminal.foreground_process();
        if let Some(agent) = [&self.process, &last_seen]
            .into_iter()
            .flatten()
            .find_map(|process| agent_cli(&process.name, &process.argv))
        {
            bail!(
                "{agent} is running in terminal {id}, and Zode does not type into an agent \
                 outside its tab, so that nothing answers what it asks. Start it in an agent tab, \
                 then use `zode agent send`"
            );
        }
        ensure!(
            !agent_tabs::screen_asks_something(&terminal.visible_content()),
            "Terminal {id} is asking something; answer it yourself first"
        );
        if enter && let Some(why) = why_not_enter(*id, self.process.as_ref(), self.is_local) {
            bail!(why);
        }
        Ok(())
    }
}

pub(super) async fn send(id: u64, text: String, enter: bool, cx: &mut AsyncApp) -> Result<Answer> {
    ensure!(
        !text.contains(|character: char| {
            character.is_control() && !matches!(character, '\t' | '\n' | '\r')
        }),
        "The text has a control character in it, which would press a key; only text is typed"
    );
    let typed_something = !text.is_empty();
    let typable = Typable::find(id, cx).await?;
    cx.update(|cx| {
        typable.check(enter, cx)?;
        typable.terminal.update(cx, |terminal, _| {
            ensure!(
                !text.contains('\t') || terminal.takes_bracketed_paste(),
                "The program in terminal {id} would take the tab in the text as the Tab key, on \
                 which a shell expands the line and can run a command in it; use spaces"
            );
            if text.contains(['\n', '\r']) {
                ensure!(
                    enter || terminal.takes_bracketed_paste(),
                    "The program in terminal {id} takes each line as it is typed, so more than \
                     one line would run; add --enter if that is what you want"
                );
            }
            if text.contains(['\n', '\r', '\t']) {
                terminal.paste(&text);
            } else if typed_something {
                terminal.input(text.into_bytes());
            }
            anyhow::Ok(())
        })
    })?;
    if enter {
        if typed_something {
            cx.background_executor().timer(BEFORE_ENTER).await;
        }
        // What came up meanwhile would take Enter as its answer.
        let pressed = async {
            let typable = Typable::find(id, cx).await?;
            cx.update(|cx| {
                typable.check(true, cx)?;
                typable
                    .terminal
                    .update(cx, |terminal, _| terminal.input(b"\r".as_slice()));
                anyhow::Ok(())
            })
        };
        pressed
            .await
            .context("The text is typed, but Enter was not pressed")?;
    }
    Ok(Answer::new(json!({ "id": id, "submitted": enter }), ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_read_is_the_end_of_plain_text() {
        assert_eq!(excerpt("a\nb\nc\n\n  \n", None), ("a\nb\nc".into(), false));
        assert_eq!(excerpt("a\nb\nc\n", Some(2)), ("b\nc".into(), true));
        assert_eq!(excerpt("a\nb", Some(9)), ("a\nb".into(), false));
        assert_eq!(excerpt("a\nb", Some(0)), (String::new(), true));
        assert_eq!(excerpt("", None), (String::new(), false));
        assert_eq!(
            excerpt("a\x1bb\rc\x07\td", None),
            ("abc\td".into(), false),
            "no control characters but the newline and the tab"
        );
    }

    #[test]
    fn what_is_read_has_a_limit() {
        let many: String = (0..2500).map(|number| format!("{number}\n")).collect();
        for asked in [None, Some(5000)] {
            let (text, truncated) = excerpt(&many, asked);
            assert!(truncated);
            assert_eq!(text.lines().count(), 2000);
            assert!(text.starts_with("500\n") && text.ends_with("2499"));
        }

        let exactly: String = (0..2000).map(|_| "x\n").collect();
        assert!(!excerpt(&exactly, None).1);

        let wide = format!("first\n{}", "é".repeat(200_000));
        let (text, truncated) = excerpt(&wide, None);
        assert!(truncated);
        assert!(text.len() <= 256 * 1024 && text.len() > 256 * 1024 - 4);
        assert!(text.chars().all(|character| character == 'é'));
    }

    #[test]
    fn an_agent_cli_in_a_terminal_is_known() {
        let found = |name: &str, argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|argument| argument.to_string()).collect();
            agent_cli(name, &argv)
        };
        assert_eq!(found("claude", &["claude"]), Some("claude"));
        assert_eq!(found("2.1.3", &["claude", "--resume"]), Some("claude"));
        assert_eq!(found("claude.exe", &[]), Some("claude"));
        assert_eq!(found("codex", &["/opt/bin/codex"]), Some("codex"));
        assert_eq!(
            found("node", &["node", "/usr/local/bin/codex"]),
            Some("codex")
        );
        assert_eq!(
            found("node", &["/usr/bin/node", "--no-warnings", "/bin/gemini"]),
            Some("gemini")
        );
        for (script, agent) in [
            (
                "/usr/local/lib/node_modules/@google/gemini-cli/dist/index.js",
                "gemini",
            ),
            (
                "/home/me/.claude/local/node_modules/@anthropic-ai/claude-code/cli.js",
                "claude",
            ),
            (
                "/home/me/.local/share/cursor-agent/versions/2026.1/index.js",
                "cursor-agent",
            ),
            ("/x/node_modules/@qwen-code/qwen-code/dist/cli.js", "qwen"),
            ("/x/node_modules/@sourcegraph/amp/dist/main.js", "amp"),
        ] {
            let argv = ["node", "--no-warnings=DEP0040", script];
            assert_eq!(found("node", &argv), Some(agent), "{script}");
        }
        assert_eq!(
            found("node", &["npm exec @google/gemini-cli@latest"]),
            Some("gemini"),
            "as npx names itself"
        );
        assert_eq!(
            found("node", &["node", "/usr/bin/npx", "-y", "@openai/codex"]),
            Some("codex")
        );
        assert_eq!(found("bun", &["bun", "x", "opencode-ai"]), Some("opencode"));
        assert_eq!(
            found("sudo", &["sudo", "-u", "me", "claude"]),
            Some("claude")
        );
        assert_eq!(
            found("timeout", &["timeout", "60", "/opt/bin/codex"]),
            Some("codex")
        );
        assert_eq!(found("sudo", &["sudo", "make", "install"]), None);
        assert_eq!(found("node", &["node", "/home/me/codex/server.js"]), None);
        assert_eq!(
            found("node", &["node", "/x/node_modules/vite/bin/vite.js"]),
            None
        );
        assert_eq!(found("npm", &["npm", "run", "dev"]), None);
        assert_eq!(found("zsh", &["-zsh"]), None);
        assert_eq!(found("vim", &["vim", "claude"]), None);
        assert_eq!(found("node", &["node", "server.js"]), None);
        assert_eq!(found("cargo", &["cargo", "run"]), None);
    }

    #[test]
    fn enter_is_kept_from_what_an_agent_may_be_behind() {
        let refused = |argv: &[&str], is_local| {
            let process = ProcessInfo {
                name: argv[0].to_string(),
                cwd: PathBuf::new(),
                argv: argv.iter().map(|argument| argument.to_string()).collect(),
            };
            why_not_enter(7, Some(&process), is_local)
        };
        for argv in [
            &["tmux", "attach"][..],
            &["/opt/homebrew/bin/tmux"],
            &["tmux: client"],
            &["screen", "-r"],
            &["zellij"],
            &["ssh", "host"],
            &["mosh-client"],
            &["docker", "exec", "-it", "box", "sh"],
            &["podman", "run", "x"],
            &["kubectl", "exec", "-it", "pod", "--", "sh"],
            &["sudo", "-E", "docker", "run", "x"],
            &["env", "TERM=xterm", "ssh", "host"],
        ] {
            let why = refused(argv, true).unwrap_or_else(|| panic!("{argv:?}"));
            assert!(why.contains("terminal 7"), "{why}");
        }
        for argv in [
            &["-zsh"][..],
            &["bash"],
            &["vim", "ssh"],
            &["cargo", "test"],
            &["sudo", "make", "install"],
        ] {
            assert_eq!(refused(argv, true), None, "{argv:?}");
        }
        assert!(
            refused(&["-zsh"], false)
                .unwrap()
                .contains("another machine")
        );
        assert!(
            why_not_enter(7, None, true)
                .unwrap()
                .contains("cannot tell what runs")
        );
    }
}
