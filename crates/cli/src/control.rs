//! `zode <area> <action>`: asks the running app to do something and prints what
//! it answers. It never starts the app.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use cli::{
    CliRequest, CliResponse, ControlCommand, ControlRequest, IpcHandshake, ipc::IpcOneShotServer,
};
use util::paths::SanitizedPath;

use crate::{Detect, InstalledApp as _};

/// How long the app may say nothing. While it works on something long it says
/// that it still is, so this is not a limit on the work.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

const AREAS: [&str; 4] = ["worktree", "terminal", "agent", "automation"];

#[derive(Parser, Debug)]
#[command(
    name = "zode",
    disable_version_flag = true,
    after_help = "These control the Zode that is running and never start one. They do nothing \
                  until `\"cli\": { \"allow_control\": true }` is in your settings.\n\n\
                  A file or folder with one of these names still opens as `zode ./name`."
)]
struct ControlArgs {
    #[command(subcommand)]
    area: Area,
    /// Print the answer as JSON
    #[arg(long, global = true)]
    json: bool,
    /// The user data directory of the Zode to ask; not on macOS or Windows
    #[arg(long, global = true, value_name = "DIR")]
    user_data_dir: Option<String>,
    /// Custom path to Zode.app or the zode binary
    #[arg(long = "zode", global = true, value_name = "PATH")]
    zed: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum Area {
    /// Git worktrees of the projects open in Zode
    #[command(subcommand)]
    Worktree(Worktree),
    /// Terminal tabs
    #[command(subcommand)]
    Terminal(Terminal),
    /// Agent tabs
    #[command(subcommand)]
    Agent(Agent),
    /// Automations
    #[command(subcommand)]
    Automation(Automation),
}

#[derive(Subcommand, Debug)]
enum Worktree {
    /// List the worktrees of a repository
    List {
        /// A folder in the repository; the current one by default
        #[arg(long, value_name = "PATH")]
        repo: Option<String>,
    },
    /// Make a worktree on a new branch
    Create {
        branch: String,
        /// The branch, tag or commit to start from; HEAD by default
        #[arg(long, value_name = "REF")]
        base: Option<String>,
        /// A folder in the repository; the current one by default
        #[arg(long, value_name = "PATH")]
        repo: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum Terminal {
    /// List the terminals
    List,
    /// Open a terminal in the terminal panel
    Open {
        /// Where its shell starts; the current folder by default
        #[arg(long, value_name = "PATH")]
        cwd: Option<String>,
    },
    /// Print what a terminal shows and has scrolled by
    Read {
        id: u64,
        /// Only the last N lines
        #[arg(long, value_name = "N")]
        lines: Option<usize>,
    },
    /// Type text in a terminal. Put `--` before text that starts with a dash
    Send {
        id: u64,
        text: String,
        /// Press Enter after it
        #[arg(long)]
        enter: bool,
    },
}

#[derive(Subcommand, Debug)]
enum Agent {
    /// List the agent tabs
    List,
    /// Open a new agent tab
    Start {
        /// Its name, such as `claude` or `codex`
        agent: String,
        /// Where it works; the current folder by default
        #[arg(long, value_name = "PATH")]
        cwd: Option<String>,
        /// What it is to do as soon as it runs
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
    },
    /// Put text at an agent's input, for you to send. Put `--` before text that
    /// starts with a dash
    Send { id: u64, text: String },
    /// Print what an agent's tab shows
    Read {
        id: u64,
        /// Only the last N lines
        #[arg(long, value_name = "N")]
        lines: Option<usize>,
    },
}

#[derive(Subcommand, Debug)]
enum Automation {
    /// List the automations
    List,
    /// Run one now
    Run { id: String },
}

/// Arguments that ask the app something rather than name what to open.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Invocation {
    /// The WSL distribution the Windows shim of `zode` passes ahead of what was
    /// typed.
    pub(crate) wsl: Option<String>,
    pub(crate) arguments: Vec<OsString>,
}

pub(crate) fn is_area(word: &str) -> bool {
    AREAS.contains(&word)
}

/// Whether the arguments, without the program's name, are a subcommand. Only
/// the first word counts, so that opening anything reads as it always has.
pub(crate) fn invocation(arguments: &[OsString]) -> Option<Invocation> {
    let mut wsl = None;
    let mut rest = arguments;
    if let Some(first) = rest.first().and_then(|first| first.to_str()) {
        if first == "--wsl" {
            wsl = Some(rest.get(1)?.to_str()?.to_string());
            rest = rest.get(2..)?;
        } else if let Some(value) = first.strip_prefix("--wsl=") {
            wsl = Some(value.to_string());
            rest = rest.get(1..)?;
        }
    }
    let first = rest.first()?.to_str()?;
    is_area(first).then(|| Invocation {
        wsl,
        arguments: rest.to_vec(),
    })
}

/// The request to send. `resolve` makes a path that was given, or the current
/// folder when none was, one the app can find.
fn command(
    area: Area,
    resolve: &dyn Fn(Option<String>) -> Result<String>,
) -> Result<ControlCommand> {
    Ok(match area {
        Area::Worktree(Worktree::List { repo }) => ControlCommand::WorktreeList {
            repository: resolve(repo)?,
        },
        Area::Worktree(Worktree::Create { branch, base, repo }) => ControlCommand::WorktreeCreate {
            repository: resolve(repo)?,
            branch,
            base,
        },
        Area::Terminal(Terminal::List) => ControlCommand::TerminalList,
        Area::Terminal(Terminal::Open { cwd }) => ControlCommand::TerminalOpen {
            directory: resolve(cwd)?,
        },
        Area::Terminal(Terminal::Read { id, lines }) => ControlCommand::TerminalRead { id, lines },
        Area::Terminal(Terminal::Send { id, text, enter }) => {
            ControlCommand::TerminalSend { id, text, enter }
        }
        Area::Agent(Agent::List) => ControlCommand::AgentList,
        Area::Agent(Agent::Start { agent, cwd, prompt }) => ControlCommand::AgentStart {
            agent,
            directory: resolve(cwd)?,
            prompt,
        },
        Area::Agent(Agent::Send { id, text }) => ControlCommand::AgentSend { id, text },
        Area::Agent(Agent::Read { id, lines }) => ControlCommand::AgentRead { id, lines },
        Area::Automation(Automation::List) => ControlCommand::AutomationList,
        Area::Automation(Automation::Run { id }) => ControlCommand::AutomationRun { id },
    })
}

/// A path the app can find: absolute, and with links followed where it is on
/// this machine. One that is not may be on a remote project's.
fn absolute_path(given: Option<String>) -> Result<String> {
    let current = || std::env::current_dir().context("finding the current folder");
    let path = match given {
        Some(given) if given.is_empty() => bail!("a path cannot be empty"),
        Some(given) => PathBuf::from(given),
        None => current()?,
    };
    let path = match path.canonicalize() {
        Ok(found) => SanitizedPath::new(&found).as_path().to_path_buf(),
        // `has_root`, for the POSIX path of a remote project given on Windows.
        Err(_) if path.has_root() => path,
        Err(_) => {
            let current = current()?.canonicalize()?;
            SanitizedPath::new(&current).as_path().join(path)
        }
    };
    path.into_os_string()
        .into_string()
        .map_err(|path| anyhow::anyhow!("{path:?} is not valid Unicode"))
}

/// Prints what the app answers until it says how the command ended.
fn converse(
    responses: &Receiver<CliResponse>,
    within: Duration,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> Result<i32> {
    loop {
        let response = match responses.recv_timeout(within) {
            Ok(response) => response,
            Err(RecvTimeoutError::Timeout) => {
                bail!("Zode did not answer within {} seconds", within.as_secs())
            }
            Err(RecvTimeoutError::Disconnected) => bail!(
                "Zode closed the connection without answering. It may be older than this \
                 `zode` command; update it"
            ),
        };
        match response {
            CliResponse::Ping => {}
            CliResponse::Stdout { message } => print_line(output, &message)?,
            CliResponse::Stderr { message } => print_line(errors, &message)?,
            CliResponse::Exit { status } => return Ok(status),
            CliResponse::PromptOpenBehavior => bail!("Zode asked what this command cannot answer"),
        }
    }
}

/// A reader that stops early, such as `head`, is no failure.
fn print_line(to: &mut dyn Write, line: &str) -> Result<()> {
    match writeln!(to, "{line}").and_then(|()| to.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error.into()),
        _ => Ok(()),
    }
}

/// Whether `process_list`, a command line on each line, has the app at
/// `executable` running as itself: it is also run as a helper, and some of those
/// outlive it.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn runs_the_app(process_list: &str, executable: &str) -> bool {
    const HELPERS: [&str; 6] = [
        "--agent-host",
        "--askpass",
        "--dump-all-actions",
        "--nc",
        "--printenv",
        "--run-mcp",
    ];
    process_list.lines().any(|line| {
        let Some(arguments) = line.trim().strip_prefix(executable) else {
            return false;
        };
        if !arguments.is_empty() && !arguments.starts_with(' ') {
            return false;
        }
        let first = arguments.split_whitespace().next();
        !first.is_some_and(|first| HELPERS.contains(&first))
    })
}

/// Refuses to ask the Zode of a user data directory where it cannot be told from
/// another: macOS hands a link to whichever one of the app is running, and on
/// Windows the pipe it listens at is named after its release channel alone.
fn check_can_be_named(user_data_dir: Option<&str>, system: Option<&str>) -> Result<()> {
    if let (Some(_), Some(system)) = (user_data_dir, system) {
        bail!(
            "--user-data-dir cannot be used here on {system}, where the command could reach a Zode \
             with another one; leave it out to ask the Zode that is running"
        );
    }
    Ok(())
}

/// The system this runs on, if a command there cannot be sent to the Zode of one
/// user data directory.
fn system_that_cannot_name_a_zode() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("macOS")
    } else if cfg!(target_os = "windows") {
        Some("Windows")
    } else {
        None
    }
}

