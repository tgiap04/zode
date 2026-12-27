//! Puts a prompt at the input of an agent running in the workspace, for the user
//! to read over and send.

use std::path::{Path, PathBuf};

use github::check_log_tail::clean_text;
use gpui::{App, AppContext as _, Entity, Task, Window};
use i18n::t;
use project::Project;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

use crate::{AgentView, agent_browser_launch::BrowserToolsHost};

struct NoAgentToTakeIt;
struct PromptNotPasted;

/// `text` within `max_bytes`, cut on a character boundary, and whether it was cut.
pub fn cut_to(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// `text` cleaned, as one line of at most `max_characters`: a field of a prompt
/// that must not start a paragraph of its own.
pub fn one_line(text: &str, max_characters: usize) -> String {
    let joined = clean_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() <= max_characters {
        return joined;
    }
    let mut line: String = joined.chars().take(max_characters).collect();
    line.push('\u{2026}');
    line
}

/// The tab to hand a prompt to: one of this workspace's agents whose CLI is
/// running, preferring the one a pane shows. With a `checkout`, only one that
/// works in it.
fn target_tab(
    workspace: &Entity<Workspace>,
    checkout: Option<&Path>,
    cx: &App,
) -> Option<Entity<AgentView>> {
    let weak = workspace.downgrade();
    let running: Vec<Entity<AgentView>> = crate::all_agent_tabs(cx)
        .into_iter()
        .filter(|view| {
            let view = view.read(cx);
            view.workspace() == weak
                && view.is_working(cx)
                && checkout.is_none_or(|checkout| view.takes_work_in(checkout, cx))
        })
        .collect();
    let shown = workspace.read(cx).panes().iter().find_map(|pane| {
        let item = pane.read(cx).active_item()?.downcast::<AgentView>()?;
        running.contains(&item).then_some(item)
    });
    shown.or_else(|| running.into_iter().next())
}

/// Whether this workspace has an agent running to take a prompt; when it has
/// none it says so. For callers with work to do before they have a prompt.
pub fn has_running_agent(workspace: &Entity<Workspace>, cx: &mut App) -> bool {
    running_agent_or_toast(workspace, cx).is_some()
}

fn running_agent_or_toast(
    workspace: &Entity<Workspace>,
    cx: &mut App,
) -> Option<Entity<AgentView>> {
    let tab = target_tab(workspace, None, cx);
    if tab.is_none() {
        show_toast::<NoAgentToTakeIt>(
            workspace,
            t("Start an agent in this project to send it this"),
            cx,
        );
    }
    tab
}

fn show_toast<Id: 'static>(workspace: &Entity<Workspace>, message: &'static str, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(Toast::new(NotificationId::unique::<Id>(), message), cx);
    });
}

/// Puts `prompt` at the input of this workspace's running agent, without
/// pressing Enter, and shows that tab. When the prompt does not get there it
/// says why and returns false.
pub fn send_prompt_to_agent(
    workspace: &Entity<Workspace>,
    prompt: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(tab) = running_agent_or_toast(workspace, cx) else {
        return false;
    };
    paste_into(&tab, workspace, prompt, window, cx)
}

/// Why what is typed at `tab` now would not end up at its prompt. A caller
/// lets go of what it sent once it is there, so it must not be lost on the way:
/// a CLI that is still starting drops it, and one that asks something takes it
/// for the answer.
pub(crate) fn not_at_its_prompt(tab: &AgentView, cx: &App) -> Option<&'static str> {
    if tab.awaiting_approval() {
        Some(t(
            "The agent is asking for your permission; answer it, then send this again",
        ))
    } else if tab.shows_menu(cx) {
        Some(t(
            "The agent is asking something; answer it, then send this again",
        ))
    } else if !tab.ready_for_prompt(cx) {
        Some(t(
            "The agent is not at its prompt yet; send this again when it is",
        ))
    } else {
        None
    }
}

