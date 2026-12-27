use crate::session_history::{
    panel::{AgentHistoryPanel, PANEL_GROUP},
    row,
    view::{self, Group, Listing},
};
use agent_sessions::{AgentKind, SessionSummary};
use collections::{HashMap, HashSet};
use gpui::{Context, Focusable as _, Window};
use i18n::t;
use ui::design_metrics::panel;
use ui::{FieldColors, ScrollAxes, Scrollbars, Tooltip, WithScrollbar as _, prelude::*};

/// One line of the list: a heading, or one of the sessions under it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    /// An agent, a project or a day, and how many sessions are under it.
    Group {
        group: Group,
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
/// 1. **Only what `listing` keeps.** Unless every project is shown, a session
///    belongs if it ran inside one of its roots — the worktrees of the workspace
///    this panel belongs to. Switching project therefore switches the list,
///    because a different workspace has different roots.
/// 2. **Grouped**, by agent within one project, and by project or by day across
///    all of them.
/// 3. **Newest first at both levels** — a group is as recent as its most
///    recent session. Under a query, the sessions whose row matches come before
///    those found only inside their conversation (`transcript_hits`).
///
/// A group with nothing to show gets no header: an empty section is a row that
/// costs space and answers nothing.
///
/// Kept a free function over plain data so the rules can be tested without a
/// window, which is the only way to test them honestly.
pub(crate) fn rows(
    sessions: &[SessionSummary],
    names: Option<&crate::SessionNames>,
    listing: &Listing,
    query: &str,
    collapsed: &HashSet<Group>,
    transcript_hits: &TranscriptHits,
) -> Vec<Row> {
    let query = query.trim().to_lowercase();

    // The groups stay in the order they are first seen: `sessions` arrives
    // newest first, so that order *is* newest-first order. Each keeps its row
    // matches and its matches found inside apart, so the first can lead.
    let mut groups: Vec<(Group, Vec<Row>, Vec<Row>)> = Vec::new();
    let mut positions: HashMap<Group, usize> = HashMap::default();
    for session in sessions {
        if !listing.keeps(session) {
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
        let group = listing.group_of(session);
        let index = *positions.entry(group.clone()).or_insert_with(|| {
            groups.push((group, Vec::new(), Vec::new()));
            groups.len() - 1
        });
        let Some((_, row_matches, inside_matches)) = groups.get_mut(index) else {
            continue;
        };
        if by_row {
            row_matches.push(row);
        } else {
            inside_matches.push(row);
        }
    }

    let mut out = Vec::new();
    for (group, row_matches, inside_matches) in groups {
        let collapsed = collapsed.contains(&group);
        out.push(Row::Group {
            group,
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
/// Different nothings, and telling them apart is the whole value of the
/// element: no project open, nothing matched, a host that could not be asked,
/// or genuinely no history.
pub(crate) fn empty_message(
    listing: &Listing,
    query: &str,
    loading: bool,
    searching: bool,
    error: Option<&SharedString>,
) -> SharedString {
    if !listing.scope.every_project && listing.roots.is_empty() {
        t("Open a project to see its agent sessions").into()
    } else if !query.trim().is_empty() && searching {
        t("Searching conversations…").into()
    } else if !query.trim().is_empty() {
        t("No sessions match").into()
    } else if loading {
        t("Reading sessions…").into()
    } else if let Some(error) = error {
        error.clone()
    } else if !listing.filters.is_empty() {
        t("No sessions match these filters").into()
    } else if listing.scope.every_project {
        t("No agent sessions on this computer yet").into()
    } else {
        t("No agent sessions for this project yet").into()
    }
}

impl Render for AgentHistoryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (background, border) = {
            let colors = cx.theme().colors();
            (colors.panel_background, colors.border)
        };
        let listing = self.listing(cx);
        // Memory only. `deletion` reaches the filesystem for two of the four
        // providers -- Codex and Copilot canonicalize in `contains` -- and this
        // runs every frame, so deriving the button's state
        // from a real delete plan would put a canonicalize syscall per session
        // into the render path.
        let has_project_sessions =
            crate::session_history::actions::sessions_in_project(self.sessions(cx), &listing.roots)
                .next()
                .is_some();
        let query = self.query(cx);
        let names = crate::SessionNames::try_global(cx);
        let rows = rows(
            self.sessions(cx),
            names.as_ref().map(|names| names.read(cx)),
            &listing,
            &query,
            &self.collapsed,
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
            .child(self.render_view_bar(&listing, cx))
            .child(if rows.is_empty() {
                self.render_empty(&listing, &query, cx).into_any_element()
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
                    .tooltip(|_window, cx| Tooltip::simple(t("Refresh"), cx))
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
                                Tooltip::simple(t("Delete all sessions for this project"), cx)
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.delete_all(window, cx)),
                            ),
                    ),
            )
    }

    fn render_empty(
        &self,
        listing: &Listing,
        query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let message = empty_message(
            listing,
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
                        Row::Group {
                            group,
                            count,
                            collapsed,
                        } => {
                            row::render_group(ix, group, *count, *collapsed, cx).into_any_element()
                        }
                        Row::Session { session, snippet } => {
                            // Only rows the list actually renders pay for their
                            // numbers.
                            this.ensure_counts(session, cx);
                            let open = open.contains(&view::open_key(session));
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
    use crate::session_history::view::{Age, Filters, Grouping, Scope};
    use agent_sessions::{AgentKind, SessionSummary};
    use chrono::{Local, NaiveDate, TimeZone as _};
    use std::path::PathBuf;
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

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).expect("a day of December")
    }

    fn project(roots: &[PathBuf]) -> Listing {
        Listing {
            roots: roots.to_vec(),
            scope: Scope::default(),
            filters: Filters::default(),
            open: Default::default(),
            today: date(27),
        }
    }

    fn everywhere(grouping: Grouping) -> Listing {
        Listing {
            scope: Scope {
                every_project: true,
                grouping,
            },
            ..project(&[PathBuf::from("/w/zode")])
        }
    }

    fn listed(sessions: &[SessionSummary], roots: &[PathBuf], query: &str) -> Vec<Row> {
        listed_as(sessions, &project(roots), query)
    }

    fn listed_as(sessions: &[SessionSummary], listing: &Listing, query: &str) -> Vec<Row> {
        rows(
            sessions,
            None,
            listing,
            query,
            &HashSet::default(),
            &TranscriptHits::default(),
        )
    }

    /// Noon local time, so the day does not move with the time zone.
    fn on_day(mut session: SessionSummary, day: u32) -> SessionSummary {
        session.updated_at = Local
            .with_ymd_and_hms(2026, 12, day, 12, 0, 0)
            .single()
            .expect("noon exists")
            .into();
        session
    }

    fn groups(rows: &[Row]) -> Vec<(Group, usize)> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Group { group, count, .. } => Some((group.clone(), *count)),
                Row::Session { .. } => None,
            })
            .collect()
    }

    fn session_ids(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Session { session, .. } => Some(&*session.id),
                Row::Group { .. } => None,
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
        let other = listed_as(&all(), &project(&[PathBuf::from("/w/other")]), "");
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
            Row::Group {
                group: Group::Agent(AgentKind::Claude),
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

        assert_eq!(
            groups(&listed),
            vec![
                (Group::Agent(AgentKind::Claude), 2),
                (Group::Agent(AgentKind::Codex), 1),
                (Group::Agent(AgentKind::Copilot), 1),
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
        let mut collapsed = HashSet::default();
        collapsed.insert(Group::Agent(AgentKind::Claude));

        let listed = rows(
            &sessions,
            None,
            &project(&roots),
            "",
            &collapsed,
            &TranscriptHits::default(),
        );
        assert!(matches!(
            &listed[0],
            Row::Group {
                group: Group::Agent(AgentKind::Claude),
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
        assert_eq!(groups(&listed), vec![(Group::Agent(AgentKind::Claude), 1)]);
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
            listed(&all(), &roots, query)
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
                &project(&roots),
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
        let here = project(&[PathBuf::from("/w/zode")]);
        assert_eq!(
            super::empty_message(&here, "", false, false, Some(&out_of_date)),
            out_of_date
        );
        assert_eq!(
            super::empty_message(&here, "", false, false, None).as_ref(),
            "No agent sessions for this project yet"
        );
        assert_eq!(
            super::empty_message(&project(&[]), "", false, false, None).as_ref(),
            "Open a project to see its agent sessions"
        );
        assert_eq!(
            super::empty_message(&everywhere(Grouping::Day), "", false, false, None).as_ref(),
            "No agent sessions on this computer yet"
        );
        assert_eq!(
            super::empty_message(&here, "", true, false, Some(&out_of_date)).as_ref(),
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
        let listing = project(&roots);
        let listed = rows(&all(), None, &listing, "older", &HashSet::default(), &hits);
        assert_eq!(session_ids(&listed), vec!["d", "a"]);
        assert!(matches!(&listed[0], Row::Group { count: 2, .. }));
        let snippets: Vec<Option<&str>> = listed
            .iter()
            .filter_map(|row| match row {
                Row::Session { snippet, .. } => Some(snippet.as_ref().map(|s| s.as_ref())),
                Row::Group { .. } => None,
            })
            .collect();
        assert_eq!(snippets, vec![None, Some("…the relay…")]);

        let unfiltered = rows(&all(), None, &listing, "", &HashSet::default(), &hits);
        assert_eq!(
            session_ids(&unfiltered),
            vec!["a", "b", "d"],
            "with no query a hit neither reorders nor adds a row"
        );
    }

    #[test]
    fn an_empty_list_says_a_search_is_still_reading() {
        let here = project(&[PathBuf::from("/w/zode")]);
        assert_eq!(
            super::empty_message(&here, "relay", false, true, None).as_ref(),
            "Searching conversations…"
        );
        assert_eq!(
            super::empty_message(&here, "relay", false, false, None).as_ref(),
            "No sessions match"
        );
    }

    #[test]
    fn every_project_lists_every_folder_grouped_by_project() {
        let listed = listed_as(&all(), &everywhere(Grouping::Project), "");
        assert_eq!(
            groups(&listed),
            vec![
                (Group::Project("/w/zode".into()), 2),
                (Group::Project("/w/zode/crates/ui".into()), 1),
                (Group::Project("/w/other".into()), 1),
            ],
            "newest project first, each counting its own"
        );
        assert_eq!(session_ids(&listed), vec!["a", "d", "b", "c"]);
    }

    #[test]
    fn every_project_can_be_grouped_by_day() {
        let sessions = vec![
            on_day(session("today", "/w/zode", "one", 0), 27),
            on_day(session("elsewhere", "/w/other", "two", 0), 27),
            on_day(session("yesterday", "/w/zode", "three", 0), 26),
        ];
        let listed = listed_as(&sessions, &everywhere(Grouping::Day), "");
        assert_eq!(
            groups(&listed),
            vec![(Group::Day(date(27)), 2), (Group::Day(date(26)), 1)]
        );
        assert_eq!(view::day_label(date(27), date(27)), "Today");
        assert_eq!(view::day_label(date(26), date(27)), "Yesterday");
        assert_eq!(view::day_label(date(21), date(27)), "Monday, December 21");
    }

    #[test]
    fn the_filters_keep_by_agent_by_age_and_by_tab() {
        let sessions = vec![
            on_day(
                agent_session("codex", "/w/zode", "a", 0, AgentKind::Codex),
                27,
            ),
            on_day(session("week", "/w/zode", "b", 0), 21),
            on_day(session("month", "/w/zode", "c", 0), 20),
            session("old", "/w/zode", "d", 0),
        ];
        let kept = |filters: Filters, open: &[&str]| {
            let mut listing = project(&[PathBuf::from("/w/zode")]);
            listing.filters = filters;
            listing.open = open
                .iter()
                .map(|id| view::open_key(&session(id, "/w/zode", "", 0)))
                .collect();
            let mut ids: Vec<String> = session_ids(&listed_as(&sessions, &listing, ""))
                .into_iter()
                .map(str::to_string)
                .collect();
            ids.sort();
            ids
        };
        let by_age = |age| Filters {
            age: Some(age),
            ..Filters::default()
        };
        assert_eq!(kept(Filters::default(), &[]).len(), 4);
        assert_eq!(kept(by_age(Age::Today), &[]), vec!["codex"]);
        assert_eq!(kept(by_age(Age::Week), &[]), vec!["codex", "week"]);
        assert_eq!(
            kept(by_age(Age::Month), &[]),
            vec!["codex", "month", "week"]
        );
        assert_eq!(
            kept(
                Filters {
                    agent: Some(AgentKind::Codex),
                    ..Filters::default()
                },
                &[]
            ),
            vec!["codex"]
        );
        let in_a_tab = |wanted| Filters {
            in_a_tab: Some(wanted),
            ..Filters::default()
        };
        assert_eq!(kept(in_a_tab(true), &["week"]), vec!["week"]);
        assert_eq!(
            kept(in_a_tab(false), &["week"]),
            vec!["codex", "month", "old"]
        );
    }
}
