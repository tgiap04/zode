use super::*;
use git_graph_core::{GraphData, LaneMetrics, LanePaint, panel_palette};
use gpui::{Bounds, Hsla};
use i18n::{t, tr};

/// The narrowest a subject is squeezed to beside its lanes before the rows grow wider than the
/// panel and the list scrolls sideways instead.
const MIN_SUBJECT_WIDTH: Pixels = px(120.);

/// Sideways room between the panel edge and a row's highlight, the design's list inset.
const ROW_INSET: Pixels = px(10.);
/// Corner radius of a row's highlight.
const ROW_RADIUS: Pixels = px(6.);
/// Space between a subject and the right end of its highlight.
const ROW_END_PADDING: Pixels = px(6.);

/// Lane colours: grey for the first branch, blue for the second, then the theme's accents.
fn graph_palette(cx: &App) -> Vec<Hsla> {
    let colors = cx.theme().colors();
    panel_palette(
        colors.text_muted,
        colors.text_accent,
        &cx.theme().accents().0,
    )
}

/// Present only once the Graph section has been expanded at least once. Absence is the laziness:
/// building this is what asks a repository for graph data, and asking is what starts the fetch.
pub(super) struct GraphSectionState {
    pub(super) graph_data: GraphData,
    /// "Auto" follows the checked-out branch; otherwise the section shows every ref.
    follows_head: bool,
    /// The log `graph_data` is built from. `None` until one is asked for, and while "Auto" has no
    /// branch to follow.
    log_source: Option<LogSource>,
    /// How many commits have already been fed to `graph_data`, so the stream can be appended
    /// rather than rebuilt from scratch on every batch.
    consumed_commits: usize,
    /// Read by the lane canvas to follow the list's scrolling, and by the panel's tests, which take
    /// `last_item_size` as the proof that the list was laid out with a height at all.
    pub(super) scroll_handle: UniformListScrollHandle,
}

/// What the section shows in place of, or above, its rows.
enum GraphStatus {
    Failed(SharedString),
    Empty,
    Loading,
    NoBranch,
}

impl GraphStatus {
    fn message(&self) -> SharedString {
        match self {
            Self::Failed(error) => tr!("Could not load the graph: {error}", error).into(),
            Self::Empty => t("No commits").into(),
            Self::Loading => t("Loading graph…").into(),
            Self::NoBranch => t("No branch checked out").into(),
        }
    }
}

impl GraphSectionState {
    fn is_auto(&self) -> bool {
        self.follows_head
    }

    /// Forgets the rows, so the next `ensure_graph_loaded` builds them again from the repository.
    fn reset(&mut self) {
        self.log_source = None;
        self.consumed_commits = 0;
        self.graph_data.clear();
    }
}

impl GitPanel {
    fn head_oid(&self, cx: &App) -> Option<git::Oid> {
        self.head_commit(cx)?.sha.parse().ok()
    }

    /// Only ever called from the expand path, the status updates and the invalidation, never from
    /// `render` — `Repository::graph_data` starts the fetch.
    pub(super) fn ensure_graph_loaded(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let color_count = graph_palette(cx).len();
        self.graph_section.get_or_insert_with(|| GraphSectionState {
            graph_data: GraphData::new(color_count),
            follows_head: true,
            log_source: None,
            consumed_commits: 0,
            scroll_handle: UniformListScrollHandle::new(),
        });
        let log_source = self.graph_log_source(cx);
        let Some(state) = self.graph_section.as_mut() else {
            return;
        };
        let Some(log_source) = log_source else {
            state.reset();
            return;
        };

        // A log the repository already holds is never asked for again from here, failed or not:
        // this runs on every status update, and only an explicit reload retries a failed log.
        let is_cached = repository
            .read(cx)
            .get_graph_data(log_source.clone(), LogOrder::default())
            .is_some();
        if state.log_source.as_ref() == Some(&log_source) && is_cached {
            return;
        }
        state.reset();
        state.log_source = Some(log_source.clone());

        repository.update(cx, |repository, cx| {
            repository.graph_data(log_source, LogOrder::default(), 0..0, cx);
        });
        self.sync_graph_section(cx);
    }

