//! Starting an agent on a prompt nobody types: one handed out by another agent
//! or by an automation.
//!
//! Such a session always keeps its CLI's permission prompts, whatever the
//! checkout is set to: nobody chose to skip them for this launch.

use std::{borrow::Cow, path::Path, time::Duration};

use gpui::{AsyncWindowContext, Entity, WeakEntity};
use i18n::{mark, tr_message};
use project::agent_server_store::{
    AgentId, CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, CURSOR_AGENT_ID,
    GEMINI_AGENT_ID, OPENCODE_AGENT_ID,
};
use workspace::Workspace;
use zode_actions::agent::PermissionPrompts;

use crate::{
    agent_view::{AgentView, SessionOrigin},
    orchestration::ModelChoice,
};

/// How long a new tab's CLI gets to start before its prompt is given up on.
pub(crate) const READY_WITHIN: Duration = Duration::from_secs(90);
pub(crate) const POLL: Duration = Duration::from_millis(250);
/// How long a CLI may ask something before the user is told that it does.
const ASKING_FOR: Duration = Duration::from_secs(5);
/// Between a paste and Enter: a TUI that takes both in one read treats Enter
/// as part of the paste.
const BEFORE_ENTER: Duration = Duration::from_millis(400);
/// Windows refuses a command line over 32 767 characters, the rest of which is
/// flags and paths.
const MAX_ARGUMENT_BYTES: usize = 16 * 1024;

/// Whether `cmd.exe` runs the CLI, as it does one installed by npm: it reads
/// `%`, `&` and newlines in an argument as its own.
pub(crate) fn runs_through_cmd(binary: &Path) -> bool {
    binary.extension().is_some_and(|extension| {
        ["cmd", "bat", "ps1"]
            .iter()
            .any(|script| extension.eq_ignore_ascii_case(script))
    })
}

/// `prompt` as an agent may be given it. Codex runs one that starts with `!` in a
/// shell, outside its sandbox and without asking, and other CLIs are said to
/// have such a mode, so for every agent words of Zode's own go first, as in
/// [`agent_toolkit::orchestration::worker_prompt`]. Neither blank space nor what
/// a paste drops keeps a `!` from being the first character.
fn as_given(prompt: &str) -> Cow<'_, str> {
    // U+FEFF is blank space to what a CLI written in JavaScript trims.
    let first = prompt.trim_start_matches(|character: char| {
        character.is_whitespace() || character.is_control() || character == '\u{feff}'
    });
    if first.starts_with('!') {
        format!("Your task:\n\n{prompt}").into()
    } else {
        prompt.into()
    }
}

/// The arguments that start `agent` on `prompt`, which go after every other.
/// The CLI then takes it when it is ready, after any question of its own such
/// as whether to trust the folder. `None` when the prompt has to be typed.
pub(crate) fn prompt_args(agent: &AgentId, binary: &Path, prompt: &str) -> Option<Vec<String>> {
    let prompt = as_given(prompt);
    if runs_through_cmd(binary) || prompt.len() > MAX_ARGUMENT_BYTES || prompt.contains('\0') {
        return None;
    }
    // A leading dash would be read as an option.
    let prompt = if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    };
    Some(match agent.as_ref() {
        CLAUDE_CODE_AGENT_ID | CODEX_AGENT_ID | CURSOR_AGENT_ID => vec![prompt],
        GEMINI_AGENT_ID | COPILOT_AGENT_ID => vec!["-i".to_string(), prompt],
        OPENCODE_AGENT_ID => vec!["--prompt".to_string(), prompt],
        _ => return None,
    })
}

/// Whether the CLI asks something whose answer Enter would give. Typed now, a
/// prompt would accept the folder on the user's behalf.
fn asks_before_starting(screen: &str) -> bool {
    let screen = screen.to_lowercase();
    // As words: "catalog in" is no question.
    let has = |question: &str| {
        screen.match_indices(question).any(|(at, _)| {
            !screen[..at].ends_with(char::is_alphanumeric)
                && !screen[at + question.len()..].starts_with(char::is_alphanumeric)
        })
    };
    [
        "do you trust",
        "trust this folder",
        "trust the files",
        "trust the contents",
        "trust this directory",
        "log in",
        "sign in",
        "press enter to continue",
        "select a theme",
        "choose the text style",
    ]
    .iter()
    .any(|question| has(question))
}

