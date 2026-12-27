use crate::session_history::{
    panel::{AgentHistoryPanel, CountState, Said},
    panel_style::{count_pill, session_chip},
    view::{self, Group},
};
use agent_sessions::{Fork, SessionSummary, Voice};
use gpui::{Anchor, AnyElement, Context, FontWeight, Window};
use i18n::{t, tr, tr_plural};
use std::path::PathBuf;
use ui::design_metrics::panel;
use ui::{
    ContextMenu, ContextMenuEntry, Disclosure, IconName, Indicator, PopoverMenu, PopoverMenuHandle,
    Tooltip, prelude::*,
};
use util::{ResultExt as _, paths::PathExt as _};

/// A section's header: disclosure, the agent's mark or the folder's, its name,
/// and total.
///
/// The glyph comes from `crate::agent_icon` rather than a match of its own — the
/// rail, the tab, the session row and this header must all draw the same mark,
/// and a fourth copy of the mapping is a fourth place to forget.
pub(crate) fn render_group(
    ix: usize,
    group: &Group,
    count: usize,
    collapsed: bool,
    cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    let (icon, name, folder) = match group {
        Group::Agent(agent) => (
            Some(Icon::new(crate::agent_icon(agent.builtin_agent_id()))),
            agent.label().to_string(),
            None,
        ),
        Group::Project(folder) => (
            Some(Icon::new(IconName::Folder)),
            view::project_name(folder),
            Some(folder.compact().to_string_lossy().into_owned()),
        ),
        Group::Day(day) => (
            None,
            view::day_label(*day, view::day_of(std::time::SystemTime::now())),
            None,
        ),
    };
    let group = group.clone();
    list_slot().child(
        group_row(("agent-history-group", ix), cx)
            .debug_selector(move || format!("agent-history-group-row:{ix}"))
            .font_weight(FontWeight::SEMIBOLD)
            .child(Disclosure::new(
                ("agent-history-group-toggle", ix),
                !collapsed,
            ))
            .children(icon.map(|icon| icon.size(IconSize::Small)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .child(Label::new(name).single_line())
                    .children(folder.map(|folder| {
                        Label::new(folder)
                            .size(LabelSize::Caption)
                            .color(Color::Muted)
                            .single_line()
                            .truncate()
                    })),
            )
            .child(count_pill(count, cx))
            .on_click(cx.listener(move |this, _, _window, cx| {
                if !this.collapsed.remove(&group) {
                    this.collapsed.insert(group.clone());
                }
                cx.notify();
            })),
    )
}

/// The row an agent is drawn on: 30 high, rounded, hover raised, set in from the
/// panel's edge so the hover fill does not touch it.
fn group_row(id: (&'static str, usize), cx: &App) -> gpui::Stateful<Div> {
    let hover = cx.theme().colors().ghost_element_hover;
    h_flex()
        .id(id)
        .w_full()
        .h(rems_from_px(panel::GROUP_ROW_HEIGHT))
        .px(rems_from_px(panel::GROUP_ROW_PADDING_X))
        .gap(rems_from_px(panel::GROUP_ROW_GAP))
        .rounded(px(panel::GROUP_ROW_RADIUS))
        .hover(move |style| style.bg(hover))
}

/// One list row's slot in the panel: inset from both edges, with the gap the
/// design leaves between rows.
fn list_slot() -> Div {
    div()
        .w_full()
        .px(rems_from_px(panel::LIST_INSET))
        .pb(px(panel::LIST_ROW_GAP))
}

/// One session: what it was, who ran it, and what can be done with it.
pub(crate) fn render_session(
    ix: usize,
    session: &SessionSummary,
    snippet: Option<SharedString>,
    open: bool,
    panel: &mut AgentHistoryPanel,
    cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let expanded = panel.expanded_rows.contains(&session.id);
    let alive = panel.cwd_alive(&session.cwd);
    let controls = resume_controls(alive, panel.can_fork(session));
    let every_project = panel.lists_every_project(cx);
    let can_reveal = panel.can_reveal(cx);
    let roots = panel.project_roots(cx);
    let menu_handle = panel.menu_handle(&session.id);
    let account = panel.account_label(session);
    let title = crate::SessionNames::try_global(cx)
        .and_then(|names| names.read(cx).name(&session.id).cloned())
        .unwrap_or_else(|| session.title.clone().into());

    let card_border = colors.border_selected;
    let card_hover_border = ui::brand_border_hover(cx);
    let card_fill = colors.element_background;

    list_slot().pt(px(panel::SESSION_CARD_TOP_MARGIN)).child(
        v_flex()
            .id(("agent-history-session", ix))
            .debug_selector(move || format!("agent-history-row:{ix}"))
            .group(row_group(ix))
            .w_full()
            .px(rems_from_px(panel::SESSION_CARD_PADDING_X))
            .py(rems_from_px(panel::SESSION_CARD_PADDING_Y))
            .gap(rems_from_px(panel::SESSION_CARD_GAP))
            .rounded(px(panel::SESSION_CARD_RADIUS))
            .border_1()
            .border_color(card_border)
            .bg(card_fill)
            .hover(move |style| style.border_color(card_hover_border))
            .child(
                h_flex()
                    .w_full()
                    .gap(rems_from_px(panel::GROUP_ROW_GAP))
                    .child(
                        // Lit and ringed while a tab has this session open, an
                        // off dot otherwise.
                        if open {
                            Indicator::dot().color(Color::Success).glow()
                        } else {
                            Indicator::dot().color(Color::Disabled)
                        },
                    )
                    .child(
                        div().flex_1().overflow_hidden().child(
                            Label::new(title)
                                .single_line()
                                .weight(FontWeight::SEMIBOLD)
                                .color(Color::Default),
                        ),
                    )
                    .child(render_controls(
                        ix,
                        session,
                        open,
                        controls,
                        alive && can_reveal,
                        can_reveal,
                        expanded,
                        menu_handle,
                        cx,
                    )),
            )
            .child(render_preview(session, expanded))
            .children(snippet.map(|snippet| render_snippet(ix, snippet)))
            .child(render_facts(session, panel, cx))
            .children(every_project.then(|| render_project(session)))
            .child(render_badges(
                session,
                &roots,
                alive,
                every_project,
                open,
                account,
                cx,
            ))
            .children(
                panel
                    .excerpts
                    .get(&session.id)
                    .map(|said| render_excerpt(ix, said)),
            )
            .children(expanded.then(|| render_details(session, cx)))
            .on_click(cx.listener({
                let session = session.clone();
                move |this, _, _window, cx| this.toggle_row(&session, cx)
            })),
    )
}

fn row_group(ix: usize) -> SharedString {
    SharedString::from(format!("agent-history-row-{ix}"))
}

/// Whether a row's two resume controls are on, and what each one's tooltip
/// says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResumeControls {
    pub(crate) resume: bool,
    pub(crate) resume_tooltip: &'static str,
    pub(crate) fork: bool,
    pub(crate) fork_tooltip: &'static str,
}

/// Two reasons a control can be off, and its tooltip names the one that
/// applies, in the order they are checked: a dead directory first, then an
/// agent with no fork. For a remote project `alive` is the remote host's
/// answer about the directory, never this machine's.
pub(crate) fn resume_controls(alive: bool, can_fork: bool) -> ResumeControls {
    ResumeControls {
        resume: alive,
        resume_tooltip: if alive {
            t("Resume in Worktree")
        } else {
            t("Resume in Worktree — the directory is gone")
        },
        fork: alive && can_fork,
        fork_tooltip: match (alive, can_fork) {
            (true, true) => t("Continue in New Session…"),
            (false, _) => t("Continue in New Session — the directory is gone"),
            (true, false) => t("Continue in New Session — this agent does not support forking"),
        },
    }
}

/// The hover toolbar, the menu behind the ellipsis, and the disclosure that
/// stays visible to say the row opens.
fn render_controls(
    ix: usize,
    session: &SessionSummary,
    open: bool,
    controls: ResumeControls,
    can_open_directory: bool,
    can_reveal: bool,
    expanded: bool,
    menu_handle: PopoverMenuHandle<ContextMenu>,
    cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    let group = row_group(ix);
    h_flex()
        .flex_none()
        .gap_0p5()
        .children(open.then(|| {
            // Wrapped only so a test can find the button's bounds and click it.
            div()
                .debug_selector(move || format!("agent-history-go-to-tab:{ix}"))
                .child(
                    IconButton::new(("go-to-tab", ix), IconName::ArrowUpRight)
                        .icon_size(IconSize::Small)
                        .visible_on_hover(group.clone())
                        .tooltip(Tooltip::text(t("Go to Tab")))
                        .on_click(cx.listener({
                            let agent = project::AgentId::new(session.agent.builtin_agent_id());
                            let id = session.id.clone();
                            move |_, _, window, cx| {
                                let agent = agent.clone();
                                let id = id.clone();
                                // Deferred: this handler runs with the panel leased,
                                // and bringing a workspace forward reads the panel
                                // back through the dock that holds it.
                                window.defer(cx, move |window, cx| {
                                    // The tab may have closed since the row was drawn.
                                    if let Some(view) = crate::agent_tabs::open_tab(&agent, &id, cx)
                                    {
                                        crate::agent_tabs::go_to_tab(&view, window, cx);
                                    }
                                });
                            }
                        })),
                )
        }))
        .child(
            IconButton::new(("resume", ix), IconName::PlayFilled)
                .icon_size(IconSize::Small)
                .disabled(!controls.resume)
                .visible_on_hover(group.clone())
                .tooltip(move |_window, cx| Tooltip::simple(controls.resume_tooltip, cx))
                .on_click(cx.listener({
                    let session = session.clone();
                    move |this, _, window, cx| {
                        this.resume(&session, Fork::Continue, window, cx);
                    }
                })),
        )
        .child(
            IconButton::new(("fork", ix), IconName::Plus)
                .icon_size(IconSize::Small)
                .disabled(!controls.fork)
                .visible_on_hover(group.clone())
                .tooltip(move |_window, cx| Tooltip::simple(controls.fork_tooltip, cx))
                .on_click(cx.listener({
                    let session = session.clone();
                    move |this, _, window, cx| {
                        this.resume(&session, Fork::New, window, cx);
                    }
                })),
        )
        .child(
            // Wrapped only so a test can find the trigger's bounds and click it;
            // `IconButton` has no probe of its own.
            div()
                .debug_selector(move || format!("agent-history-menu:{ix}"))
                .child(render_menu(
                    ix,
                    session,
                    controls,
                    can_open_directory,
                    can_reveal,
                    menu_handle,
                    group,
                    cx,
                )),
        )
        // A click on this reaches the row's own handler, which is the toggle: the
        // disclosure only has to be there to show the state, and to be a target.
        .child(Disclosure::new(("agent-history-expand", ix), expanded))
}

/// The ellipsis menu.
///
/// `PopoverMenu` opens it on a **left** click, which is the only way anyone tries
/// to open an ellipsis. `right_click_menu` here left the button silent: with no
/// `on_click` on the trigger, `ButtonLike` never calls `stop_propagation`
/// (`button_like.rs:766`), so the click bubbled to the row and toggled its
/// expansion instead. One wrapper, two symptoms.
///
/// The menu itself is a `ContextMenu` rather than a view of our own: a bespoke
/// view behind `PopoverMenu` gets neither a background nor dismissal on an
/// outside click, both of which `ContextMenu` handles itself.
///
/// Entries that cannot work are drawn disabled rather than left out, so the menu
/// has the same shape every time and says why a thing is unavailable.
fn render_menu(
    ix: usize,
    session: &SessionSummary,
    controls: ResumeControls,
    can_open_directory: bool,
    can_reveal: bool,
    menu_handle: PopoverMenuHandle<ContextMenu>,
    group: SharedString,
    cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    // Weak: the handle that stores this menu's builder is a field of the panel,
    // so a strong handle captured here would have the panel own itself.
    let panel = cx.weak_entity();
    let session = session.clone();
    // Hovering the row is what reveals the trigger, and opening the menu moves
    // the pointer off the row. Without the exception the trigger would vanish
    // out from under the menu it just opened.
    let menu_open = menu_handle.is_deployed();
    let can_skip_prompts =
        crate::agent_view::agent_can_skip_prompts(session.agent.builtin_agent_id());
    PopoverMenu::new(("agent-history-menu", ix))
        .with_handle(menu_handle)
        .menu(move |window, cx| {
            let panel = panel.clone();
            let session = session.clone();
            Some(ContextMenu::build(
                window,
                cx,
                move |mut menu, _window, _cx| {
                    let has_log = session.log_path.is_some();
                    let can_delete = super::actions::session_offers_delete(&session);
                    // Every entry runs against the panel entity, deferred past this
                    // click by `WeakEntity::update` — the panel is not leased here,
                    // but the handler runs later and must not assume it still is,
                    // or that it still exists.
                    let add = |menu: ContextMenu,
                               label: &'static str,
                               icon: IconName,
                               enabled: bool,
                               action: fn(
                        &mut AgentHistoryPanel,
                        &SessionSummary,
                        &mut Window,
                        &mut Context<AgentHistoryPanel>,
                    )| {
                        let panel = panel.clone();
                        let session = session.clone();
                        menu.item(
                            ContextMenuEntry::new(label)
                                .icon(icon)
                                .disabled(!enabled)
                                .handler(move |window, cx| {
                                    panel
                                        .update(cx, |panel, cx| action(panel, &session, window, cx))
                                        .log_err();
                                }),
                        )
                    };

                    menu = add(
                        menu,
                        t("Resume in Worktree"),
                        IconName::PlayFilled,
                        controls.resume,
                        |panel, session, window, cx| {
                            panel.resume(session, Fork::Continue, window, cx)
                        },
                    );
                    if can_skip_prompts {
                        menu = add(
                            menu,
                            t("Resume Without Permission Prompts"),
                            IconName::PlayFilled,
                            controls.resume,
                            |panel, session, window, cx| {
                                panel.resume_without_prompts(session, window, cx)
                            },
                        );
                    }
                    menu = add(
                        menu,
                        t("Continue in New Session…"),
                        IconName::Plus,
                        controls.fork,
                        |panel, session, window, cx| panel.resume(session, Fork::New, window, cx),
                    );
                    let handoff_panel = panel.clone();
                    let handoff_session = session.clone();
                    // Each of the three carries the session on, or is a line to
                    // paste that would: none of it may happen in another folder
                    // than the session's own.
                    if !controls.resume {
                        menu = menu.item(
                            ContextMenuEntry::new(t("Continue in Another Agent")).disabled(true),
                        );
                    } else {
                        menu =
                            menu.submenu(t("Continue in Another Agent"), move |mut menu, _, _| {
                                for agent in project::offered_agents() {
                                    let panel = handoff_panel.clone();
                                    let session = handoff_session.clone();
                                    let id = agent.id;
                                    menu =
                                        menu.entry(agent.display_name, None, move |window, cx| {
                                            panel
                                                .update(cx, |panel, cx| {
                                                    panel
                                                        .continue_in_agent(&session, id, window, cx)
                                                })
                                                .log_err();
                                        });
                                }
                                menu
                            });
                    }
                    menu = add(
                        menu,
                        t("Copy Resume Command"),
                        IconName::Copy,
                        controls.resume,
                        |panel, session, _window, cx| panel.copy_resume_command(session, cx),
                    );
                    menu = menu.separator();
                    menu = add(
                        menu,
                        t("Open Log"),
                        IconName::FileCode,
                        has_log,
                        |panel, session, window, cx| panel.open_log(session, window, cx),
                    );
                    menu = add(
                        menu,
                        t("Reveal Log"),
                        IconName::Folder,
                        has_log && can_reveal,
                        |panel, session, _window, cx| panel.reveal_log(session, cx),
                    );
                    menu = add(
                        menu,
                        t("Open Working Directory"),
                        IconName::Folder,
                        can_open_directory,
                        |panel, session, _window, cx| panel.open_working_directory(session, cx),
                    );
                    menu = menu.separator();
                    menu = add(
                        menu,
                        t("Copy Session ID"),
                        IconName::Copy,
                        true,
                        |panel, session, _window, cx| panel.copy(session.id.to_string(), cx),
                    );
                    menu = add(
                        menu,
                        t("Copy Log Path"),
                        IconName::Copy,
                        has_log,
                        |panel, session, _window, cx| {
                            if let Some(path) = &session.log_path {
                                panel.copy(path.display().to_string(), cx);
                            }
                        },
                    );
                    menu = menu.separator();
                    add(
                        menu,
                        t("Delete"),
                        IconName::Trash,
                        can_delete,
                        |panel, session, window, cx| panel.delete(session, window, cx),
                    )
                },
            ))
        })
        // Docked right, the ellipsis sits at the panel's right edge: drop the menu
        // below it and let it grow leftwards, into the window rather than off it.
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .trigger(
            IconButton::new(("agent-history-menu-trigger", ix), IconName::Ellipsis)
                .icon_size(IconSize::Small)
                .when(!menu_open, |button| button.visible_on_hover(group))
                .tooltip(Tooltip::text(t("More…"))),
        )
}

/// Two lines of the 12px preview at its 1.5 line height.
const SESSION_PREVIEW_CLAMP: f32 = 36.;

fn render_preview(session: &SessionSummary, expanded: bool) -> impl IntoElement {
    let speaker = session
        .preview_speaker
        .map(|speaker| format!("{}: ", speaker.label()))
        .unwrap_or_default();
    div()
        .w_full()
        .line_height(relative(panel::SESSION_PREVIEW_LINE_HEIGHT))
        .child(
            Label::new(format!("{speaker}{}", session.preview))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        // Two lines' worth of the last message, and the whole thing once the row
        // is expanded: two 12px lines at 1.5, so a third line cannot peek in
        // under them.
        .when(!expanded, |this| {
            this.max_h(px(SESSION_PREVIEW_CLAMP)).overflow_hidden()
        })
}

/// Where the conversation mentions the query, for a session the search found
/// inside rather than by its row. One line: the row already spends two on its
/// preview.
fn render_snippet(ix: usize, snippet: SharedString) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_1()
        .debug_selector(move || format!("agent-history-snippet:{ix}"))
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::XSmall)
                .color(Color::Accent),
        )
        .child(
            div().flex_1().min_w_0().overflow_hidden().child(
                Label::new(snippet)
                    .size(LabelSize::Small)
                    .color(Color::Default)
                    .single_line()
                    .truncate(),
            ),
        )
}

