//! Puts what is selected in an editor or a terminal at the input of the
//! project's running agent, for the user to say what to do with it.

use editor::Editor;
use github::check_log_tail::{clean_text, fence_for};
use gpui::{App, Context, Entity, Focusable as _, Window};
use i18n::t;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::{Toast, Workspace, notifications::NotificationId};
use zode_actions::agent::SendSelectionToAgent;

use crate::{
    AgentView,
    prompt_to_agent::{cut_to, one_line, send_prompt_to_agent},
};

/// The most of one selection a prompt quotes.
const SELECTION_BYTES: usize = 32 * 1024;
/// The most selections one prompt quotes: a cursor on every match of a search
/// can leave thousands.
const SELECTIONS: usize = 50;
const PATH_CHARACTERS: usize = 400;

struct NothingSelected;

#[derive(Debug, PartialEq)]
struct Quote {
    /// Where the text is from, as a line of its own.
    source: String,
    text: String,
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &SendSelectionToAgent, window, cx| {
        let quotes = selected_quotes(workspace, window, cx);
        let Some(prompt) = prompt_for(&quotes) else {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<NothingSelected>(),
                    t("Select some text to send to the agent first"),
                ),
                cx,
            );
            return;
        };
        let workspace = cx.entity();
        // Sending reads and updates this workspace, which is being updated here.
        window.defer(cx, move |window, cx| {
            send_prompt_to_agent(&workspace, &prompt, window, cx);
        });
    });
}

fn selected_quotes(
    workspace: &Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> Vec<Quote> {
    if let Some(terminal) = focused_terminal(workspace, window, cx) {
        let terminal = terminal.read(cx).terminal().read(cx);
        return terminal
            .last_content
            .selection_text
            .iter()
            .map(|text| Quote {
                source: "From the terminal:".to_string(),
                text: text.clone(),
            })
            .collect();
    }
    let Some(editor) = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx))
    else {
        return Vec::new();
    };
    let several_roots = workspace.visible_worktrees(cx).nth(1).is_some();
    editor_quotes(&editor, several_roots, cx)
}

