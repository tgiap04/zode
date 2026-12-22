use crate::session_history::{
    panel::{AgentHistoryPanel, PANEL_GROUP},
    row,
};
use agent_sessions::{AgentKind, SessionSummary};
use collections::{HashMap, HashSet};
use gpui::{Context, Focusable as _, Window};
use std::path::PathBuf;
use ui::design_metrics::panel;
use ui::{FieldColors, ScrollAxes, Scrollbars, Tooltip, WithScrollbar as _, prelude::*};

/// One line of the list: an agent, or one of its sessions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    /// An agent, and every session it has anywhere in this project.
    AgentGroup {
        agent: AgentKind,
        count: usize,
        collapsed: bool,
    },
    Session {
        session: SessionSummary,
        /// Where its conversation mentions the query, for a session found
        /// inside rather than by anything its row shows.
        snippet: Option<SharedString>,
    },
}

/// Sessions whose conversation mentions the query, keyed by agent and id, with
/// a snippet of where.
pub(crate) type TranscriptHits = HashMap<(AgentKind, std::sync::Arc<str>), SharedString>;

/// Turn the flat session list into the rows the panel draws.
///
/// Three rules, in order:
///
/// 1. **Only this project's sessions.** A session belongs if it ran inside one of
///    `roots` — the worktrees of the workspace this panel belongs to. Switching
///    project therefore switches the list, because a different workspace has
///    different roots.
/// 2. **Group by agent**, so the outermost thing the eye lands on is which tool
///    the conversation was with. Sessions from different directories of the
///    project share their agent's group; the expanded card still names the
///    directory.
/// 3. **Newest first at both levels** — an agent is as recent as its most
///    recent session. Under a query, the sessions whose row matches come before
///    those found only inside their conversation (`transcript_hits`).
///
/// An agent with nothing to show gets no header: an empty section is a row that
/// costs space and answers nothing.
///
/// Kept a free function over plain data so the rules can be tested without a
/// window, which is the only way to test them honestly.
pub(crate) fn rows(
    sessions: &[SessionSummary],
    names: Option<&crate::SessionNames>,
    roots: &[PathBuf],
    query: &str,
    collapsed_agents: &HashSet<AgentKind>,
    transcript_hits: &TranscriptHits,
) -> Vec<Row> {
    let query = query.trim().to_lowercase();

    // An insertion-ordered list rather than a map: `sessions` arrives newest
    // first, so first-seen order *is* newest-first order, and a map would throw
    // that away and need it sorted back. Each agent keeps its row matches and
    // its matches found inside apart, so the first can lead.
    let mut agents: Vec<(AgentKind, Vec<Row>, Vec<Row>)> = Vec::new();
    for session in sessions {
        if !session.is_within(roots) {
            continue;
        }
        let name = names.and_then(|names| names.name(&session.id));
        let (by_row, snippet) = if matches(session, name, &query) {
            (true, None)
        } else if query.is_empty() {
            continue;
        } else if let Some(snippet) = transcript_hits.get(&(session.agent, session.id.clone())) {
            (false, Some(snippet.clone()))
        } else {
            continue;
        };
        let row = Row::Session {
            session: session.clone(),
            snippet,
        };
        let index = match agents
            .iter()
            .position(|(agent, _, _)| *agent == session.agent)
        {
            Some(index) => index,
            None => {
                agents.push((session.agent, Vec::new(), Vec::new()));
                agents.len() - 1
            }
        };
        let (_, row_matches, inside_matches) = &mut agents[index];
        if by_row {
            row_matches.push(row);
        } else {
            inside_matches.push(row);
        }
    }

    let mut out = Vec::new();
    for (agent, row_matches, inside_matches) in agents {
        let collapsed = collapsed_agents.contains(&agent);
        out.push(Row::AgentGroup {
            agent,
            count: row_matches.len() + inside_matches.len(),
            collapsed,
        });
        if !collapsed {
            out.extend(row_matches);
            out.extend(inside_matches);
        }
    }
    out
}

/// Substring, case-insensitive, across everything the row shows as text.
///
/// Not fuzzy: the list is short and a fuzzy match that quietly reorders results
/// makes "why is that one still here" a harder question than it needs to be.
/// `query` is already trimmed and lowercased.
pub(crate) fn matches(session: &SessionSummary, name: Option<&SharedString>, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if name.is_some_and(|name| name.to_lowercase().contains(query)) {
        return true;
    }
    let haystacks = [
        session.title.to_lowercase(),
        session.preview.to_lowercase(),
        session.cwd.to_string_lossy().to_lowercase(),
        session.branch.clone().unwrap_or_default().to_lowercase(),
        session.model.clone().unwrap_or_default().to_lowercase(),
        session.agent.label().to_lowercase(),
    ];
    haystacks.iter().any(|haystack| haystack.contains(query))
}

