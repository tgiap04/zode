//! One field over every open tab of every window, every worktree of the open
//! projects and the recent ones.

#[cfg(test)]
mod jump_palette_tests;
mod jump_rows;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fuzzy_nucleo::{Case, LengthPenalty, StringMatchCandidate, match_strings_async};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, DismissEvent, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, Window, actions,
};
use i18n::t;
use picker::{Picker, PickerDelegate};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, MultiWorkspace, MultiWorkspaceEvent, Workspace, WorkspaceDb};

use crate::jump_rows::{AgentState, Kind, Recent, Row, RowKey, collect, jump, note_use};

/// How often an open palette looks for tabs that opened, closed or changed.
const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

actions!(
    jump_palette,
    [
        /// Toggles the palette that goes to any tab, worktree or recent project.
        Toggle
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            JumpPalette::toggle(workspace, window, cx);
        });
        let Some(window) = window else {
            return;
        };
        cx.subscribe_in(
            &cx.entity(),
            window,
            |workspace, _, event: &workspace::Event, window, cx| {
                if matches!(event, workspace::Event::ActiveItemChanged)
                    && window.is_window_active()
                    && let Some(item) = workspace.active_item(cx)
                {
                    note_use(item.item_id(), cx);
                }
            },
        )
        .detach();
    })
    .detach();
    // The terminal panel's tabs are not the workspace's to report.
    cx.observe_new(|terminal: &mut TerminalView, window, cx| {
        let Some(window) = window else {
            return;
        };
        let focus_handle = terminal.focus_handle(cx);
        cx.on_focus_in(&focus_handle, window, |_, _, cx| {
            note_use(cx.entity_id(), cx);
        })
        .detach();
    })
    .detach();
    cx.observe_new(|_: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        cx.observe_window_activation(window, |multi_workspace, window, cx| {
            if window.is_window_active() {
                note_front(multi_workspace, cx);
            }
        })
        .detach();
        cx.subscribe(&cx.entity(), |multi_workspace, _, event, cx| {
            if matches!(event, MultiWorkspaceEvent::ActiveWorkspaceChanged { .. }) {
                note_front(multi_workspace, cx);
            }
        })
        .detach();
    })
    .detach();
}

fn note_front(multi_workspace: &MultiWorkspace, cx: &mut App) {
    if let Some(item) = multi_workspace.workspace().read(cx).active_item(cx) {
        note_use(item.item_id(), cx);
    }
}

pub struct JumpPalette {
    picker: Entity<Picker<JumpDelegate>>,
    recents: Vec<Recent>,
    _refresh: Task<()>,
    _load_recents: Task<()>,
    _dismiss: Subscription,
}

impl ModalView for JumpPalette {}

impl EventEmitter<DismissEvent> for JumpPalette {}

impl Focusable for JumpPalette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for JumpPalette {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("JumpPalette")
            .w(rems(44.))
            .child(self.picker.clone())
    }
}

