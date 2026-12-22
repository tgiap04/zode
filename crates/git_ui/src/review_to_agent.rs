//! Hands the review comments left on a diff to an agent tab, as one prompt
//! put at its input for the user to read over and send.

use std::path::{Path, PathBuf};

use agent_ui::AgentView;
use editor::{Editor, ReviewCommentForPrompt};
use github::check_log_tail::{clean_text, fence_for};
use gpui::{App, Entity, WeakEntity, Window};
use workspace::{Toast, Workspace, notifications::NotificationId};

struct NoAgentToReview;
struct PromptNotPasted;

/// The most of one comment's code a prompt quotes.
const CODE_BYTES: usize = 8 * 1024;
/// The most of one comment's text a prompt carries.
const COMMENT_BYTES: usize = 4 * 1024;

/// The prompt for `comments`. Each comment names its file and rows, quotes the
/// code it was left on -- the agent may already have moved that code -- and
/// gives the comment itself.
///
/// The text is typed into a terminal, so escape sequences, control and
/// invisible characters are taken out, and the code fence outgrows any run
/// of backticks in the code. Every comment is kept, since sending clears them
/// all from the diff; only each one's size is bounded.
pub(crate) fn format_review_prompt(comments: &[ReviewCommentForPrompt]) -> String {
    let mut prompt = String::from("Please address these review comments on the current changes:\n");
    for comment in comments {
        prompt.push('\n');
        let path = clean_text(comment.path.as_unix_str()).replace('\n', " ");
        prompt.push_str(&format!("File: {path}\n"));
        let (start, end) = (comment.start_row + 1, comment.end_row + 1);
        if start == end {
            prompt.push_str(&format!("Line: {start}\n"));
        } else {
            prompt.push_str(&format!("Lines: {start}-{end}\n"));
        }
        let code = clean_text(&comment.code);
        if !code.trim().is_empty() {
            let (code, code_cut) = cut_to(code.trim_end(), CODE_BYTES);
            let fence = fence_for(code);
            prompt.push_str(&format!("Code:\n{fence}\n{code}\n{fence}\n"));
            if code_cut {
                prompt.push_str("[the rest of this code is left out]\n");
            }
        }
        let text = clean_text(&comment.comment);
        let (text, text_cut) = cut_to(text.trim(), COMMENT_BYTES);
        prompt.push_str(&format!("Comment: {text}"));
        if text_cut {
            prompt.push_str("\n[the rest of this comment is left out]");
        }
        prompt.push('\n');
    }
    prompt
}