/// One line of the footer that names a store the panel could not read.
pub(crate) fn unavailable_line(agent: &str, reason: &str) -> String {
    format!("{} \u{b7} {reason}", agent.to_lowercase())
}

/// What an empty list says.
///
/// Four different nothings, and telling them apart is the whole value of the
/// element: no project open, nothing matched, a host that could not be asked,
/// or genuinely no history.
pub(crate) fn empty_message(
    no_roots: bool,
    query: &str,
    loading: bool,
    searching: bool,
    error: Option<&SharedString>,
) -> SharedString {
    if no_roots {
        "Open a project to see its agent sessions".into()
    } else if !query.trim().is_empty() && searching {
        "Searching conversations…".into()
    } else if !query.trim().is_empty() {
        "No sessions match".into()
    } else if loading {
        "Reading sessions…".into()
    } else if let Some(error) = error {
        error.clone()
    } else {
        "No agent sessions for this project yet".into()
    }
}

impl Render for AgentHistoryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (background, border) = {
            let colors = cx.theme().colors();
            (colors.panel_background, colors.border)
        };
        let roots = self.project_roots(cx);
        // Memory only. `deletion` reaches the filesystem for two of the four
        // providers -- Codex and Copilot canonicalize in `contains` -- and this
        // runs every frame, so deriving the button's state
        // from a real delete plan would put a canonicalize syscall per session
        // into the render path.
        let has_project_sessions =
            crate::session_history::actions::sessions_in_project(self.sessions(cx), &roots)
                .next()
                .is_some();
        let query = self.query(cx);
        let names = crate::SessionNames::try_global(cx);
        let rows = rows(
            self.sessions(cx),
            names.as_ref().map(|names| names.read(cx)),
            &roots,
            &query,
            &self.collapsed_agents,
            &self.transcript_hits,
        );
        let unavailable = self.unavailable(cx);

        v_flex()
            .id("agent-history-panel")
            .debug_selector(|| "agent-history-panel".into())
            .group(PANEL_GROUP)
            .key_context("AgentHistory")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(background)
            .child(self.render_search(has_project_sessions, window, cx))
            .child(if rows.is_empty() {
                self.render_empty(&roots, &query, cx).into_any_element()
            } else {
                self.render_rows(rows, window, cx).into_any_element()
            })
            .children((!unavailable.is_empty()).then(|| {
                // Named, not hidden: half the feature is missing and the only
                // person who can fix it is the one reading this.
                v_flex()
                    .flex_none()
                    .px(rems_from_px(panel::UNAVAILABLE_PADDING_X))
                    .py(rems_from_px(panel::UNAVAILABLE_PADDING_Y))
                    .line_height(relative(panel::UNAVAILABLE_LINE_HEIGHT))
                    .border_t_1()
                    .border_color(border)
                    .children(unavailable.into_iter().map(|(agent, reason)| {
                        Label::new(unavailable_line(agent, &reason))
                            .size(LabelSize::Caption)
                            .color(Color::Muted)
                            .buffer_font(cx)
                    }))
            }))
    }
}