impl JumpPalette {
    fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        if let Some(palette) = workspace.active_modal::<Self>(cx) {
            palette.update(cx, |palette, cx| {
                palette
                    .picker
                    .update(cx, |picker, cx| picker.cycle_selection(window, cx))
            });
            return;
        }
        let docked = workspace
            .panel::<TerminalPanel>(cx)
            .filter(|panel| panel.focus_handle(cx).contains_focused(window, cx))
            .and_then(|panel| {
                panel
                    .read(cx)
                    .panes()
                    .into_iter()
                    .find(|pane| pane.focus_handle(cx).contains_focused(window, cx))
                    .and_then(|pane| pane.read(cx).active_item())
            });
        let current = docked
            .or_else(|| workspace.active_item(cx))
            .map(|item| item.item_id());
        let database = WorkspaceDb::global(cx);
        let fs = workspace.app_state().fs.clone();
        workspace.toggle_modal(window, cx, |window, cx| {
            let delegate = JumpDelegate::new(current, window.window_handle());
            let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
            let _dismiss =
                cx.subscribe(&picker, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent));
            let origin = window.window_handle();
            // Not in the window's context: that would hold this window while
            // the list reads every window.
            let _refresh = cx.spawn(async move |this, cx| {
                loop {
                    let Ok(recents) = this.update(cx, |this: &mut Self, _| this.recents.clone())
                    else {
                        break;
                    };
                    let rows = cx.update(|cx| collect(&recents, cx));
                    let shown = cx.update_window(origin, |_, window, cx| {
                        this.update(cx, |this, cx| this.show(rows, window, cx))
                    });
                    if !matches!(shown, Ok(Ok(()))) {
                        break;
                    }
                    cx.background_executor().timer(REFRESH_INTERVAL).await;
                }
            });
            let _load_recents = cx.spawn(async move |this, cx| {
                let Some(recents) = database
                    .recent_project_workspaces(fs.as_ref())
                    .await
                    .log_err()
                else {
                    return;
                };
                let recents = workspace::resolve_worktree_workspaces(recents, fs.as_ref()).await;
                let recents = recents
                    .into_iter()
                    .map(|(id, location, paths, _)| Recent {
                        id,
                        location,
                        paths,
                    })
                    .collect();
                this.update(cx, |this: &mut Self, _| this.recents = recents)
                    .ok();
            });
            Self {
                picker,
                recents: Vec::new(),
                _refresh,
                _load_recents,
                _dismiss,
            }
        });
    }

    fn show(&mut self, rows: Vec<Row>, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.set_rows(rows) {
                picker.refresh(window, cx);
            }
        });
    }
}

struct Match {
    row: Arc<Row>,
    /// Byte positions of the matched characters in `Row::search_text`.
    positions: Vec<usize>,
}

struct JumpDelegate {
    rows: Arc<Vec<Arc<Row>>>,
    candidates: Arc<Vec<StringMatchCandidate>>,
    matches: Vec<Match>,
    selected_index: usize,
    /// The entry the selection is on, to find it again when the list changes.
    selected: Option<RowKey>,
    shown_query: String,
    loaded: bool,
    /// The tab in front when the palette opened: not the one to preselect.
    current: Option<EntityId>,
    origin: AnyWindowHandle,
    cancel: Arc<AtomicBool>,
}

impl JumpDelegate {
    fn new(current: Option<EntityId>, origin: AnyWindowHandle) -> Self {
        Self {
            rows: Arc::default(),
            candidates: Arc::default(),
            matches: Vec::new(),
            selected_index: 0,
            selected: None,
            shown_query: String::new(),
            loaded: false,
            current,
            origin,
            cancel: Arc::default(),
        }
    }

    /// Whether anything that is drawn changed.
    fn set_rows(&mut self, rows: Vec<Row>) -> bool {
        let same = self.loaded
            && rows.len() == self.rows.len()
            && rows
                .iter()
                .zip(self.rows.iter())
                .all(|(new, old)| new.looks_like(old));
        if same {
            return false;
        }
        self.loaded = true;
        self.candidates = Arc::new(
            rows.iter()
                .enumerate()
                .map(|(index, row)| StringMatchCandidate::new(index, &row.search_text()))
                .collect(),
        );
        self.rows = Arc::new(rows.into_iter().map(Arc::new).collect());
        true
    }

    fn show(&mut self, matches: Vec<Match>, query: String) {
        let typed_something_else = self.shown_query != query;
        self.matches = matches;
        self.shown_query = query;
        let kept = self.selected.as_ref().and_then(|selected| {
            self.matches
                .iter()
                .position(|found| found.row.key == *selected)
        });
        self.selected_index = if typed_something_else {
            self.first_choice()
        } else if let Some(kept) = kept {
            kept
        } else if self.selected.is_some() {
            self.selected_index
                .min(self.matches.len().saturating_sub(1))
        } else {
            self.first_choice()
        };
        self.remember_selection();
    }