/// Pastes `prompt` into `view` and sends it, once its CLI is ready for it: see
/// [`wait_until_ready`].
pub(crate) async fn submit_when_ready(
    view: &WeakEntity<AgentView>,
    prompt: &str,
    resumed: bool,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    wait_until_ready(view, resumed, cx).await?;
    submit_now(view, prompt, cx).await
}

/// Waits until the CLI in `view` is at its prompt and asking nothing, on a
/// person for as long as it is asking.
///
/// The screen of a `resumed` session shows what was said in it, where the words
/// of a question mean nothing: only a menu is one there.
pub(crate) async fn wait_until_ready(
    view: &WeakEntity<AgentView>,
    resumed: bool,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    let executor = cx.background_executor().clone();
    let mut waited = Duration::ZERO;
    let mut asked_for = Duration::ZERO;
    // Whether a question is up that was there before anything was typed. The
    // words of one can be the user's own, in a draft.
    let mut answering = false;
    loop {
        executor.timer(POLL).await;
        let (ready, question) = view.read_with(cx, |view, cx| {
            let question = view.shows_menu(cx)
                || !resumed
                    && view
                        .visible_text(cx)
                        .is_some_and(|screen| asks_before_starting(&screen));
            (view.ready_for_prompt(cx), question)
        })?;
        if answering && !question {
            // What was typed was the answer, and no draft.
            view.update(cx, |view, cx| view.forget_unsent_input(cx))?;
        }
        let draft = view.read_with(cx, |view, cx| view.has_unsent_input(cx))?;
        answering = question && (answering || !draft);
        let asking = question || draft;
        if asking {
            asked_for += POLL;
            if asked_for == ASKING_FOR {
                view.update(cx, |view, cx| view.set_held_at_start(true, cx))?;
            }
            continue;
        }
        if asked_for >= ASKING_FOR {
            view.update(cx, |view, cx| view.set_held_at_start(false, cx))?;
        }
        asked_for = Duration::ZERO;
        if ready {
            break;
        }
        waited += POLL;
        anyhow::ensure!(
            waited < READY_WITHIN,
            tr_message!(
                "The agent did not get to its prompt within {seconds} seconds",
                seconds = READY_WITHIN.as_secs()
            )
        );
    }
    Ok(())
}

/// Pastes `prompt` and sends it. The caller has checked the CLI is ready.
pub(crate) async fn submit_now(
    view: &WeakEntity<AgentView>,
    prompt: &str,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    // Looked at before the paste as well: a prompt that is a numbered list hides
    // a menu afterwards, and another agent may have written it.
    let menu = view.read_with(cx, |view, cx| view.shows_menu(cx))?;
    anyhow::ensure!(
        !menu,
        mark("The agent is asking something. Answer it first.")
    );
    let prompt = as_given(prompt);
    let pasted = view.update(cx, |view, cx| view.paste_prompt(&prompt, cx))?;
    anyhow::ensure!(pasted, mark("The agent is no longer running"));
    let pasted_at = view.read_with(cx, |view, cx| view.last_input_at(cx))?;
    cx.background_executor().timer(BEFORE_ENTER).await;
    let (typed_at, approving) = view.read_with(cx, |view, cx| {
        (view.last_input_at(cx), view.awaiting_approval())
    })?;
    anyhow::ensure!(
        typed_at == pasted_at,
        mark(
            "Something was typed just then. What was to be sent is at the prompt, to be sent or cleared."
        )
    );
    anyhow::ensure!(
        !approving,
        mark("The agent is asking something. Answer it first.")
    );
    // One that came up meanwhile would take Enter as its answer. A prompt that
    // is a numbered list looks like one itself.
    if !crate::agent_view::is_menu(&format!("\u{276f} {prompt}")) {
        let menu = view.read_with(cx, |view, cx| view.shows_menu(cx))?;
        anyhow::ensure!(
            !menu,
            mark("The agent is asking something. Answer it first.")
        );
    }
    view.update(cx, |view, cx| view.press_enter(cx))?
}

