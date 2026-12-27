use super::*;
use crate::commit_tooltip::CommitAvatar;
use gpui::DragMoveEvent;
use i18n::{t, tr};
use project::git_store::CommitDataState;
use ui::{Chip, brand_text_secondary, design_metrics::commit_row as metrics};

/// What the branch's position relative to its upstream reads as. A free function taking only the
/// upstream so all four cases can be asserted without fabricating a repository.
pub(super) fn tracking_status_label(upstream: Option<&Upstream>) -> SharedString {
    let Some(upstream) = upstream else {
        return t("No upstream").into();
    };
    let remote = upstream.remote_name().unwrap_or("origin");

    match &upstream.tracking {
        UpstreamTracking::Gone => t("Upstream gone").into(),
        UpstreamTracking::Tracked(status) => match (status.ahead, status.behind) {
            (0, 0) => tr!("Up to date with {remote}", remote).into(),
            (ahead, 0) => tr!("↑{ahead} ahead of {remote}", ahead, remote).into(),
            (0, behind) => tr!("↓{behind} behind {remote}", behind, remote).into(),
            (ahead, behind) => format!("↑{ahead} ↓{behind} — {remote}").into(),
        },
    }
}

/// How the tracking label is coloured: calm when in step, a warning when the remote has commits
/// this branch lacks, the accent when only local commits are waiting to be pushed.
pub(super) fn tracking_status_color(upstream: Option<&Upstream>) -> Color {
    let Some(upstream) = upstream else {
        return Color::Muted;
    };
    match &upstream.tracking {
        UpstreamTracking::Gone => Color::Warning,
        UpstreamTracking::Tracked(status) => match (status.ahead, status.behind) {
            (0, 0) => Color::Success,
            (_, 0) => Color::Accent,
            _ => Color::Warning,
        },
    }
}

/// A commit's age in the space a panel row has: `5d ago`, not `5 days ago`.
pub(super) fn commit_age_label(elapsed_seconds: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    const MONTH: i64 = 30 * DAY;
    const YEAR: i64 = 365 * DAY;
    match elapsed_seconds {
        ..MINUTE => "now".to_string(),
        ..HOUR => tr!("{count}m ago", count = elapsed_seconds / MINUTE),
        ..DAY => tr!("{count}h ago", count = elapsed_seconds / HOUR),
        ..WEEK => tr!("{count}d ago", count = elapsed_seconds / DAY),
        ..MONTH => tr!("{count}w ago", count = elapsed_seconds / WEEK),
        ..YEAR => tr!("{count}mo ago", count = elapsed_seconds / MONTH),
        _ => tr!("{count}y ago", count = elapsed_seconds / YEAR),
    }
}

/// A ref name beside a commit: a neutral raised tag with the strong border, the checked-out ref
/// marked by a check. The graph tab tints its own tags with the colour of the branch's lane, which
/// this list does not draw, so it has nothing to be tinted by.
fn render_ref_chip(ref_name: &SharedString, cx: &App) -> impl IntoElement {
    // `git log --decorate` writes the checked-out ref as `HEAD -> <branch>`, so the tip is the one
    // ref that names itself.
    let is_head = ref_name.starts_with("HEAD");
    let colors = cx.theme().colors();

    Chip::new(ref_name.clone())
        .label_size(LabelSize::XSmall)
        .truncate()
        .label_color(Color::Default)
        .bg_color(colors.element_background)
        .border_color(colors.border_focused)
        .when(is_head, |chip| chip.icon(IconName::Check))
}