    fn first_choice(&self) -> usize {
        if !self.shown_query.is_empty() {
            return 0;
        }
        self.matches
            .iter()
            .position(|found| Some(&found.row.key) != self.current.map(RowKey::Tab).as_ref())
            .unwrap_or(0)
    }

    fn remember_selection(&mut self) {
        self.selected = self
            .matches
            .get(self.selected_index)
            .map(|found| found.row.key.clone());
    }
}

impl PickerDelegate for JumpDelegate {
    type ListItem = ListItem;

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        t("Go to a tab, worktree or project…").into()
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        Some(
            if self.loaded {
                t("No matches")
            } else {
                t("Looking…")
            }
            .into(),
        )
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = index;
        self.remember_selection();
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let query = query.trim().to_string();
        if query.is_empty() {
            let everything = self
                .rows
                .iter()
                .map(|row| Match {
                    row: row.clone(),
                    positions: Vec::new(),
                })
                .collect();
            self.show(everything, query);
            return Task::ready(());
        }
        let rows = self.rows.clone();
        let candidates = self.candidates.clone();
        let cancel = self.cancel.clone();
        cx.spawn_in(window, async move |picker, cx| {
            let found = match_strings_async(
                candidates.as_slice(),
                &query,
                Case::smart_if_uppercase_in(&query),
                LengthPenalty::On,
                candidates.len(),
                &cancel,
                cx.background_executor().clone(),
            )
            .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let matches = found
                .into_iter()
                .filter_map(|found| {
                    Some(Match {
                        row: rows.get(found.candidate_id)?.clone(),
                        positions: found.positions,
                    })
                })
                .collect();
            picker
                .update(cx, |picker, cx| {
                    picker.delegate.show(matches, query);
                    cx.notify();
                })
                .ok();
        })
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(found) = self.matches.get(self.selected_index) else {
            return;
        };
        let target = found.row.target.clone();
        let origin = self.origin;
        cx.emit(DismissEvent);
        // After this window and its workspace are free again: the entry may be
        // in either.
        window.defer(cx, move |_, cx| {
            cx.defer(move |cx| jump(target, origin, cx));
        });
    }

    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let found = self.matches.get(index)?;
        let row = &found.row;
        let title_end = row.title.len();
        let project_start = title_end + 1;
        let branch_start = project_start + row.project.len() + 1;
        let within = |start: usize, length: usize| {
            found
                .positions
                .iter()
                .filter(|position| (start..start + length).contains(*position))
                .map(|position| position - start)
                .collect::<Vec<_>>()
        };
        let icon = match row.kind {
            Kind::Agent => IconName::Sparkle,
            Kind::Terminal => IconName::Terminal,
            Kind::Browser => IconName::ToolWeb,
            Kind::File => IconName::File,
            Kind::Tab => IconName::Tab,
            Kind::Worktree => IconName::GitWorktree,
            Kind::RecentProject => IconName::Folder,
        };
        let state = row.state.map(|state| {
            let color = match state {
                AgentState::WaitsForYou => Color::Warning,
                AgentState::Working => Color::Accent,
                AgentState::Done => Color::Success,
            };
            Label::new(state.label())
                .size(LabelSize::Small)
                .color(color)
        });
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(Icon::new(icon).color(Color::Muted))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .overflow_hidden()
                        .child(HighlightedLabel::new(
                            row.title.clone(),
                            within(0, title_end),
                        ))
                        .child(
                            HighlightedLabel::new(
                                row.project.clone(),
                                within(project_start, row.project.len()),
                            )
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        )
                        .when(!row.branch.is_empty(), |this| {
                            this.child(
                                HighlightedLabel::new(
                                    row.branch.clone(),
                                    within(branch_start, row.branch.len()),
                                )
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            )
                        }),
                )
                .end_slot(
                    h_flex().gap_2().children(state).child(
                        Label::new(row.kind.label())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
                ),
        )
    }
}