    /// The log the section should show: the checked-out branch on "Auto", which follows HEAD so a
    /// checkout re-resolves it, and every ref otherwise. `None` on "Auto" with no branch.
    fn graph_log_source(&self, cx: &App) -> Option<LogSource> {
        let state = self.graph_section.as_ref()?;
        if state.follows_head {
            self.current_branch_ref(cx).map(LogSource::Branch)
        } else {
            Some(LogSource::All)
        }
    }

    /// Appends whatever the fetch has streamed in since last time. Reads through `get_graph_data`,
    /// which never starts a fetch, so this is safe to call on every graph event.
    pub(super) fn sync_graph_section(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let Some(state) = self.graph_section.as_mut() else {
            return;
        };
        let Some(log_source) = state.log_source.clone() else {
            return;
        };
        let repository = repository.read(cx);
        let Some(data) = repository.get_graph_data(log_source, LogOrder::default()) else {
            return;
        };
        if data.commit_data.len() <= state.consumed_commits {
            return;
        }
        let fresh = data.commit_data[state.consumed_commits..].to_vec();
        state.consumed_commits = data.commit_data.len();
        state.graph_data.add_commits(&fresh);
        cx.notify();
    }

    /// Rebuilds the section from the repository. Runs on the events that drop the repository's
    /// graph cache and from the reload button, all of them a change the user made or asked for, so
    /// it is also what fetches a failed log again.
    pub(super) fn invalidate_graph(&mut self, cx: &mut Context<Self>) {
        if self.graph_section.is_none() {
            return;
        }
        if self.section_expanded(PanelSectionKind::Graph) {
            if let Some(state) = self.graph_section.as_mut() {
                state.reset();
            }
            if let Some(repository) = self.active_repository.clone()
                && let Some(log_source) = self.graph_log_source(cx)
            {
                repository.update(cx, |repository, cx| {
                    repository.retry_graph_data(log_source, LogOrder::default(), cx);
                });
            }
            self.ensure_graph_loaded(cx);
        } else {
            self.graph_section = None;
        }
    }

    /// Whether the graph is following the checked-out branch rather than showing every ref.
    pub(super) fn graph_log_source_is_auto(&self) -> bool {
        self.graph_section
            .as_ref()
            .map_or(true, |state| state.is_auto())
    }

    pub(super) fn toggle_graph_log_source(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.graph_section.as_mut() {
            state.follows_head = !state.follows_head;
            state.reset();
        }
        self.ensure_graph_loaded(cx);
    }

    pub(super) fn render_graph_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.section_expanded(PanelSectionKind::Graph);