fn paste_into(
    tab: &Entity<AgentView>,
    workspace: &Entity<Workspace>,
    prompt: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if let Some(why) = not_at_its_prompt(tab.read(cx), cx) {
        show_toast::<PromptNotPasted>(workspace, why, cx);
        crate::go_to_tab(tab, window, cx);
        return false;
    }
    if !tab.update(cx, |tab, cx| tab.paste_prompt(prompt, cx)) {
        show_toast::<PromptNotPasted>(
            workspace,
            t("The agent's input could not take the prompt; it was not sent"),
            cx,
        );
        return false;
    }
    crate::go_to_tab(tab, window, cx);
    true
}

/// Where an agent of `project` finds each of the files at `paths` on this
/// machine. `None` for one it cannot reach: over SSH there is no such file.
pub fn paths_for_agents(
    project: &Entity<Project>,
    paths: Vec<Option<PathBuf>>,
    cx: &App,
) -> Task<Vec<Option<String>>> {
    let host = BrowserToolsHost::of(project.read(cx), cx);
    cx.background_spawn(async move {
        let Some(host) = host else {
            return vec![None; paths.len()];
        };
        let mut found = Vec::with_capacity(paths.len());
        for path in paths {
            found.push(match path {
                Some(path) => host.agent_path(&path).await.log_err(),
                None => None,
            });
        }
        found
    })
}

/// The same as [`send_prompt_to_agent`], but starts an agent on `prompt` in the checkout at `directory`
/// when none that works there can take it.
pub fn send_or_start_agent(
    workspace: &Entity<Workspace>,
    prompt: String,
    directory: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(tab) = target_tab(workspace, Some(&directory), cx) {
        paste_into(&tab, workspace, &prompt, window, cx);
        return;
    }
    let Some(agent) = crate::agent_to_start(workspace.read(cx), cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        crate::open_with_draft(workspace, agent, Some(directory), prompt, window, cx)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_handoff::tests::{running_agent, typed_into};

    /// Whoever sent it lets go of its own copy once the agent has it.
    #[gpui::test]
    async fn a_prompt_goes_only_to_an_agent_that_is_at_its_prompt(cx: &mut gpui::TestAppContext) {
        let (tab, cx) = running_agent(false, cx).await;
        let workspace = tab.read_with(cx, |tab, _| tab.workspace().upgrade().unwrap());
        let terminal = tab.read_with(cx, |tab, cx| {
            tab.terminal().unwrap().read(cx).terminal().clone()
        });
        let show = |screen: &str, cx: &mut gpui::VisualTestContext| {
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(format!("\x1b[2J\x1b[H{screen}").as_bytes(), cx)
            });
            cx.run_until_parked();
        };
        let send = |cx: &mut gpui::VisualTestContext| {
            let sent =
                cx.update(|window, cx| send_prompt_to_agent(&workspace, "fix this", window, cx));
            cx.run_until_parked();
            sent
        };

        assert!(
            !send(cx),
            "a CLI that is still starting drops what is typed"
        );
        assert!(typed_into(&tab, cx).is_empty());
        let said = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(said, 1, "and why not is said");

        show(
            "\x1b[?2004hTrust this folder?\n\u{276f} 1. Yes\n  2. No",
            cx,
        );
        assert!(!send(cx), "it would choose from what the agent asks");
        assert!(typed_into(&tab, cx).is_empty());

        show("> ", cx);
        tab.update(cx, |tab, cx| tab.simulate_approval(true, cx));
        assert!(
            !send(cx),
            "it would answer what the agent asks permission for"
        );
        assert!(typed_into(&tab, cx).is_empty());

        tab.update(cx, |tab, cx| tab.simulate_approval(false, cx));
        assert!(send(cx));
        let typed = typed_into(&tab, cx).concat();
        assert!(String::from_utf8_lossy(&typed).contains("fix this"));
        assert!(!typed.contains(&b'\r'), "left for the user to send");
    }
}