/// The last things said, for a row that is open. Plain text: what is in a
/// transcript is shown, never acted on.
fn render_excerpt(ix: usize, said: &Said) -> impl IntoElement {
    let lines = v_flex()
        .w_full()
        .gap_1()
        .debug_selector(move || format!("agent-history-excerpt:{ix}"));
    let muted = |text: &'static str| {
        Label::new(text)
            .size(LabelSize::Caption)
            .color(Color::Muted)
    };
    match said {
        Said::Reading { .. } => lines.child(muted(t("Reading the conversation…"))),
        Said::Read(said) if said.is_empty() => {
            lines.child(muted(t("This agent keeps no conversation to show")))
        }
        Said::Read(said) => lines.children(said.iter().map(|utterance| {
            v_flex()
                .w_full()
                .child(muted(speaker(utterance.voice)))
                .child(Label::new(utterance.text.clone()).size(LabelSize::Small))
        })),
    }
}

pub(crate) fn speaker(voice: Voice) -> &'static str {
    match voice {
        Voice::User => t("You"),
        Voice::Agent => t("Agent"),
        Voice::Tool => t("Did"),
    }
}

/// Agent, message counts, when, and which model — the row of secondary facts.
fn render_facts(session: &SessionSummary, panel: &AgentHistoryPanel, cx: &App) -> impl IntoElement {
    let counts = panel.counts.get(&session.id).copied();
    let messages = match counts {
        // `…` while the scan runs. A zero here would read as an empty session.
        Some(CountState::Pending) | None => Some(t("… msgs").to_string()),
        Some(CountState::Ready(counts)) => counts
            .messages
            .map(|messages| tr!("{count} msgs", count = messages)),
    };
    let subagents = match counts {
        Some(CountState::Ready(counts)) if counts.subagents > 0 => Some(tr_plural!(
            counts.subagents,
            "{count} subagent",
            "{count} subagents"
        )),
        _ => None,
    };
    // Relative ("15 minutes ago"), in the reader's own timezone.
    let when = time_format::format_localized_timestamp(
        time::OffsetDateTime::from(session.updated_at),
        time::OffsetDateTime::now_utc(),
        time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC),
        time_format::TimestampFormat::Relative,
    );

    let mut facts: Vec<AnyElement> = vec![fact(session.agent.label())];
    facts.extend(messages.map(fact));
    facts.extend(subagents.map(fact));
    facts.push(fact(when));
    facts.extend(session.model.clone().map(|model| {
        Label::new(model)
            .size(LabelSize::Caption)
            .color(Color::Muted)
            .buffer_font(cx)
            .into_any_element()
    }));
    let mut line = h_flex().w_full().gap_1().flex_wrap();
    for (index, element) in facts.into_iter().enumerate() {
        if index > 0 {
            line = line.child(
                Label::new("\u{b7}")
                    .size(LabelSize::Caption)
                    .color(Color::Muted),
            );
        }
        line = line.child(element);
    }
    line
}

