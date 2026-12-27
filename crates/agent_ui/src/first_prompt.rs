//! Starting an agent on a prompt nobody types: one handed out by another agent
//! or by an automation.
//!
//! Such a session always keeps its CLI's permission prompts, whatever the
//! checkout is set to: nobody chose to skip them for this launch.

use std::{path::Path, time::Duration};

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

/// The arguments that start `agent` on `prompt`, which go after every other.
/// The CLI then takes it when it is ready, after any question of its own such
/// as whether to trust the folder. `None` when the prompt has to be typed.
pub(crate) fn prompt_args(agent: &AgentId, binary: &Path, prompt: &str) -> Option<Vec<String>> {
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
    let pasted = view.update(cx, |view, cx| view.paste_prompt(prompt, cx))?;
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
}