impl AgentHistoryPanel {
    fn render_search(
        &self,
        has_project_sessions: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let focused = self
            .filter_editor
            .focus_handle(cx)
            .contains_focused(window, cx);
        let field = FieldColors::resolve(focused, cx);
        let button_size = px(panel::SEARCH_BUTTON);
        let button_radius = px(panel::SEARCH_RADIUS);
        h_flex()
            .flex_none()
            .w_full()
            .p(rems_from_px(panel::SEARCH_PADDING))
            .gap(rems_from_px(panel::SEARCH_GAP))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "agent-history-search".into())
                    .h(rems_from_px(panel::SEARCH_HEIGHT))
                    .px(rems_from_px(panel::SEARCH_PADDING_X))
                    .gap_2()
                    .rounded(px(panel::SEARCH_RADIUS))
                    .border_1()
                    .border_color(field.border)
                    .bg(field.background)
                    .shadow(field.ring_shadow())
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().child(self.filter_editor.clone())),
            )
            .child(
                IconButton::new("agent-history-refresh", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .style(ButtonStyle::OutlinedCustom(border))
                    .fixed_size(button_size, button_radius)
                    .loading(self.loading)
                    .tooltip(|_window, cx| Tooltip::simple("Refresh", cx))
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh(cx))),
            )
            .child(
                // Wrapped because `IconButton` carries no
                // `debug_selector` of its own, and a control that
                // deletes everything should be reachable from a test.
                div()
                    .debug_selector(|| "agent-history-delete-all".into())
                    .child(
                        IconButton::new("agent-history-delete-all", IconName::Trash)
                            .icon_size(IconSize::Small)
                            .style(ButtonStyle::OutlinedCustom(border))
                            .fixed_size(button_size, button_radius)
                            // Disabled rather than hidden: a control
                            // that vanishes sends people hunting for a
                            // feature they used yesterday.
                            .disabled(self.loading || self.deleting || !has_project_sessions)
                            .loading(self.deleting)
                            .tooltip(|_window, cx| {
                                Tooltip::simple("Delete all sessions for this project", cx)
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.delete_all(window, cx)),
                            ),
                    ),
            )
    }

    fn render_empty(
        &self,
        roots: &[PathBuf],
        query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let message = empty_message(
            roots.is_empty(),
            query,
            self.loading,
            self.searching_transcripts,
            self.store.read(cx).error(),
        );
        v_flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_1()
            .child(
                Icon::new(IconName::Astroid)
                    .size(IconSize::XLarge)
                    .color(Color::Muted),
            )
            .child(Label::new(message).color(Color::Muted))
    }

    /// A variable-height list inside a column parent.
    ///
    /// Two things here are load-bearing and were each learned the hard way:
    ///
    /// - **`gpui::list`, not `uniform_list`.** A group header and a session row
    ///   are different heights. `uniform_list` measures its first item and spaces
    ///   every row by that, so a mixed list draws its rows on top of one another —
    ///   visible only on a painted frame.
    /// - **A column parent.** The list has no intrinsic height, and `flex_1` under
    ///   a row parent resolves to zero rows drawn with nothing to say so.
    fn render_rows(
        &mut self,
        rows: Vec<Row>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The state carries the row count across frames; resetting it whenever the
        // count changes is what keeps scroll position sane while the list is
        // filtered.
        if self.list_state.item_count() != rows.len() {
            self.list_state.reset(rows.len());
        }
        let rows = std::rc::Rc::new(rows);
        // Once per render rather than per row: the set reads every tab.
        let open = std::rc::Rc::new(crate::agent_tabs::open_sessions(cx));
        v_flex()
            .flex_1()
            .min_h_0()
            .debug_selector(|| "agent-history-list".into())
            .child(
                gpui::list(
                    self.list_state.clone(),
                    cx.processor(move |this, ix: usize, _window, cx| match &rows[ix] {
                        Row::AgentGroup {
                            agent,
                            count,
                            collapsed,
                        } => row::render_agent_group(ix, *agent, *count, *collapsed, cx)
                            .into_any_element(),
                        Row::Session { session, snippet } => {
                            // Only rows the list actually renders pay for their
                            // numbers.
                            this.ensure_counts(session, cx);
                            let open = open.contains(&(
                                project::AgentId::new(session.agent.builtin_agent_id()),
                                gpui::SharedString::from(session.id.to_string()),
                            ));
                            row::render_session(ix, session, snippet.clone(), open, this, cx)
                                .into_any_element()
                        }
                    }),
                )
                .size_full(),
            )
            .custom_scrollbars(Scrollbars::new(ScrollAxes::Vertical), window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_sessions::{AgentKind, SessionSummary};
    use std::{
        sync::Arc,
        time::{Duration, UNIX_EPOCH},
    };

    fn session(id: &str, cwd: &str, title: &str, secs: u64) -> SessionSummary {
        agent_session(id, cwd, title, secs, AgentKind::Claude)
    }

    fn agent_session(
        id: &str,
        cwd: &str,
        title: &str,
        secs: u64,
        agent: AgentKind,
    ) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent,
            title: title.to_string(),
            preview: format!("preview of {title}"),
            preview_speaker: None,
            cwd: PathBuf::from(cwd),
            branch: Some("main".into()),
            model: Some("claude-opus-5".into()),
            updated_at: UNIX_EPOCH + Duration::from_secs(secs),
            log_path: None,
            log_bytes: 0,
        }
    }

    /// Newest first, as `list_all` hands them over.
    fn all() -> Vec<SessionSummary> {
        vec![
            session("a", "/w/zode", "Newest here", 300),
            session("b", "/w/zode/crates/ui", "Deeper", 200),
            session("c", "/w/other", "Another project", 100),
            session("d", "/w/zode", "Older here", 50),
        ]
    }

    fn listed(sessions: &[SessionSummary], roots: &[PathBuf], query: &str) -> Vec<Row> {
        rows(
            sessions,
            None,
            roots,
            query,
            &HashSet::default(),
            &TranscriptHits::default(),
        )
    }

    fn session_ids(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Session { session, .. } => Some(&*session.id),
                Row::AgentGroup { .. } => None,
            })
            .collect()
    }

    #[test]
    fn only_sessions_of_the_open_project_are_listed() {
        let roots = vec![PathBuf::from("/w/zode")];
        let listed = listed(&all(), &roots, "");
        assert_eq!(
            session_ids(&listed),
            vec!["a", "b", "d"],
            "the other project's session must not appear, and sessions from \
             every directory of the project interleave newest first"
        );

        // The other project, opened instead, shows the other session — this is
        // what makes switching project switch the list.
        let other = rows(
            &all(),
            None,
            &[PathBuf::from("/w/other")],
            "",
            &HashSet::default(),
            &TranscriptHits::default(),
        );
        assert_eq!(session_ids(&other), vec!["c"]);
    }

    #[test]
    fn with_no_project_open_nothing_is_listed() {
        assert!(listed(&all(), &[], "").is_empty());
    }

    /// No row names a directory: a session sits directly under its agent,
    /// whichever directory of the project it ran in.
    #[test]
    fn sessions_sit_directly_under_their_agent() {
        let roots = vec![PathBuf::from("/w/zode")];
        let listed = listed(&all(), &roots, "");
        assert_eq!(listed.len(), 4, "one agent header and three sessions");
        assert!(matches!(
            &listed[0],
            Row::AgentGroup {
                agent: AgentKind::Claude,
                count: 3,
                collapsed: false,
            }
        ));
        assert!(
            listed[1..]
                .iter()
                .all(|row| matches!(row, Row::Session { .. })),
            "everything under the agent header is a session"
        );
    }

    /// Agents are the outer level, and an agent header counts every session
    /// underneath it.
    #[test]
    fn agents_are_the_outer_level_and_carry_the_total() {
        let roots = vec![PathBuf::from("/w/zode")];
        let sessions = vec![
            agent_session("a", "/w/zode", "Claude newest", 400, AgentKind::Claude),
            agent_session("b", "/w/zode/crates/ui", "Codex", 300, AgentKind::Codex),
            agent_session("c", "/w/zode", "Claude older", 200, AgentKind::Claude),
            agent_session("d", "/w/zode", "Copilot", 100, AgentKind::Copilot),
        ];
        let listed = listed(&sessions, &roots, "");

        let agents: Vec<(AgentKind, usize)> = listed
            .iter()
            .filter_map(|row| match row {
                Row::AgentGroup { agent, count, .. } => Some((*agent, *count)),
                Row::Session { .. } => None,
            })
            .collect();
        assert_eq!(
            agents,
            vec![
                (AgentKind::Claude, 2),
                (AgentKind::Codex, 1),
                (AgentKind::Copilot, 1),
            ],
            "newest-first between agents, and each total counts its whole subtree"
        );
        assert_eq!(
            session_ids(&listed),
            vec!["a", "c", "b", "d"],
            "each agent's sessions follow its header, newest first"
        );
    }

    #[test]
    fn a_collapsed_agent_hides_its_sessions() {
        let roots = vec![PathBuf::from("/w/zode")];
        let sessions = vec![
            agent_session("a", "/w/zode", "Claude", 400, AgentKind::Claude),
            agent_session(
                "b",
                "/w/zode/crates/ui",
                "Claude deeper",
                300,
                AgentKind::Claude,
            ),
            agent_session("c", "/w/zode", "Codex", 200, AgentKind::Codex),
        ];
        let mut agents = HashSet::default();
        agents.insert(AgentKind::Claude);

        let listed = rows(
            &sessions,
            None,
            &roots,
            "",
            &agents,
            &TranscriptHits::default(),
        );
        assert!(matches!(
            &listed[0],
            Row::AgentGroup {
                agent: AgentKind::Claude,
                collapsed: true,
                count: 2,
            }
        ));
        assert_eq!(
            session_ids(&listed),
            vec!["c"],
            "only Codex's session is left"
        );
    }

    /// A filter that empties an agent must take its header with it: a section
    /// that says "Codex 0" answers nothing and costs a row.
    #[test]
    fn an_agent_with_nothing_matching_gets_no_header() {
        let roots = vec![PathBuf::from("/w/zode")];
        let sessions = vec![
            agent_session("a", "/w/zode", "findable", 400, AgentKind::Claude),
            agent_session("b", "/w/zode", "invisible", 300, AgentKind::Codex),
        ];
        let listed = listed(&sessions, &roots, "findable");
        let agents: Vec<AgentKind> = listed
            .iter()
            .filter_map(|row| match row {
                Row::AgentGroup { agent, .. } => Some(*agent),
                Row::Session { .. } => None,
            })
            .collect();
        assert_eq!(agents, vec![AgentKind::Claude]);
    }

    /// The footer names a missing store the way the design writes it.
    #[test]
    fn an_unavailable_store_reads_as_its_lowercase_name_and_reason() {
        assert_eq!(
            unavailable_line("Codex", "no state_*.sqlite in ~/.codex"),
            "codex · no state_*.sqlite in ~/.codex"
        );
    }

    #[test]
    fn the_query_matches_every_field_the_row_shows() {
        let roots = vec![PathBuf::from("/w/zode")];
        let hits = |query: &str| {
            rows(
                &all(),
                None,
                &roots,
                query,
                &HashSet::default(),
                &TranscriptHits::default(),
            )
            .iter()
            .filter(|row| matches!(row, Row::Session { .. }))
            .count()
        };
        assert_eq!(hits("newest"), 1, "title");
        assert_eq!(hits("PREVIEW OF Deeper"), 1, "preview, case-insensitively");
        assert_eq!(hits("crates"), 1, "cwd");
        assert_eq!(hits("opus"), 3, "model");
        assert_eq!(hits("claude"), 3, "agent name");
        assert_eq!(hits("nothing at all"), 0);
    }

    /// A session renamed in a tab is found by that name, as well as by
    /// everything it was findable by before.
    #[test]
    fn the_query_matches_the_name_a_session_was_given() {
        let roots = vec![PathBuf::from("/w/zode")];
        let sessions = all();
        let id = sessions[0].id.to_string();
        let names = crate::SessionNames::for_test(&[(id.as_str(), "Release Checklist")]);
        let hits = |query: &str| {
            rows(
                &sessions,
                Some(&names),
                &roots,
                query,
                &HashSet::default(),
                &TranscriptHits::default(),
            )
            .iter()
            .filter(|row| matches!(row, Row::Session { .. }))
            .count()
        };
        assert_eq!(hits("release checklist"), 1);
        assert_eq!(hits("newest"), 1, "the transcript title still finds it");
    }

    /// A host that could not be asked is named in the empty list, in place of
    /// "no sessions yet" -- which would tell the reader there is nothing to
    /// find when there is, on a server that needs a reconnect.
    #[test]
    fn an_empty_list_names_a_host_that_could_not_be_asked() {
        let out_of_date: SharedString =
            project::agent_session_host::REMOTE_SESSIONS_OUT_OF_DATE.into();
        assert_eq!(
            super::empty_message(false, "", false, false, Some(&out_of_date)),
            out_of_date
        );
        assert_eq!(
            super::empty_message(false, "", false, false, None).as_ref(),
            "No agent sessions for this project yet"
        );
        assert_eq!(
            super::empty_message(false, "", true, false, Some(&out_of_date)).as_ref(),
            "Reading sessions…",
            "a sweep in flight is still said as one"
        );
    }

    /// A session found inside its conversation is listed with a snippet, after
    /// the sessions whose row matches, and only while there is a query.
    #[test]
    fn a_session_found_inside_follows_the_row_matches_with_its_snippet() {
        let roots = vec![PathBuf::from("/w/zode")];
        let mut hits = TranscriptHits::default();
        hits.insert((AgentKind::Claude, Arc::from("a")), "…the relay…".into());
        hits.insert((AgentKind::Claude, Arc::from("c")), "…elsewhere…".into());
        let listed = rows(&all(), None, &roots, "older", &HashSet::default(), &hits);
        assert_eq!(session_ids(&listed), vec!["d", "a"]);
        assert!(matches!(&listed[0], Row::AgentGroup { count: 2, .. }));
        let snippets: Vec<Option<&str>> = listed
            .iter()
            .filter_map(|row| match row {
                Row::Session { snippet, .. } => Some(snippet.as_ref().map(|s| s.as_ref())),
                Row::AgentGroup { .. } => None,
            })
            .collect();
        assert_eq!(snippets, vec![None, Some("…the relay…")]);

        let unfiltered = rows(&all(), None, &roots, "", &HashSet::default(), &hits);
        assert_eq!(
            session_ids(&unfiltered),
            vec!["a", "b", "d"],
            "with no query a hit neither reorders nor adds a row"
        );
    }

    #[test]
    fn an_empty_list_says_a_search_is_still_reading() {
        assert_eq!(
            super::empty_message(false, "relay", false, true, None).as_ref(),
            "Searching conversations…"
        );
        assert_eq!(
            super::empty_message(false, "relay", false, false, None).as_ref(),
            "No sessions match"
        );
    }
}