/// Opens `agent` behind the active tab, in `directory`, on `prompt`, to run on
/// `model`.
pub(crate) async fn open_with_prompt(
    workspace: &WeakEntity<Workspace>,
    agent: &str,
    title: &str,
    directory: Option<std::path::PathBuf>,
    prompt: String,
    model: ModelChoice,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<Entity<AgentView>> {
    anyhow::ensure!(
        project::builtin_agent(agent).is_some(),
        tr_message!(
            "There is no agent called {agent}",
            agent = format_args!("{:?}", agent)
        )
    );
    let opened = workspace.update_in(cx, |workspace, window, cx| {
        let mut origin = SessionOrigin::for_new_tab(&AgentId::new(agent.to_string()))
            .starting_on(prompt)
            .running_on(model);
        if let Some(directory) = directory {
            origin = origin.starting_in(directory);
        }
        AgentView::open_tracked_view(
            workspace,
            agent,
            origin,
            PermissionPrompts::AsConfigured,
            false,
            window,
            cx,
        )
    })?;
    let view = opened
        .await
        .ok_or_else(|| anyhow::anyhow!(mark("The agent's tab could not be opened")))?;
    let title = title.trim();
    if !title.is_empty() {
        cx.update(|_, cx| view.update(cx, |view, cx| view.set_name(title.to_string().into(), cx)))?;
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_handoff::tests::{running_agent, typed_into};
    use gpui::{TestAppContext, VisualContext as _, VisualTestContext};

    fn args(agent: &'static str, binary: &str, prompt: &str) -> Option<Vec<String>> {
        prompt_args(&AgentId(agent.into()), Path::new(binary), prompt)
    }

    #[test]
    fn a_prompt_is_one_argument_the_cli_cannot_take_for_an_option() {
        assert_eq!(
            args(CLAUDE_CODE_AGENT_ID, "/bin/claude", "a\nb & c").unwrap(),
            ["a\nb & c"]
        );
        assert_eq!(
            args(CODEX_AGENT_ID, "codex.exe", "--yolo").unwrap(),
            [" --yolo"]
        );
        assert_eq!(args(GEMINI_AGENT_ID, "gemini", "x").unwrap(), ["-i", "x"]);
        assert_eq!(
            args(OPENCODE_AGENT_ID, "opencode", "x").unwrap(),
            ["--prompt", "x"]
        );
    }

    #[test]
    fn a_prompt_that_would_be_mangled_is_typed_instead() {
        assert!(args(CODEX_AGENT_ID, r"C:\npm\codex.CMD", "100% & more").is_none());
        assert!(
            args(
                CLAUDE_CODE_AGENT_ID,
                "claude",
                &"x".repeat(MAX_ARGUMENT_BYTES + 1)
            )
            .is_none()
        );
        assert!(args("aider", "aider", "x").is_none());
    }

    #[test]
    fn a_question_before_the_prompt_is_left_to_the_user() {
        assert!(asks_before_starting(
            "Do you trust the files in this folder?\n> Yes"
        ));
        assert!(asks_before_starting("Please log in to continue"));
        assert!(!asks_before_starting("1 catalog in 3 places"));
        assert!(!asks_before_starting("> Try \"fix the tests\""));
    }

    /// Every CLI that takes its prompt on the command line, and what goes
    /// before it there.
    const TAKING_AN_ARGUMENT: [(&str, &[&str]); 6] = [
        (CLAUDE_CODE_AGENT_ID, &[]),
        (CODEX_AGENT_ID, &[]),
        (CURSOR_AGENT_ID, &[]),
        (GEMINI_AGENT_ID, &["-i"]),
        (COPILOT_AGENT_ID, &["-i"]),
        (OPENCODE_AGENT_ID, &["--prompt"]),
    ];

    fn argument(flags: &[&str], prompt: &str) -> Vec<String> {
        flags
            .iter()
            .chain([&prompt])
            .map(|argument| argument.to_string())
            .collect()
    }

    #[test]
    fn no_agent_is_given_a_prompt_that_opens_a_shell() {
        for (agent, flags) in TAKING_AN_ARGUMENT {
            for prompt in [
                "!ls",
                " !ls",
                "\t!ls",
                "\n\r\n!ls",
                "\u{1}!ls",
                "\u{a0}!ls",
                // Blank to what a CLI written in JavaScript trims.
                "\u{feff}!ls",
            ] {
                assert_eq!(
                    args(agent, "agent.exe", prompt).unwrap(),
                    argument(flags, &format!("Your task:\n\n{prompt}")),
                    "{agent}: {prompt:?}"
                );
            }
            for prompt in [
                "say !ls",
                "fix the tests!  ",
                "a\n!ls",
                "/review",
                "# note",
                "",
            ] {
                assert_eq!(
                    args(agent, "agent.exe", prompt).unwrap(),
                    argument(flags, prompt),
                    "{agent}"
                );
            }
            assert_eq!(
                args(agent, "agent.exe", "-!ls").unwrap(),
                argument(flags, " -!ls"),
                "{agent}"
            );
        }
    }

    /// A tab of `agent` on the terminal of `other`.
    fn running_beside(
        other: &Entity<AgentView>,
        agent: &str,
        cx: &mut VisualTestContext,
    ) -> Entity<AgentView> {
        let (project, workspace, terminal) = other.read_with(cx, |view, _| {
            let terminal = view.terminal().cloned().expect("it shows a terminal");
            (view.project().clone(), view.workspace(), terminal)
        });
        let beside = cx.new_window_entity(|_, cx| {
            AgentView::test_new(
                AgentId::new(agent.to_string()),
                zode_actions::agent::AgentViewMode::Terminal,
                project,
                workspace,
                SessionOrigin::default(),
                cx,
            )
        });
        beside.update(cx, |view, cx| {
            view.simulate_terminal(terminal, cx);
            view.simulate_cli_alive(true, cx);
        });
        cx.run_until_parked();
        beside
    }

    /// [`running_agent`], as a tab of Codex.
    async fn running_codex(
        bracketed: bool,
        cx: &mut TestAppContext,
    ) -> (Entity<AgentView>, &mut VisualTestContext) {
        let (claude, cx) = running_agent(bracketed, cx).await;
        let codex = running_beside(&claude, CODEX_AGENT_ID, cx);
        (codex, cx)
    }

    /// What typing `prompt` into `view` and sending it writes to the terminal.
    async fn sent(
        view: &Entity<AgentView>,
        prompt: &'static str,
        cx: &mut VisualTestContext,
    ) -> String {
        let weak = view.downgrade();
        let sending = cx.spawn(|mut cx| async move { submit_now(&weak, prompt, &mut cx).await });
        cx.executor().advance_clock(BEFORE_ENTER);
        cx.run_until_parked();
        sending.await.expect("it is sent");
        String::from_utf8_lossy(&typed_into(view, cx).concat()).into_owned()
    }

    #[gpui::test]
    async fn a_first_prompt_pasted_into_codex_opens_no_shell(cx: &mut TestAppContext) {
        let (view, cx) = running_codex(true, cx).await;
        let weak = view.downgrade();
        let sending =
            cx.spawn(|mut cx| async move { submit_when_ready(&weak, "!ls", false, &mut cx).await });
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
        cx.executor().advance_clock(BEFORE_ENTER);
        cx.run_until_parked();
        sending.await.expect("it is sent");
        assert_eq!(
            String::from_utf8_lossy(&typed_into(&view, cx).concat()),
            "\u{1b}[200~Your task:\n\n!ls\u{1b}[201~\r"
        );

        for (prompt, pasted) in [
            (" !ls", "Your task:\n\n !ls"),
            ("\t!ls", "Your task:\n\n\t!ls"),
            // The paste drops the control character before it.
            ("\u{1}!ls", "Your task:\n\n!ls"),
            ("say !ls\nnow", "say !ls\nnow"),
            ("fix the tests", "fix the tests"),
        ] {
            assert_eq!(
                sent(&view, prompt, cx).await,
                format!("\u{1b}[200~{pasted}\u{1b}[201~\r"),
                "{prompt:?}"
            );
        }
    }

    #[gpui::test]
    async fn a_prompt_typed_on_one_line_opens_no_shell_either(cx: &mut TestAppContext) {
        let (view, cx) = running_codex(false, cx).await;
        assert_eq!(sent(&view, " \n !ls -a", cx).await, "Your task: !ls -a\r");
        assert_eq!(sent(&view, "say !ls", cx).await, "say !ls\r");
    }

    #[gpui::test]
    async fn no_agent_is_typed_a_prompt_that_opens_a_shell(cx: &mut TestAppContext) {
        let (claude, cx) = running_agent(true, cx).await;
        // One the user added themselves, which takes no prompt as an argument.
        let custom = running_beside(&claude, "my-own-agent", cx);
        for view in [claude, custom] {
            assert_eq!(
                sent(&view, " !ls", cx).await,
                "\u{1b}[200~Your task:\n\n !ls\u{1b}[201~\r"
            );
            assert_eq!(
                sent(&view, "say !ls\nnow", cx).await,
                "\u{1b}[200~say !ls\nnow\u{1b}[201~\r"
            );
        }
    }
}