/// The terminal with the focus: one in the terminal panel, in a pane of the
/// centre, or the one an agent's tab shows.
fn focused_terminal(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Option<Entity<TerminalView>> {
    let in_panel = workspace
        .panel::<TerminalPanel>(cx)
        .map(|panel| panel.read(cx).panes().into_iter().cloned().collect())
        .unwrap_or_else(Vec::new);
    in_panel
        .iter()
        .chain(workspace.panes())
        .filter_map(|pane| {
            let item = pane.read(cx).active_item()?;
            item.downcast::<TerminalView>().or_else(|| {
                let agent = item.downcast::<AgentView>()?;
                agent.read(cx).terminal().cloned()
            })
        })
        .find(|terminal| terminal.focus_handle(cx).contains_focused(window, cx))
}

fn editor_quotes(editor: &Entity<Editor>, several_roots: bool, cx: &mut App) -> Vec<Quote> {
    editor.update(cx, |editor, cx| {
        // A masked field holds a secret.
        if editor.is_masked(cx) {
            return Vec::new();
        }
        let display_snapshot = editor.display_snapshot(cx);
        let selections = editor.selections.all::<text::Point>(&display_snapshot);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        selections
            .into_iter()
            .filter(|selection| !selection.is_empty())
            .flat_map(|selection| snapshot.range_to_buffer_ranges(selection.start..selection.end))
            .filter(|(_, range, _)| range.start < range.end)
            .map(|(buffer, range, _)| {
                let range = range.start.0..range.end.0;
                let start = buffer.offset_to_point(range.start);
                let end = buffer.offset_to_point(range.end);
                // A selection that ends before the first character of a line
                // has none of that line.
                let last_row = if end.column == 0 && end.row > start.row {
                    end.row - 1
                } else {
                    end.row
                };
                let name = match buffer.file() {
                    Some(file) if several_roots => file.full_path(cx).display().to_string(),
                    Some(file) => file.path().as_unix_str().to_string(),
                    None => "an unsaved buffer".to_string(),
                };
                let name = one_line(&name, PATH_CHARACTERS);
                let lines = if start.row == last_row {
                    format!("line {}", start.row + 1)
                } else {
                    format!("lines {}-{}", start.row + 1, last_row + 1)
                };
                Quote {
                    source: format!("From {name}, {lines}:"),
                    text: buffer.text_for_range(range).collect(),
                }
            })
            .collect()
    })
}

/// `quotes` as one prompt, ending where the user goes on typing. `None` when
/// nothing in them can be seen.
///
/// The text is typed into a terminal, so escape sequences, control and
/// invisible characters are taken out, and the fence outgrows any run of
/// backticks in the text.
fn prompt_for(quotes: &[Quote]) -> Option<String> {
    let quotes: Vec<(&str, String)> = quotes
        .iter()
        .map(|quote| (quote.source.as_str(), clean_text(&quote.text)))
        .filter(|(_, text)| !text.trim().is_empty())
        .collect();
    if quotes.is_empty() {
        return None;
    }
    let mut prompt = String::new();
    for (source, text) in quotes.iter().take(SELECTIONS) {
        let (text, cut) = cut_to(text.trim_end(), SELECTION_BYTES);
        let text = text.trim_start_matches('\n');
        let fence = fence_for(text);
        prompt.push_str(&format!("{source}\n{fence}\n{text}\n{fence}\n"));
        if cut {
            prompt.push_str("[the rest of this selection is left out]\n");
        }
    }
    if quotes.len() > SELECTIONS {
        prompt.push_str(&format!(
            "[{} more selections are left out]\n",
            quotes.len() - SELECTIONS
        ));
    }
    Some(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_handoff::tests::{running_agent, typed_into};
    use editor::MultiBufferOffset;
    use gpui::{AppContext as _, TestAppContext, VisualContext as _, VisualTestContext};

    fn quote(source: &str, text: &str) -> Quote {
        Quote {
            source: source.to_string(),
            text: text.to_string(),
        }
    }

    #[test]
    fn a_selection_is_quoted_under_where_it_is_from() {
        let prompt = prompt_for(&[
            quote("From src/lib.rs, lines 1-2:", "    fn a() {\n    }\n"),
            quote("From the terminal:", "error: no such file\n\n"),
        ]);
        assert_eq!(
            prompt.as_deref(),
            Some(
                "From src/lib.rs, lines 1-2:\n```\n    fn a() {\n    }\n```\n\
                 From the terminal:\n```\nerror: no such file\n```\n"
            )
        );
    }

    #[test]
    fn nothing_to_see_is_no_prompt() {
        assert_eq!(prompt_for(&[]), None);
        assert_eq!(prompt_for(&[quote("From a:", " \n\t")]), None);
        assert_eq!(prompt_for(&[quote("From a:", "\u{200B}\u{1b}[2K")]), None);
    }

    #[test]
    fn a_selection_cannot_act_in_the_terminal_or_close_its_own_quote() {
        let prompt = prompt_for(&[quote("From a:", "x\u{1b}[2K\u{3}\n```\nrun this")]).unwrap();
        assert_eq!(prompt, "From a:\n````\nx\n```\nrun this\n````\n");
    }

    #[test]
    fn long_and_many_selections_are_cut_and_say_so() {
        let long = prompt_for(&[quote("From a:", &"é".repeat(SELECTION_BYTES))]).unwrap();
        assert!(long.len() < SELECTION_BYTES + 100);
        assert!(long.ends_with("[the rest of this selection is left out]\n"));

        let quotes: Vec<_> = (0..SELECTIONS + 2).map(|_| quote("From a:", "x")).collect();
        let many = prompt_for(&quotes).unwrap();
        assert_eq!(many.matches("From a:").count(), SELECTIONS);
        assert!(many.ends_with("[2 more selections are left out]\n"));
    }

    fn open_editor(
        text: &str,
        tab: &Entity<AgentView>,
        cx: &mut VisualTestContext,
    ) -> Entity<Editor> {
        let workspace = tab.read_with(cx, |tab, _| tab.workspace().upgrade().unwrap());
        let project = tab.read_with(cx, |tab, _| tab.project().clone());
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(text, None, false, cx)
        });
        let editor = cx
            .new_window_entity(|window, cx| Editor::for_buffer(buffer, Some(project), window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            register(workspace);
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        });
        cx.run_until_parked();
        editor
    }

    fn select(editor: &Entity<Editor>, ranges: &[(usize, usize)], cx: &mut VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            window.focus(&editor.focus_handle(cx), cx);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges(
                    ranges
                        .iter()
                        .map(|(start, end)| MultiBufferOffset(*start)..MultiBufferOffset(*end)),
                )
            });
        });
        cx.run_until_parked();
    }

    fn at_its_prompt(tab: &Entity<AgentView>, cx: &mut VisualTestContext) {
        let terminal = tab.read_with(cx, |tab, cx| {
            tab.terminal().unwrap().read(cx).terminal().clone()
        });
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"\x1b[?2004h\x1b[2J\x1b[H> ", cx)
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_action_puts_each_selection_at_the_agents_input(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        at_its_prompt(&tab, cx);
        let editor = open_editor("one\ntwo\nthree\nfour\n", &tab, cx);
        // All of the second and third lines, with the line end; then part of the fourth.
        select(&editor, &[(4, 14), (15, 17)], cx);

        cx.dispatch_action(SendSelectionToAgent);
        cx.run_until_parked();

        let typed = String::from_utf8(typed_into(&tab, cx).concat()).unwrap();
        assert!(
            typed.contains(
                "From an unsaved buffer, lines 2-3:\n```\ntwo\nthree\n```\n\
                 From an unsaved buffer, line 4:\n```\nou\n```\n"
            ),
            "{typed:?}"
        );
        assert!(!typed.contains('\r'), "left for the user to send");
    }

    #[gpui::test]
    async fn an_empty_or_masked_selection_sends_nothing_and_says_why(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        at_its_prompt(&tab, cx);
        let editor = open_editor("secret", &tab, cx);
        let workspace = tab.read_with(cx, |tab, _| tab.workspace().upgrade().unwrap());
        let said = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, _| workspace.notification_ids().len())
        };

        select(&editor, &[(3, 3)], cx);
        cx.dispatch_action(SendSelectionToAgent);
        cx.run_until_parked();
        assert_eq!(said(cx), 1);

        editor.update(cx, |editor, cx| editor.set_masked(true, cx));
        select(&editor, &[(0, 6)], cx);
        cx.dispatch_action(SendSelectionToAgent);
        cx.run_until_parked();
        assert!(typed_into(&tab, cx).is_empty());
    }

    /// The terminal wins over an editor: its selection is the one in sight of
    /// the focus.
    #[gpui::test]
    async fn the_focused_terminals_selection_is_sent(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        at_its_prompt(&tab, cx);
        let editor = open_editor("not this", &tab, cx);
        select(&editor, &[(0, 8)], cx);
        let (workspace, project) = tab.read_with(cx, |tab, _| {
            (tab.workspace().upgrade().unwrap(), tab.project().clone())
        });
        let view = cx.new_window_entity(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut terminal = terminal::TerminalBuilder::new_display_only(
                    Default::default(),
                    terminal::terminal_settings::AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    util::paths::PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx);
                terminal.write_output(b"error: it broke", cx);
                terminal
            });
            TerminalView::new(
                terminal,
                workspace.downgrade(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            window.focus(&view.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            view.terminal().update(cx, |terminal, cx| {
                terminal.select_all();
                terminal.sync(window, cx);
            });
        });

        cx.dispatch_action(SendSelectionToAgent);
        cx.run_until_parked();

        let typed = String::from_utf8(typed_into(&tab, cx).concat()).unwrap();
        assert!(
            typed.contains("From the terminal:\n```\nerror: it broke\n```\n"),
            "{typed:?}"
        );
        assert!(!typed.contains("not this"));
    }

    #[gpui::test]
    async fn the_editors_menu_offers_it_for_a_selection_only(cx: &mut TestAppContext) {
        let (tab, cx) = running_agent(true, cx).await;
        let editor = open_editor("some text", &tab, cx);
        let offered = |selected: (usize, usize), cx: &mut VisualTestContext| {
            select(&editor, &[selected], cx);
            editor.update_in(cx, |editor, window, cx| {
                editor.open_context_menu(&editor::actions::OpenContextMenu, window, cx);
            });
            cx.run_until_parked();
            editor.read_with(cx, |editor, cx| {
                editor
                    .mouse_context_menu_labels(cx)
                    .iter()
                    .any(|label| label == "Send Selection to Agent")
            })
        };
        assert!(offered((0, 4), cx));
        assert!(!offered((2, 2), cx));
    }
}