/// One fact of the line under a session: 11.5px, muted.
fn fact(text: impl Into<SharedString>) -> AnyElement {
    Label::new(text)
        .size(LabelSize::Caption)
        .color(Color::Muted)
        .into_any_element()
}

/// Which project a session is of, by name and folder, for a list that holds
/// every project's.
fn render_project(session: &SessionSummary) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .overflow_hidden()
        .child(Label::new(view::project_name(&session.cwd)).size(LabelSize::Caption))
        .child(
            Label::new(session.cwd.compact().to_string_lossy().into_owned())
                .size(LabelSize::Caption)
                .color(Color::Muted)
                .single_line()
                .truncate(),
        )
}

/// Which worktree this session belongs to, and which branch it was on.
fn render_badges(
    session: &SessionSummary,
    roots: &[PathBuf],
    alive: bool,
    every_project: bool,
    open: bool,
    account: Option<SharedString>,
    cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    let worktree = if !alive {
        let label = if every_project {
            t("Folder is gone")
        } else {
            t("Unavailable worktree")
        };
        Some((label, Some(Color::Warning)))
    } else if session.is_within(roots) {
        Some((t("Current worktree"), None))
    } else {
        None
    };
    h_flex()
        .w_full()
        .gap_1p5()
        .flex_wrap()
        .children(open.then(|| session_chip(t("Open"), None, true, None, cx)))
        .children(worktree.map(|(label, colour)| session_chip(label, None, false, colour, cx)))
        .children(account.map(|label| session_chip(label, None, false, None, cx)))
        .children(
            session
                .branch
                .clone()
                .map(|branch| session_chip(branch, Some(IconName::GitBranch), false, None, cx)),
        )
}

/// The expanded half of a row: everything a person needs to identify a session
/// precisely, rather than approximately.
fn render_details(
    session: &SessionSummary,
    _cx: &mut Context<AgentHistoryPanel>,
) -> impl IntoElement {
    let mut lines = vec![tr!("Session {id}", id = session.id)];
    lines.push(tr!("Directory {cwd}", cwd = session.cwd.display()));
    if let Some(log) = &session.log_path {
        lines.push(tr!(
            "Log {log} ({size})",
            log = log.display(),
            size = crate::session_history::actions::format_bytes(session.log_bytes)
        ));
    }
    v_flex().w_full().gap_0p5().children(
        lines
            .into_iter()
            .map(|line| Label::new(line).size(LabelSize::XSmall).color(Color::Muted)),
    )
}