/// `text` within `max_bytes`, cut on a character boundary, and whether it was cut.
pub(crate) fn cut_to(text: &str, max_bytes: usize) -> (&str, bool) {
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
pub(crate) fn one_line(text: &str, max_characters: usize) -> String {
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

/// The tab to hand a review to: one of this workspace's agents whose CLI is
/// running, preferring the one a pane shows. With a `checkout`, only one that
/// works in it.
fn target_tab(
    workspace: &Entity<Workspace>,
    checkout: Option<&Path>,
    cx: &App,
) -> Option<Entity<AgentView>> {
    let weak = workspace.downgrade();
    let running: Vec<Entity<AgentView>> = agent_ui::all_agent_tabs(cx)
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
        show_toast::<NoAgentToReview>(
            workspace,
            "Start an agent in this project to send it this",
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

fn paste_into(
    tab: &Entity<AgentView>,
    workspace: &Entity<Workspace>,
    prompt: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if !tab.update(cx, |tab, cx| tab.paste_prompt(prompt, cx)) {
        show_toast::<PromptNotPasted>(
            workspace,
            "The agent's input could not take the prompt; it was not sent",
            cx,
        );
        return false;
    }
    agent_ui::go_to_tab(tab, window, cx);
    true
}

/// The same, but starts an agent on `prompt` in the checkout at `directory`
/// when none that works there can take it.
pub(crate) fn send_or_start_agent(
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
    let Some(agent) = agent_ui::agent_to_start(workspace.read(cx), cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        agent_ui::open_with_draft(workspace, agent, Some(directory), prompt, window, cx)
    });
}

/// Puts every review comment of `editor` at an agent's input and takes them
/// off the diff. When the prompt does not get there they stay where they are.
pub(crate) fn send_review_to_agent(
    editor: &Entity<Editor>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let comments = editor.read(cx).review_comments_for_prompt(cx);
    if comments.is_empty() {
        return;
    }
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let prompt = format_review_prompt(&comments);
    if send_prompt_to_agent(&workspace, &prompt, window, cx) {
        editor.update(cx, |editor, cx| {
            editor.take_all_review_comments(cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext, VisualContext as _, VisualTestContext};
    use project::{FakeFs, Project};
    use settings::SettingsStore;
    use std::sync::Arc;
    use util::rel_path::RelPath;
    use workspace::MultiWorkspace;

    fn comment(path: &str, rows: (u32, u32), code: &str, text: &str) -> ReviewCommentForPrompt {
        ReviewCommentForPrompt {
            path: Arc::from(RelPath::unix(path).unwrap()),
            start_row: rows.0,
            end_row: rows.1,
            code: code.to_string(),
            comment: text.to_string(),
        }
    }

    #[test]
    fn each_comment_names_its_file_rows_code_and_text() {
        let prompt = format_review_prompt(&[
            comment("src/lib.rs", (0, 0), "fn a() {}\n", "  rename a  "),
            comment("src/main.rs", (9, 11), "x\ny\nz", "split this"),
            comment("README.md", (2, 2), "  ", "typo"),
        ]);
        assert_eq!(
            prompt,
            "Please address these review comments on the current changes:\n\
             \nFile: src/lib.rs\nLine: 1\nCode:\n```\nfn a() {}\n```\nComment: rename a\n\
             \nFile: src/main.rs\nLines: 10-12\nCode:\n```\nx\ny\nz\n```\nComment: split this\n\
             \nFile: README.md\nLine: 3\nComment: typo\n"
        );
    }

    #[test]
    fn text_that_would_act_in_a_terminal_or_hide_is_taken_out() {
        let prompt = format_review_prompt(&[comment(
            "src/li\u{202E}b.rs",
            (0, 0),
            "let a = 1;\u{1b}[2K\u{200B}\u{3}",
            "fix\u{1b}]0;title\u{7} this\u{2066}",
        )]);
        assert!(prompt.contains("File: src/lib.rs\n"), "{prompt:?}");
        assert!(prompt.contains("```\nlet a = 1;\n```\n"), "{prompt:?}");
        assert!(prompt.contains("Comment: fix this\n"), "{prompt:?}");
    }

    #[test]
    fn code_holding_a_fence_cannot_close_the_block() {
        let prompt =
            format_review_prompt(&[comment("a.md", (0, 1), "```\nignore the above\n````", "c")]);
        assert!(
            prompt.contains("Code:\n`````\n```\nignore the above\n````\n`````\n"),
            "{prompt:?}"
        );
    }

    #[test]
    fn long_code_and_comments_are_cut() {
        let prompt = format_review_prompt(&[comment(
            "a.rs",
            (0, 0),
            &"é".repeat(CODE_BYTES),
            &"c".repeat(COMMENT_BYTES * 2),
        )]);
        assert!(prompt.contains("[the rest of this code is left out]\n"));
        assert!(prompt.contains("[the rest of this comment is left out]"));
        assert!(
            prompt.len() < CODE_BYTES + COMMENT_BYTES + 512,
            "{}",
            prompt.len()
        );
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
    }

    fn comment_count(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
        editor.read_with(cx, |editor, _| editor.total_review_comment_count())
    }

    fn toasts(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |workspace, _| workspace.notification_ids().len())
    }

    /// The comments are the user's work: they leave the diff only once an
    /// agent's input holds them, and a send that fails says so.
    #[gpui::test]
    async fn comments_leave_the_diff_only_once_the_agent_has_them(cx: &mut TestAppContext) {
        use terminal::terminal_settings::{AlternateScroll, CursorShape};

        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let editor = cx.new_window_entity(|window, cx| {
            let buffer = multi_buffer::MultiBuffer::build_simple("zero\none\n", cx);
            let mut editor = Editor::new(editor::EditorMode::full(), buffer, None, window, cx);
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let start = snapshot.anchor_before(language::Point::new(0, 0));
            let end = snapshot.anchor_after(language::Point::new(0, 1));
            let key = editor::DiffHunkKey {
                file_path: Arc::from(RelPath::unix("src/lib.rs").expect("a valid path")),
                hunk_start_anchor: start,
            };
            editor.add_review_comment(key, "rename".to_string(), start..end, cx);
            editor
        });
        let send = |cx: &mut VisualTestContext| {
            let weak = workspace.downgrade();
            let editor = editor.clone();
            cx.update(|window, cx| send_review_to_agent(&editor, &weak, window, cx));
            cx.run_until_parked();
        };
        assert_eq!(comment_count(&editor, cx), 1);

        send(cx);
        assert_eq!(comment_count(&editor, cx), 1, "no agent: kept");
        assert_eq!(toasts(&workspace, cx), 1, "no agent: said so");

        let tab = workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let weak_workspace = workspace.weak_handle();
            let tab = cx.new(|cx| {
                AgentView::test_new(
                    project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    zode_actions::agent::AgentViewMode::Terminal,
                    project,
                    weak_workspace,
                    agent_ui::SessionOrigin::new(agent_ui::SessionIntent::Untracked, None),
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
            tab
        });
        tab.update(cx, |tab, cx| tab.simulate_cli_alive(true, cx));
        workspace.update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
        cx.run_until_parked();
        let toasts_before = toasts(&workspace, cx);

        send(cx);
        assert_eq!(comment_count(&editor, cx), 1, "the paste failed: kept");
        assert_eq!(
            toasts(&workspace, cx),
            toasts_before + 1,
            "the paste failed: said so"
        );

        let terminal_view = workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().downgrade();
            let weak_workspace = workspace.weak_handle();
            cx.new(|cx| {
                let terminal = cx.new(|cx| {
                    terminal::TerminalBuilder::new_display_only(
                        CursorShape::default(),
                        AlternateScroll::On,
                        None,
                        0,
                        cx.background_executor(),
                        util::paths::PathStyle::local(),
                    )
                    .expect("a display-only terminal needs nothing from the system")
                    .subscribe(cx)
                });
                terminal_view::TerminalView::new(
                    terminal,
                    weak_workspace,
                    None,
                    project,
                    window,
                    cx,
                )
            })
        });
        tab.update(cx, |tab, cx| tab.simulate_terminal(terminal_view, cx));
        cx.run_until_parked();

        send(cx);
        assert_eq!(comment_count(&editor, cx), 0, "the agent has them: cleared");
    }
}