        PanelSection::new("git-panel-graph-section", t("Graph"), expanded)
            .on_toggle(cx.listener(|this, _, _, cx| {
                this.toggle_section(PanelSectionKind::Graph, cx);
            }))
            .actions(self.render_graph_toolbar(cx))
            .fixed_height(
                self.graph_section_height,
                &self.graph_drawn_height,
                self.render_graph_resize_handle(cx),
            )
            .when(expanded, |section| {
                section.child(self.render_graph_rows(window, cx))
            })
            .into_any_element()
    }

    fn render_graph_toolbar(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let is_auto = self.graph_log_source_is_auto();

        vec![
            Button::new(
                "graph-log-source",
                if is_auto { t("Auto") } else { t("All") },
            )
            .label_size(LabelSize::XSmall)
            .size(ButtonSize::Compact)
            .tooltip(Tooltip::text(if is_auto {
                t("Following the current branch — switch to all refs")
            } else {
                t("Showing all refs — switch to the current branch")
            }))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_graph_log_source(cx)))
            .into_any_element(),
            IconButton::new("graph-scroll-to-head", IconName::ArrowCircle)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .tooltip(Tooltip::text(t("Scroll to HEAD")))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(state) = this.graph_section.as_ref() {
                        state
                            .scroll_handle
                            .scroll_to_item(0, gpui::ScrollStrategy::Top);
                        cx.notify();
                    }
                }))
                .into_any_element(),
            IconButton::new("graph-refresh", IconName::RotateCw)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .loading(self.graph_is_loading(cx))
                .tooltip(Tooltip::text(t("Reload the graph")))
                .on_click(cx.listener(|this, _, _, cx| this.reload_graph(cx)))
                .into_any_element(),
            // Took `Open Git Graph` over from the Changes overflow menu, where phase 02 parked it.
            IconButton::new("graph-open-tab", IconName::Maximize)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .tooltip(Tooltip::for_action_title(t("Open Git Graph"), &Open))
                .on_click(|_, window, cx| window.dispatch_action(Open.boxed_clone(), cx))
                .into_any_element(),
        ]
    }

    #[cfg(test)]
    pub(super) fn graph_status_message(&self, cx: &App) -> Option<SharedString> {
        self.graph_status(cx).map(|status| status.message())
    }

    /// The reload button: reads the log again from git, then rebuilds.
    pub(super) fn reload_graph(&mut self, cx: &mut Context<Self>) {
        if let Some(repository) = self.active_repository.clone()
            && let Some(log_source) = self.graph_log_source(cx)
        {
            repository.update(cx, |repository, cx| {
                repository.reload_graph_data(log_source, LogOrder::default(), cx);
            });
        }
        self.invalidate_graph(cx);
    }

    /// Whether the log is still being read, rows already shown or not.
    pub(super) fn graph_is_loading(&self, cx: &App) -> bool {
        let Some(state) = self.graph_section.as_ref() else {
            return false;
        };
        let Some(log_source) = state.log_source.clone() else {
            return false;
        };
        self.active_repository.as_ref().is_some_and(|repository| {
            repository
                .read(cx)
                .get_graph_data(log_source, LogOrder::default())
                .is_none_or(|data| data.is_loading())
        })
    }

    /// Why the section has nothing (more) to show. Reads through `get_graph_data`, so it never
    /// starts a fetch and is safe in `render`. An error outranks the other states: a log that died
    /// partway still has rows, and the reason has to sit beside them.
    fn graph_status(&self, cx: &App) -> Option<GraphStatus> {
        let state = self.graph_section.as_ref()?;
        let repository = self.active_repository.as_ref()?.read(cx);
        let Some(log_source) = state.log_source.clone() else {
            if state.follows_head && self.current_branch_ref(cx).is_none() {
                return Some(GraphStatus::NoBranch);
            }
            return Some(GraphStatus::Loading);
        };
        let Some(data) = repository.get_graph_data(log_source, LogOrder::default()) else {
            return Some(GraphStatus::Loading);
        };

        if let Some(error) = &data.error {
            return Some(GraphStatus::Failed(error.clone()));
        }
        // The section's own rows trail the repository's by one sync, so either one counts.
        let has_commits = !state.graph_data.commits.is_empty() || !data.commit_data.is_empty();
        if has_commits {
            None
        } else if data.is_loading() {
            Some(GraphStatus::Loading)
        } else {
            Some(GraphStatus::Empty)
        }
    }

    fn render_graph_status(status: &GraphStatus) -> Div {
        let color = match status {
            GraphStatus::Failed(_) => Color::Error,
            GraphStatus::Empty | GraphStatus::Loading | GraphStatus::NoBranch => Color::Muted,
        };
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            // Compiles away outside tests, which measure the row through it.
            .debug_selector(|| "graph-section-status".into())
            .child(
                Label::new(status.message())
                    .size(LabelSize::Small)
                    .color(color)
                    .single_line()
                    .truncate(),
            )
    }

    fn render_graph_rows(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.graph_section.as_ref() else {
            return div().into_any_element();
        };
        let commit_count = state.graph_data.commits.len();

        let status = self.graph_status(cx);

        if commit_count == 0 {
            // `None` here is the one-sync gap where the repository has rows the section has not
            // taken yet; the next repaint draws them.
            let status = status.unwrap_or(GraphStatus::Loading);
            return Self::render_graph_status(&status).into_any_element();
        }

        // The canvas alone is sized to the whole log: it is absolutely positioned, so its width
        // only bounds where lines may be painted and costs the subjects nothing.
        let metrics = LaneMetrics::panel(window.rem_size());
        let lane_column_width = metrics.subject_indent(state.graph_data.max_lanes);
        // The widest row decides how far the list scrolls sideways: its lanes plus the least room
        // a subject is given beside them.
        let widest_row = state
            .graph_data
            .commits
            .iter()
            .enumerate()
            .max_by_key(|(_, commit)| commit.lanes)
            .map(|(ix, _)| ix);

        // A column, not a bare `div`: `div()` lays its children out in a row, where the `flex_1`
        // below grows the list's width and leaves its height at zero. A `uniform_list` contributes
        // no height of its own, so in a row it renders no rows at all — the lane canvas, which sets
        // `h_full` outright, would be the only thing on screen.
        let rows = v_flex()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                uniform_list(
                    "git-panel-graph",
                    commit_count,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let Some(repository) = this.active_repository.clone() else {
                            return Vec::new();
                        };
                        let head_oid = this.head_oid(cx);
                        let rows = this
                            .graph_section
                            .as_ref()
                            .map(|state| {
                                state
                                    .graph_data
                                    .commits
                                    .get(range.clone())
                                    .unwrap_or_default()
                                    .iter()
                                    .map(|commit| (commit.data.sha, commit.lanes))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();

                        rows.into_iter()
                            .enumerate()
                            .map(|(offset, (sha, lanes))| {
                                this.render_graph_row(
                                    range.start + offset,
                                    sha,
                                    metrics.subject_indent(lanes),
                                    head_oid == Some(sha),
                                    &repository,
                                    window,
                                    cx,
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(widest_row)
                .track_scroll(&state.scroll_handle),
            )
            // After the list, so the dots and lines paint over a hovered row's highlight instead
            // of under it.
            .child(self.render_lane_canvas(lane_column_width, window, cx))
            .custom_scrollbars(
                Scrollbars::for_settings::<GitPanelScrollbarAccessor>()
                    .tracked_scroll_handle(&state.scroll_handle)
                    .with_track_along(ScrollAxes::Horizontal, cx.theme().colors().panel_background)
                    .notify_content(),
                window,
                cx,
            )
            .into_any_element();

        let Some(status) = status else {
            return rows;
        };
        // The lane canvas is absolutely positioned at the top of its container, so the message has
        // to sit outside that container or every lane would drift a row off its subject.
        v_flex()
            .size_full()
            .child(Self::render_graph_status(&status))
            .child(v_flex().flex_1().min_h_0().child(rows))
            .into_any_element()
    }

    /// The lane graph itself, painted by the same function the graph tab uses.
    fn render_lane_canvas(
        &self,
        lane_column_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.graph_section.as_ref() else {
            return div().into_any_element();
        };

        let row_height = panel_row_height(window);
        let scroll_offset = state.scroll_handle.0.borrow().base_handle.offset();
        let scroll_offset_x = scroll_offset.x.min(px(0.));
        let scroll_offset_y = -scroll_offset.y;
        let scroll_offset_y = scroll_offset_y.max(px(0.));
        let first_visible_row = (scroll_offset_y / row_height).floor() as usize;
        let vertical_scroll_offset = scroll_offset_y - (first_visible_row as f32 * row_height);

        let commit_count = state.graph_data.commits.len();
        let visible_rows = (self.graph_section_height / row_height).ceil() as usize + 1;
        let range = first_visible_row.min(commit_count.saturating_sub(1))
            ..(first_visible_row + visible_rows).min(commit_count);

        let rows = state.graph_data.commits[range.clone()].to_vec();
        let commit_lines = state
            .graph_data
            .lines
            .iter()
            .filter(|line| {
                line.full_interval.start <= range.end && line.full_interval.end >= range.start
            })
            .cloned()
            .collect::<Vec<_>>();

        let palette = graph_palette(cx);
        let head_color = cx.theme().colors().text;
        let halo_color = cx.theme().colors().panel_background;
        let head_row = self.head_oid(cx).and_then(|head_oid| {
            rows.iter()
                .position(|row| row.data.sha == head_oid)
                .map(|position| first_visible_row + position)
        });
        let metrics = LaneMetrics::panel(window.rem_size());
        let hover_bg = cx.theme().colors().element_hover.opacity(0.6);
        let selected_bg = cx.theme().colors().element_selected;

        div()
            .absolute()
            .top_0()
            .left(scroll_offset_x)
            .h_full()
            .w(lane_column_width)
            .overflow_hidden()
            .child(
                gpui::canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _cx: &mut App| {
                        git_graph_core::paint_lanes(
                            LanePaint {
                                rows,
                                commit_lines,
                                first_visible_row,
                                vertical_scroll_offset,
                                row_height,
                                // The panel does not track hover or selection on graph rows; the
                                // row list handles its own highlighting.
                                hovered_entry_idx: None,
                                selected_entry_idx: None,
                                palette,
                                head_color: Some(head_color),
                                head_row,
                                halo_color,
                                metrics,
                                hover_bg,
                                selected_bg,
                            },
                            bounds,
                            window,
                        )
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn render_graph_row(
        &self,
        ix: usize,
        sha: git::Oid,
        subject_indent: Pixels,
        is_head: bool,
        repository: &Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_inset = ROW_INSET * (window.rem_size() / px(16.));
        let data = repository.update(cx, |repository, cx| {
            repository.fetch_commit_data(sha, cx).clone()
        });
        let (subject, subject_color) = match &data {
            project::git_store::CommitDataState::Loaded(data) => (
                data.subject.clone(),
                if is_head {
                    Color::Default
                } else {
                    Color::Custom(ui::brand_text_secondary(cx))
                },
            ),
            project::git_store::CommitDataState::Loading => (
                SharedString::from("…"),
                Color::Custom(ui::brand_text_secondary(cx)),
            ),
            project::git_store::CommitDataState::Failed(_) => {
                (SharedString::from(t("Unavailable")), Color::Muted)
            }
        };
        let sha = SharedString::from(sha.to_string());
        let workspace = self.workspace.clone();
        let repo = repository.downgrade();

        h_flex()
            .h(panel_row_height(window))
            .w_full()
            .px(row_inset)
            .child(
                h_flex()
                    .id(("graph-row", ix))
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .pr(ROW_END_PADDING)
                    .rounded(ROW_RADIUS)
                    .cursor_pointer()
                    .hover(|this| this.bg(cx.theme().colors().ghost_element_hover))
                    .on_click({
                        move |_, window, cx| {
                            CommitView::open(
                                sha.to_string(),
                                repo.clone(),
                                workspace.clone(),
                                None,
                                None,
                                window,
                                cx,
                            );
                        }
                    })
                    // The subject starts where *this row's* lanes end, so it sits against its own
                    // branch rather than against the deepest one in the log. The row's own left
                    // inset is already part of that distance.
                    .child(
                        div()
                            .flex_none()
                            .w((subject_indent - row_inset).max(px(0.))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(MIN_SUBJECT_WIDTH)
                            .overflow_hidden()
                            .child(
                                Label::new(subject)
                                    .size(LabelSize::Default)
                                    .color(subject_color)
                                    .single_line()
                                    .truncate(),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The seam above the section, grabbable along its whole strip.
    fn render_graph_resize_handle(&self, _cx: &mut Context<Self>) -> AnyElement {
        section_resize_handle(
            "graph-section-resize-handle",
            self.graph_resize_drag_start.is_some(),
            DraggedGraphSectionHandle,
        )
    }

    pub(super) fn resize_graph_section(
        &mut self,
        event: &gpui::DragMoveEvent<DraggedGraphSectionHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = event.event.position.y;
        match self.graph_resize_drag_start {
            Some(previous) => {
                self.graph_section_height =
                    height_dragged_from_top_edge(self.graph_section_height, previous, position);
            }
            None => self.fit_sections_to_drawn_heights(),
        }
        self.graph_resize_drag_start = Some(position);
        cx.notify();
    }

    pub(super) fn end_graph_section_resize(&mut self, cx: &mut Context<Self>) {
        self.graph_resize_drag_start = None;
        self.serialize(cx);
    }
}