pub(crate) fn run(invocation: Invocation) -> Result<()> {
    let program = OsString::from("zode");
    let parsed = ControlArgs::parse_from(std::iter::once(program).chain(invocation.arguments));
    check_can_be_named(
        parsed.user_data_dir.as_deref(),
        system_that_cannot_name_a_zode(),
    )?;
    if let Some(directory) = &parsed.user_data_dir {
        paths::set_custom_data_dir(directory);
    }
    let wsl = invocation.wsl;
    let resolve = |given: Option<String>| match &wsl {
        Some(wsl) => crate::parse_path_in_wsl(given.as_deref().unwrap_or("."), wsl),
        None => absolute_path(given),
    };
    let request = ControlRequest {
        json: parsed.json,
        command: command(parsed.area, &resolve)?,
    };
    let request = CliRequest::Control {
        request: serde_json::to_string(&request).context("writing the request")?,
    };

    let zed = crate::app_path(parsed.zed);
    let app = Detect::detect(zed.as_deref()).context("Bundle detection")?;
    let (server, server_name) =
        IpcOneShotServer::<IpcHandshake>::new().context("Handshake before asking Zode")?;
    app.send_to_running(
        format!("zode-cli://{server_name}"),
        parsed.user_data_dir.as_deref(),
    )?;

    let (sender, responses) = mpsc::channel();
    thread::Builder::new()
        .name("CliControl".to_string())
        .spawn(move || {
            let conversation = || -> Result<()> {
                let (_, handshake) = server.accept().context("Handshake with Zode")?;
                handshake.requests.send(request)?;
                while let Ok(response) = handshake.responses.recv() {
                    if sender.send(response).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            // Ending without an exit status is told of by `converse`.
            if let Err(error) = conversation() {
                eprintln!("{error:#}");
            }
        })
        .context("starting the thread that waits for Zode")?;

    let status = converse(
        &responses,
        ANSWER_WITHIN,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )?;
    std::process::exit(status);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &[&str]) -> Vec<OsString> {
        line.iter().map(OsString::from).collect()
    }

    fn parsed(line: &[&str]) -> ControlCommand {
        let line = std::iter::once("zode").chain(line.iter().copied());
        let arguments = ControlArgs::try_parse_from(line).expect("parses");
        let resolve = |given: Option<String>| Ok(given.unwrap_or_else(|| "/here".to_string()));
        command(arguments.area, &resolve).expect("a command")
    }

    #[test]
    fn only_the_first_word_makes_a_subcommand() {
        for area in AREAS {
            let found = invocation(&words(&[area, "list"])).expect(area);
            assert_eq!(found.wsl, None);
            assert_eq!(found.arguments, words(&[area, "list"]));
        }
        for opened in [
            &["./agent"][..],
            &["agent/"],
            &["-n", "agent"],
            &["--add", "terminal"],
            &["--wait", "automation"],
            &["src", "worktree"],
            &["--user-data-dir", "/data", "agent"],
            &["--diff", "agent", "terminal"],
            &["--", "agent"],
            &["-"],
            &["Agent"],
            &[],
        ] {
            assert_eq!(invocation(&words(opened)), None, "{opened:?}");
        }
    }

    #[test]
    fn a_data_directory_names_no_running_app_on_macos_and_windows() {
        let checked = check_can_be_named(Some("/data"), system_that_cannot_name_a_zode());
        assert_eq!(
            checked.is_err(),
            cfg!(any(target_os = "macos", target_os = "windows")),
            "{checked:?}"
        );
        for system in ["macOS", "Windows"] {
            let error =
                check_can_be_named(Some("/data"), Some(system)).expect_err("it could be any");
            assert!(error.to_string().contains("--user-data-dir"), "{error}");
            assert!(error.to_string().contains(system), "{error}");
            assert!(check_can_be_named(None, Some(system)).is_ok());
        }
        assert!(check_can_be_named(Some("/data"), None).is_ok());
    }

    #[test]
    fn what_the_wsl_shim_adds_is_skipped() {
        for line in [
            &["--wsl", "me@Ubuntu", "agent", "list"][..],
            &["--wsl=me@Ubuntu", "agent", "list"],
        ] {
            let found = invocation(&words(line)).expect("a subcommand");
            assert_eq!(found.wsl.as_deref(), Some("me@Ubuntu"));
            assert_eq!(found.arguments, words(&["agent", "list"]));
        }
        assert_eq!(invocation(&words(&["--wsl", "Ubuntu", "file"])), None);
        assert_eq!(invocation(&words(&["--wsl", "agent"])), None);
    }

    #[test]
    fn every_subcommand_becomes_its_request() {
        use ControlCommand as C;
        let here = || "/here".to_string();
        let cases: Vec<(&[&str], ControlCommand)> = vec![
            (
                &["worktree", "list"],
                C::WorktreeList { repository: here() },
            ),
            (
                &[
                    "worktree",
                    "create",
                    "feature/a",
                    "--base",
                    "main",
                    "--repo",
                    "/r",
                ],
                C::WorktreeCreate {
                    repository: "/r".into(),
                    branch: "feature/a".into(),
                    base: Some("main".into()),
                },
            ),
            (&["terminal", "list"], C::TerminalList),
            (&["terminal", "open"], C::TerminalOpen { directory: here() }),
            (
                &["terminal", "read", "7", "--lines", "20"],
                C::TerminalRead {
                    id: 7,
                    lines: Some(20),
                },
            ),
            (
                &["terminal", "send", "7", "ls", "--enter"],
                C::TerminalSend {
                    id: 7,
                    text: "ls".into(),
                    enter: true,
                },
            ),
            (
                &["terminal", "send", "7", "--", "-la"],
                C::TerminalSend {
                    id: 7,
                    text: "-la".into(),
                    enter: false,
                },
            ),
            (&["agent", "list"], C::AgentList),
            (
                &[
                    "agent", "start", "claude", "--cwd", "/w", "--prompt", "fix it",
                ],
                C::AgentStart {
                    agent: "claude".into(),
                    directory: "/w".into(),
                    prompt: Some("fix it".into()),
                },
            ),
            (
                &["agent", "send", "9", "hello"],
                C::AgentSend {
                    id: 9,
                    text: "hello".into(),
                },
            ),
            (&["agent", "read", "9"], C::AgentRead { id: 9, lines: None }),
            (&["automation", "list"], C::AutomationList),
            (
                &["automation", "run", "abc"],
                C::AutomationRun { id: "abc".into() },
            ),
        ];
        for (line, expected) in cases {
            assert_eq!(parsed(line), expected, "{line:?}");
        }
    }

    #[test]
    fn every_subcommand_takes_json_and_the_app_to_ask() {
        let line = [
            "zode",
            "agent",
            "list",
            "--json",
            "--zode",
            "/Applications/Zode.app",
            "--user-data-dir",
            "/data",
        ];
        let arguments = ControlArgs::try_parse_from(line).expect("parses");
        assert!(arguments.json);
        assert_eq!(arguments.zed, Some(PathBuf::from("/Applications/Zode.app")));
        assert_eq!(arguments.user_data_dir.as_deref(), Some("/data"));
    }

    #[test]
    fn what_is_missing_or_not_a_number_is_refused() {
        for line in [
            &["zode", "agent"][..],
            &["zode", "agent", "start"],
            &["zode", "terminal", "send", "1"],
            &["zode", "terminal", "read", "one"],
            &["zode", "terminal", "read", "1", "--lines", "-3"],
            &["zode", "worktree", "create"],
        ] {
            assert!(ControlArgs::try_parse_from(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn a_path_is_made_one_the_app_can_find() {
        let current = std::env::current_dir().expect("a current folder");
        let current = current.canonicalize().expect("it is there");
        let current = SanitizedPath::new(&current).to_string();
        assert_eq!(absolute_path(None).expect("here"), current);
        assert_eq!(
            absolute_path(Some("src".into())).expect("there"),
            SanitizedPath::new(&std::path::Path::new(&current).join("src")).to_string()
        );
        let elsewhere = if cfg!(windows) {
            "/home/me/remote"
        } else {
            "/no/such/place"
        };
        assert_eq!(
            absolute_path(Some(elsewhere.into())).expect("kept"),
            elsewhere
        );
        assert_eq!(
            absolute_path(Some("no-such-folder".into())).expect("under here"),
            std::path::Path::new(&current)
                .join("no-such-folder")
                .to_string_lossy()
        );
        assert!(absolute_path(Some(String::new())).is_err());
    }

    fn answered(responses: Vec<CliResponse>, keep_open: bool) -> (Result<i32>, String, String) {
        let (sender, receiver) = mpsc::channel();
        for response in responses {
            sender.send(response).expect("sent");
        }
        let _open = keep_open.then(|| sender.clone());
        drop(sender);
        let (mut output, mut errors) = (Vec::new(), Vec::new());
        let status = converse(
            &receiver,
            Duration::from_millis(20),
            &mut output,
            &mut errors,
        );
        (
            status,
            String::from_utf8(output).expect("text"),
            String::from_utf8(errors).expect("text"),
        )
    }

    #[test]
    fn the_answer_is_printed_and_its_status_is_the_commands() {
        let (status, output, errors) = answered(
            vec![
                CliResponse::Ping,
                CliResponse::Stdout {
                    message: "7\tidle".into(),
                },
                CliResponse::Stderr {
                    message: "careful".into(),
                },
                CliResponse::Exit { status: 3 },
            ],
            true,
        );
        assert_eq!(status.expect("answered"), 3);
        assert_eq!(output, "7\tidle\n");
        assert_eq!(errors, "careful\n");
    }

    #[test]
    fn silence_and_a_closed_connection_are_errors() {
        let (status, ..) = answered(vec![CliResponse::Ping], true);
        let error = status.expect_err("nothing more was said").to_string();
        assert!(error.contains("did not answer"), "{error}");

        // What an app that cannot read the request does.
        let (status, ..) = answered(Vec::new(), false);
        let error = status.expect_err("closed").to_string();
        assert!(error.contains("older than this"), "{error}");
    }

    #[test]
    fn a_closed_pipe_ends_the_command_without_an_error() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (sender, receiver) = mpsc::channel();
        sender
            .send(CliResponse::Stdout {
                message: "a".into(),
            })
            .expect("sent");
        sender.send(CliResponse::Exit { status: 0 }).expect("sent");
        let status = converse(&receiver, ANSWER_WITHIN, &mut Closed, &mut Vec::new());
        assert_eq!(status.expect("`| head` is no failure"), 0);
    }

    #[test]
    fn only_the_app_itself_counts_as_running() {
        let app = "/Applications/Zode.app/Contents/MacOS/zode";
        for running in [
            app.to_string(),
            format!("{app} --user-data-dir /data"),
            format!("{app} zode-cli://server --foreground"),
        ] {
            assert!(
                runs_the_app(&format!("/sbin/launchd\n{running}\n"), app),
                "{running}"
            );
        }
        let helpers = format!(
            "{app} --nc /tmp/socket\n{app} --askpass /tmp/socket\n{app} --agent-host /data\n\
             {app} --run-mcp /file\n{app} --printenv\n{app}-crash-handler\n\
             /bin/zsh -c {app}\n"
        );
        assert!(!runs_the_app(&helpers, app));
        assert!(!runs_the_app("", app));
    }
}