impl GitPanel {
    pub(super) fn commits_tracking_status_label(&self, cx: &App) -> SharedString {
        let branch = self
            .active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).branch.clone());
        match &branch {
            Some(branch) => tracking_status_label(branch.upstream.as_ref()),
            None => t("No branch").into(),
        }
    }

    /// How many commits of the current branch's log have arrived so far.
    ///
    /// Reads the repository's cache without touching `graph_data`, which would start a fetch —
    /// keeping `render` free of that side effect.
    fn loaded_commit_count(&self, cx: &App) -> usize {
        let Some(repository) = self.active_repository.as_ref() else {
            return 0;
        };
        let Some(branch) = self.current_branch_ref(cx) else {
            return 0;
        };
        repository
            .read(cx)
            .get_graph_data(LogSource::Branch(branch), LogOrder::default())
            .map_or(0, |data| data.commit_data.len())
    }

    fn branch_log_error(&self, cx: &App) -> Option<SharedString> {
        let branch = self.current_branch_ref(cx)?;
        self.active_repository
            .as_ref()?
            .read(cx)
            .get_graph_data(LogSource::Branch(branch), LogOrder::default())?
            .error
            .clone()
    }

    pub(super) fn render_commits_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.section_expanded(PanelSectionKind::Commits);
        let branch_name = self
            .active_repository
            .as_ref()
            .and_then(|repo| repo.read(cx).branch.as_ref().map(|b| b.name().to_owned()));
        let upstream = self.active_repository.as_ref().and_then(|repo| {
            repo.read(cx)
                .branch
                .as_ref()
                .and_then(|b| b.upstream.clone())
        });
        let tracking_color = tracking_status_color(upstream.as_ref());

        PanelSection::new("git-panel-commits-section", t("Commits"), expanded)
            .detail(branch_name.map(|branch| format!("({branch})")))
            .trailing(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(if tracking_color == Color::Success {
                            IconName::Check
                        } else {
                            IconName::CloudDownload
                        })
                        .size(IconSize::XSmall)
                        .color(tracking_color),
                    )
                    .child(
                        Label::new(self.commits_tracking_status_label(cx))
                            .size(LabelSize::XSmall)
                            .color(tracking_color)
                            .single_line(),
                    ),
            )
            .on_toggle(cx.listener(|this, _, _, cx| {
                this.toggle_section(PanelSectionKind::Commits, cx);
            }))
            .fixed_height(
                self.commits_section_height,
                &self.commits_drawn_height,
                self.render_commits_resize_handle(cx),
            )
            .when(expanded, |section| {
                section.child(self.render_commit_rows(cx))
            })
            .into_any_element()
    }

    fn render_commit_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let commit_count = self.loaded_commit_count(cx);
        let Some(state) = self.commits_section.as_ref() else {
            return div().into_any_element();
        };

        // A failed `git log` must say so rather than sit on "Loading…" forever.
        if let Some(error) = self.branch_log_error(cx) {
            return h_flex()
                .w_full()
                .px_2()
                .py_1()
                .child(
                    Label::new(tr!("Could not load commits: {error}", error))
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
                .into_any_element();
        }

        if commit_count == 0 {
            return h_flex()
                .w_full()
                .px_2()
                .py_1()
                .child(
                    Label::new(t("Loading commits…"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }

        uniform_list(
            "git-panel-commits",
            commit_count,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                let Some(repository) = this.active_repository.clone() else {
                    return Vec::new();
                };
                let Some(branch) = this.current_branch_ref(cx) else {
                    return Vec::new();
                };

                // Topology first — sha and ref names are all the graph cache holds.
                let commits = repository
                    .read(cx)
                    .get_graph_data(LogSource::Branch(branch), LogOrder::default())
                    .map(|data| {
                        data.commit_data
                            .get(range.clone())
                            .unwrap_or_default()
                            .to_vec()
                    })
                    .unwrap_or_default();

                commits
                    .into_iter()
                    .enumerate()
                    .map(|(offset, commit)| {
                        this.render_commit_row(
                            range.start + offset,
                            commit,
                            &repository,
                            window,
                            cx,
                        )
                    })
                    .collect()
            }),
        )
        // `flex_1`, not `h_full`: `h_full` would claim the whole fixed height for the list alone,
        // pushing the status row above it past the box and forcing the wrapper to scroll on top of
        // the list's own scrolling. Same shape as `file_history_view`.
        .flex_1()
        .track_scroll(&state.scroll_handle)
        .into_any_element()
    }

    fn render_commit_row(
        &self,
        ix: usize,
        commit: Arc<git::repository::InitialGraphCommitData>,
        repository: &Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Subject, author and timestamp live in a second per-commit cache, requested on demand.
        // Only visible rows ask, so scrolling pays for what it shows and nothing more.
        let data = repository.update(cx, |repository, cx| {
            repository.fetch_commit_data(commit.sha, cx).clone()
        });
        let sha = SharedString::from(commit.sha.to_string());

        let (subject, subject_color, author_email, timestamp) = match &data {
            CommitDataState::Loaded(data) => (
                data.subject.clone(),
                Color::Custom(brand_text_secondary(cx)),
                Some(data.author_email.clone()),
                Some(data.commit_timestamp),
            ),
            CommitDataState::Loading => (
                SharedString::from(t("Loading…")),
                Color::Custom(brand_text_secondary(cx)),
                None,
                None,
            ),
            CommitDataState::Failed(_) => (
                SharedString::from(t("Unavailable")),
                Color::Muted,
                None,
                None,
            ),
        };

        let relative_time = timestamp.map(|timestamp| {
            commit_age_label(OffsetDateTime::now_utc().unix_timestamp() - timestamp)
        });

        let workspace = self.workspace.clone();
        let repo = repository.downgrade();

        // Only the ref-bearing row is named, so the panel's tests can measure the one row where the
        // chips compete with the subject. `debug_selector` compiles away outside tests.
        let has_refs = !commit.ref_names.is_empty();

        div()
            .w_full()
            .px(px(metrics::LIST_INSET))
            .child(
                h_flex()
                    .id(("commit-row", ix))
                    .when(has_refs, |this| {
                        this.debug_selector(|| "commit-row-with-refs".into())
                    })
                    .h(rems_from_px(metrics::HEIGHT))
                    .w_full()
                    .items_center()
                    .px(px(metrics::PADDING_X))
                    .gap(px(metrics::GAP))
                    .rounded(px(metrics::RADIUS))
                    .cursor_pointer()
                    .hover(|this| this.bg(cx.theme().colors().ghost_element_hover))
                    .on_click({
                        let sha = sha.clone();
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
                    .child(
                        CommitAvatar::new(&sha, author_email, None)
                            .size(px(metrics::AVATAR))
                            .render(window, cx),
                    )
                    .children(has_refs.then(|| {
                        // Bounded and shrinkable. A checked-out branch carries two refs whose names are
                        // together longer than the panel is wide, and chips that refuse to shrink take the
                        // subject's width and then the timestamp's, leaving a row with neither.
                        h_flex()
                            .min_w_0()
                            .max_w(relative(0.45))
                            .gap_1()
                            .overflow_hidden()
                            .children(
                                commit
                                    .ref_names
                                    .iter()
                                    .take(2)
                                    .map(|ref_name| render_ref_chip(ref_name, cx)),
                            )
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when(has_refs, |this| {
                                this.debug_selector(|| "commit-row-with-refs-subject".into())
                            })
                            .child(
                                Label::new(subject)
                                    .size(LabelSize::Default)
                                    .color(subject_color)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .children(relative_time.map(|relative_time| {
                        // `flex_none`: the subject is the part that should truncate, not the timestamp,
                        // which is unreadable the moment it loses its last word.
                        h_flex().flex_none().child(
                            Label::new(relative_time)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .single_line(),
                        )
                    })),
            )
            .into_any_element()
    }

    /// The seam above the section, grabbable along its whole strip.
    fn render_commits_resize_handle(&self, _cx: &mut Context<Self>) -> AnyElement {
        section_resize_handle(
            "commits-section-resize-handle",
            self.commits_resize_drag_start.is_some(),
            DraggedCommitsSectionHandle,
        )
    }

    pub(super) fn resize_commits_section(
        &mut self,
        event: &DragMoveEvent<DraggedCommitsSectionHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = event.event.position.y;
        match self.commits_resize_drag_start {
            Some(previous) => {
                self.commits_section_height =
                    height_dragged_from_top_edge(self.commits_section_height, previous, position);
            }
            None => self.fit_sections_to_drawn_heights(),
        }
        self.commits_resize_drag_start = Some(position);
        cx.notify();
    }

    pub(super) fn end_commits_section_resize(&mut self, cx: &mut Context<Self>) {
        self.commits_resize_drag_start = None;
        self.serialize(cx);
    }
}
