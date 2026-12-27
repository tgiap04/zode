//! The Stats tab: live resource usage of the open row.
//!
//! The backend answers one sample at a time (`docker stats --no-stream`), so
//! the "live" part is this module polling it. The polling is the part that has
//! to be right: it runs only while the tab is on screen, and it is owned by the
//! open row so closing the row drops it. Only the last answer is kept -- the
//! panel is left open all day.

use std::time::Duration;

use container::{ContainerError, Resource, ResourceKind, Stats};
use gpui::{AbsoluteLength, AnyElement, Entity, Pixels, ScrollHandle, Task};
use i18n::{t, tr};
use ui::design_metrics::container as metrics;
use ui::{
    ColumnWidthConfig, ResizableColumnsState, Table, TableInteractionState, TableResizeBehavior,
    WithScrollbar, prelude::*,
};

use crate::container_panel::ContainerPanel;
use crate::detail_tabs::DetailTab;

/// Time between two samples. `docker stats --no-stream` itself takes about a
/// second to answer, so anything faster would queue commands behind each other.
pub(crate) const STATS_INTERVAL: Duration = Duration::from_secs(2);

/// Time between two samples once [`STATS_FAILURES_BEFORE_BACKOFF`] polls in a
/// row have failed: whatever is wrong -- the container is gone, the daemon is
/// down -- is not mended by asking again every two seconds.
pub(crate) const STATS_BACKOFF_INTERVAL: Duration = Duration::from_secs(10);

/// How many failed polls in a row slow the polling down to
/// [`STATS_BACKOFF_INTERVAL`]. One good answer ends it.
const STATS_FAILURES_BEFORE_BACKOFF: usize = 3;

/// A compose project's member containers change rarely, so they are looked up
/// again only every this many samples rather than with every one.
const MEMBER_REFRESH_TICKS: usize = 15;

/// Widths the compose project table starts with: container, CPU, memory, share.
const PROJECT_TABLE_WIDTHS: [f32; 4] = [260., 110., 200., 90.];

#[derive(Default)]
pub(crate) struct StatsState {
    /// The last answer: one entry for a container or pod, one per member for a
    /// compose project.
    pub(crate) latest: Vec<Stats>,
    /// Whether any poll has finished yet, so "waiting" is told from "nothing".
    pub(crate) answered: bool,
    /// The engine said it has no metrics at all (`Ok(None)`). Polling stops, and
    /// is not started again for this row: asking again would get the same answer.
    pub(crate) unavailable: bool,
    /// Why the last poll failed. Set while the numbers on screen are older than
    /// the last attempt; cleared by the next poll that works.
    pub(crate) stale: Option<String>,
    /// Polls that failed one after another, ended by the first that works.
    failures: usize,
    /// The polling loop. Dropping it is what stops the polling.
    pub(crate) poll: Option<Task<()>>,
    /// Set by every frame that draws the tab, cleared by the loop each tick. A
    /// tick that finds it still clear means nothing drew the tab for a whole
    /// interval -- the pane is hidden or the window is gone -- and the loop ends.
    rendered: bool,
    /// How many CPUs the engine has, asked once per row: a container's CPU
    /// percentage is of one CPU, so the bar is read against all of them.
    cpu_count: Option<u32>,
    /// Set once the answer is stored. Leaving the tab drops the polling task,
    /// and a question that was still waiting is asked again on return.
    cpu_count_asked: bool,
    /// Cards across, from the width the last frame measured. `None` until then.
    columns: Option<u16>,
    scroll: ScrollHandle,
    /// The compose project table's column widths and its scroll, made on first
    /// draw.
    table: Option<(Entity<ResizableColumnsState>, Entity<TableInteractionState>)>,
}

impl StatsState {
    #[cfg(test)]
    pub(crate) fn cpu_count(&self) -> Option<u32> {
        self.cpu_count
    }

    pub(crate) fn stop_polling(&mut self) {
        self.poll = None;
    }

    /// How long to wait before the next poll.
    fn next_interval(&self) -> Duration {
        if self.failures >= STATS_FAILURES_BEFORE_BACKOFF {
            STATS_BACKOFF_INTERVAL
        } else {
            STATS_INTERVAL
        }
    }

    /// The loop's own check: whether the tab was drawn since the last one.
    /// Clears the mark, so the next tick needs a fresh frame to continue.
    fn take_rendered(&mut self) -> bool {
        std::mem::take(&mut self.rendered)
    }
}

impl ContainerPanel {
    /// Starts polling unless it is already running, cannot work, or the open
    /// row is not on the Stats tab.
    ///
    /// Called when the tab is chosen and from every frame that draws it, so a
    /// loop that ended while the pane was hidden starts again when it returns.
    pub(crate) fn ensure_stats_polling(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.backend().cloned() else {
            return;
        };
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.tab != DetailTab::Stats || detail.stats.poll.is_some() || detail.stats.unavailable
        {
            return;
        }
        detail.stats.rendered = true;
        let resource = detail.resource.clone();
        let ask_cpu_count =
            resource.kind != ResourceKind::ComposeProject && !detail.stats.cpu_count_asked;
        detail.stats.poll = Some(cx.spawn(async move |this, cx| {
            if ask_cpu_count {
                let count = backend.cpu_count().await;
                let stored = this.update(cx, |this, cx| {
                    if let Some(detail) = this.detail.as_mut() {
                        detail.stats.cpu_count = count;
                        detail.stats.cpu_count_asked = true;
                        cx.notify();
                    }
                });
                if stored.is_err() {
                    return;
                }
            }
            let mut members: Vec<String> = Vec::new();
            let mut tick = 0usize;
            loop {
                let outcome = if resource.kind == ResourceKind::ComposeProject {
                    sample_project(backend.as_ref(), &resource, &mut members, tick).await
                } else {
                    backend.stats(std::slice::from_ref(&resource.id)).await
                };
                let wait = this
                    .update(cx, |this, cx| this.apply_stats(outcome, cx))
                    .ok()
                    .flatten();
                let Some(wait) = wait else {
                    return;
                };
                cx.background_executor().timer(wait).await;
                let still_shown = this
                    .update(cx, |this, _| match this.detail.as_mut() {
                        Some(detail) if detail.tab == DetailTab::Stats => {
                            let shown = detail.stats.take_rendered();
                            if !shown {
                                // The task is dropped from inside its own body; it
                                // returns right after, so it is never polled again.
                                detail.stats.stop_polling();
                            }
                            shown
                        }
                        _ => false,
                    })
                    .unwrap_or(false);
                if !still_shown {
                    return;
                }
                tick += 1;
            }
        }));
    }

    /// Folds one poll's answer into the open row, and says how long to wait
    /// before the next. `None` ends the loop: the row is gone, or the engine has
    /// nothing to say.
    fn apply_stats(
        &mut self,
        outcome: Result<Option<Vec<Stats>>, ContainerError>,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        let detail = self.detail.as_mut()?;
        let single = detail.resource.kind != ResourceKind::ComposeProject;
        let state = &mut detail.stats;
        let mut keep_going = true;
        match outcome {
            Ok(Some(mut all)) => {
                state.answered = true;
                state.stale = None;
                state.failures = 0;
                if !single {
                    all.sort_by(|left, right| left.name.cmp(&right.name));
                }
                state.latest = all;
            }
            Ok(None) => {
                state.answered = true;
                state.unavailable = true;
                state.latest.clear();
                state.stop_polling();
                keep_going = false;
            }
            // One removed container can fail the whole call, and the next poll
            // may be fine: keep the numbers, mark them old, keep polling -- more
            // slowly once it keeps failing.
            Err(error) => {
                state.stale = Some(error.shown());
                state.failures += 1;
            }
        }
        let wait = keep_going.then(|| state.next_interval());
        cx.notify();
        wait
    }

    /// The Stats tab: a grid of cards for one row, or a table for a compose
    /// project's containers.
    pub(crate) fn render_stats(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Marked before anything else: the loop reads this to know the tab is on
        // screen, and starts it again if it had stopped while hidden.
        if let Some(detail) = self.detail.as_mut() {
            detail.stats.rendered = true;
        }
        self.ensure_stats_polling(cx);
        let compose = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.resource.kind == ResourceKind::ComposeProject);
        if compose {
            self.ensure_project_table(cx);
        }
        let panel = cx.weak_entity();
        let Some(detail) = self.detail.as_ref() else {
            return div().into_any_element();
        };
        let state = &detail.stats;

        let body = if state.unavailable {
            crate::render::note(
                Some(IconName::Info),
                t("This engine reports no metrics for it. A cluster needs a metrics server."),
            )
        } else if !state.answered {
            crate::render::note(None, t("Waiting for the first sample\u{2026}"))
        } else if compose {
            render_project_table(state)
        } else if state.latest.is_empty() {
            crate::render::note(
                Some(IconName::Server),
                t("No sample for it -- metrics exist only while it is running."),
            )
        } else {
            render_single(state, panel, window, cx)
        };

        v_flex()
            .id("container-stats")
            .debug_selector(|| "container-stats".into())
            .size_full()
            .children(state.stale.as_ref().map(|reason| stale_banner(reason, cx)))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn ensure_project_table(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.stats.table.is_some() {
            return;
        }
        let widths = cx.new(|_| {
            ResizableColumnsState::new(
                PROJECT_TABLE_WIDTHS.len(),
                PROJECT_TABLE_WIDTHS
                    .iter()
                    .map(|width| AbsoluteLength::Pixels(px(*width)))
                    .collect(),
                vec![TableResizeBehavior::MinSize(3.); PROJECT_TABLE_WIDTHS.len()],
            )
        });
        let scroll = cx.new(|cx| TableInteractionState::new(cx));
        detail.stats.table = Some((widths, scroll));
    }

    /// Takes the width the cards were drawn in, and redraws only when it moves
    /// them to a different number of columns.
    fn note_stats_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        let columns = stats_columns(width);
        if detail.stats.columns != Some(columns) {
            detail.stats.columns = Some(columns);
            cx.notify();
        }
    }
}

/// A compose project's members' usage in one call.
///
/// Members are the containers carrying the project's compose label, looked up
/// through the backend's own list so no engine's vocabulary is spoken here.
async fn sample_project(
    backend: &dyn container::ContainerBackend,
    project: &Resource,
    members: &mut Vec<String>,
    tick: usize,
) -> Result<Option<Vec<Stats>>, ContainerError> {
    if tick.is_multiple_of(MEMBER_REFRESH_TICKS) {
        let listed = backend.list(ResourceKind::Container).await?;
        *members = listed
            .into_iter()
            .filter(|row| {
                row.compose
                    .as_ref()
                    .is_some_and(|labels| labels.project == project.name)
            })
            .map(|row| row.id)
            .collect();
    }
    backend.stats(members).await
}

fn stale_banner(reason: &str, cx: &mut Context<ContainerPanel>) -> AnyElement {
    h_flex()
        .debug_selector(|| "container-stats-stale".into())
        .flex_none()
        .gap_1p5()
        .px_3()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().colors().border)
        .child(
            Icon::new(IconName::Warning)
                .size(IconSize::Small)
                .color(Color::Warning),
        )
        .child(
            Label::new(tr!(
                "Out of date -- the last update failed: {reason}",
                reason
            ))
            .size(LabelSize::Small)
            .color(Color::Warning),
        )
        .into_any_element()
}

fn render_single(
    state: &StatsState,
    panel: gpui::WeakEntity<ContainerPanel>,
    window: &mut Window,
    cx: &mut Context<ContainerPanel>,
) -> AnyElement {
    let Some(stats) = state.latest.first() else {
        return div().into_any_element();
    };
    let columns = state.columns.unwrap_or(3);
    div()
        .size_full()
        .child(
            div()
                .id("container-stats-cards")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&state.scroll)
                .child(
                    div()
                        .relative()
                        .grid()
                        .grid_cols(columns)
                        .gap(px(14.))
                        .p(px(20.))
                        .children(
                            stat_cards(stats, state.cpu_count)
                                .into_iter()
                                .map(|card| stat_card(card, cx)),
                        )
                        // The column count depends on the width the grid gets,
                        // which only a drawn element knows.
                        .child(
                            gpui::canvas(
                                move |bounds: gpui::Bounds<Pixels>, _window, cx: &mut App| {
                                    let width = bounds.size.width;
                                    // Deferred: this runs inside the prepaint of
                                    // the very view it would update.
                                    cx.defer(move |cx| {
                                        if let Err(error) = panel.update(cx, |panel, cx| {
                                            panel.note_stats_width(width, cx)
                                        }) {
                                            log::debug!(
                                                "panel closed before the stats were measured: {error}"
                                            );
                                        }
                                    });
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        ),
                ),
        )
        .vertical_scrollbar_for(&state.scroll, window, cx)
        .into_any_element()
}

fn stat_card(card: StatCard, cx: &mut Context<ContainerPanel>) -> AnyElement {
    let colors = cx.theme().colors();
    let title = card.title;
    v_flex()
        .debug_selector(move || format!("container-stats-card-{title}"))
        .min_w_0()
        .p(px(metrics::STAT_CARD_PADDING))
        .gap(px(metrics::STAT_CARD_GAP))
        .rounded(px(metrics::STAT_CARD_RADIUS))
        .bg(colors.panel_background)
        .border_1()
        .border_color(colors.border)
        .child(
            Label::new(title.to_uppercase())
                .size(LabelSize::XSmall)
                .weight(gpui::FontWeight::SEMIBOLD)
                .color(Color::Muted)
                .truncate(),
        )
        .child(
            Label::new(card.value)
                .size(LabelSize::Custom(rems_from_px(metrics::STAT_VALUE_SIZE)))
                .data_font(cx)
                .weight(gpui::FontWeight::SEMIBOLD)
                .truncate(),
        )
        .child(
            Label::new(card.detail)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(),
        )
        .when_some(card.bar, |card, fraction| {
            card.child(usage_bar(fraction, cx))
        })
        .into_any_element()
}

fn usage_bar(fraction: f32, cx: &mut Context<ContainerPanel>) -> AnyElement {
    const HEIGHT: f32 = 6.;
    let colors = cx.theme().colors();
    div()
        .h(px(HEIGHT))
        .w_full()
        .rounded(px(HEIGHT / 2.))
        .bg(colors.element_background)
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(HEIGHT / 2.))
                .bg(colors.text_muted),
        )
        .into_any_element()
}

fn render_project_table(state: &StatsState) -> AnyElement {
    if state.latest.is_empty() {
        return crate::render::note(
            Some(IconName::Server),
            t("No running containers in this project."),
        );
    }
    let Some((widths, scroll)) = state.table.clone() else {
        return div().into_any_element();
    };
    let total_cpu: f64 = state
        .latest
        .iter()
        .filter_map(|stats| stats.cpu_percent)
        .sum();
    let total_memory: u64 = state
        .latest
        .iter()
        .filter_map(|stats| stats.memory_used)
        .sum();

    let row = |name: String, cpu: String, memory: String, share: String, muted: bool| {
        let colour = if muted { Color::Muted } else { Color::Default };
        vec![
            Label::new(name)
                .size(LabelSize::Small)
                .color(colour)
                .truncate()
                .into_any_element(),
            cell(cpu, colour),
            cell(memory, colour),
            cell(share, colour),
        ]
    };

    let mut table = Table::new(PROJECT_TABLE_WIDTHS.len())
        .width_config(ColumnWidthConfig::Resizable(widths))
        .fill_last_column()
        .interactable(&scroll)
        .header(vec![t("Container"), t("CPU"), t("Memory"), t("Mem %")]);
    for stats in &state.latest {
        table = table.row(row(
            stats.name.clone(),
            percent_text(stats.cpu_percent),
            memory_used_text(stats),
            memory_share_text(stats),
            false,
        ));
    }
    table = table.row(row(
        t("Total").into(),
        format!("{total_cpu:.1}%"),
        bytes_text(Some(total_memory)),
        String::new(),
        true,
    ));

    div()
        .debug_selector(|| "container-stats-table".into())
        .size_full()
        .child(table)
        .into_any_element()
}

fn cell(text: String, colour: Color) -> AnyElement {
    Label::new(text)
        .size(LabelSize::Small)
        .color(colour)
        .truncate()
        .into_any_element()
}

pub(crate) fn bytes_text(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "\u{2014}".to_string();
    };
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(crate) fn percent_text(percent: Option<f64>) -> String {
    percent.map_or_else(
        || "\u{2014}".to_string(),
        |percent| format!("{percent:.1}%"),
    )
}

/// How much of its limit a container uses, when both are known and the limit
/// is not zero.
pub(crate) fn memory_percent(stats: &Stats) -> Option<f64> {
    let (used, limit) = (stats.memory_used?, stats.memory_limit?);
    (limit > 0).then(|| used as f64 / limit as f64 * 100.0)
}

fn memory_share_text(stats: &Stats) -> String {
    percent_text(memory_percent(stats))
}

fn memory_used_text(stats: &Stats) -> String {
    match (stats.memory_used, stats.memory_limit) {
        (Some(_), Some(_)) => format!(
            "{} / {}",
            bytes_text(stats.memory_used),
            bytes_text(stats.memory_limit)
        ),
        _ => bytes_text(stats.memory_used),
    }
}

/// One card of the Stats tab: one big number, a line saying what it is out
/// of, and a bar where there is a natural whole to measure against.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StatCard {
    pub(crate) title: &'static str,
    pub(crate) value: String,
    pub(crate) detail: String,
    /// `0.0..=1.0`, for CPU and memory only: network, disk and process counts
    /// have no maximum to fill a bar against.
    pub(crate) bar: Option<f32>,
}

pub(crate) fn stat_cards(stats: &Stats, cpu_count: Option<u32>) -> Vec<StatCard> {
    // Without a count the percentage is read against one CPU, which a busy
    // container passes; the bar then stops full.
    let cpus = f64::from(cpu_count.unwrap_or(1).max(1));
    let cpu = StatCard {
        title: t("CPU"),
        value: percent_text(stats.cpu_percent),
        detail: cpu_count.map_or_else(String::new, |count| tr!("{count} vCPU", count)),
        bar: stats
            .cpu_percent
            .map(|percent| fraction(percent / (cpus * 100.0))),
    };
    let memory_detail = match (stats.memory_limit, memory_percent(stats)) {
        (Some(limit), Some(percent)) => {
            tr!(
                "of {limit} \u{b7} {percent}%",
                limit = bytes_text(Some(limit)),
                percent = format!("{:.1}", percent)
            )
        }
        (Some(limit), None) => tr!("of {limit}", limit = bytes_text(Some(limit))),
        (None, _) => String::new(),
    };
    let memory = StatCard {
        title: t("Memory"),
        value: bytes_text(stats.memory_used),
        detail: memory_detail,
        bar: memory_percent(stats).map(|percent| fraction(percent / 100.0)),
    };
    let network = StatCard {
        title: t("Network I/O"),
        value: format!("\u{2193} {}", bytes_text(stats.net_rx)),
        detail: tr!("\u{2191} {amount} sent", amount = bytes_text(stats.net_tx)),
        bar: None,
    };
    let block = StatCard {
        title: t("Block I/O"),
        value: bytes_text(stats.block_read),
        detail: tr!(
            "read \u{b7} write {amount}",
            amount = bytes_text(stats.block_write)
        ),
        bar: None,
    };
    let pids = StatCard {
        title: t("PIDs"),
        value: stats
            .pids
            .map_or_else(|| "\u{2014}".to_string(), |pids| pids.to_string()),
        detail: t("processes").to_string(),
        bar: None,
    };
    vec![cpu, memory, network, block, pids]
}

fn fraction(value: f64) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

/// How many cards fit across a pane `width` wide: three, then two, then one.
pub(crate) fn stats_columns(width: Pixels) -> u16 {
    if width >= px(640.) {
        3
    } else if width >= px(420.) {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Stats {
        Stats {
            cpu_percent: Some(2.9),
            memory_used: Some(1024 * 1024 * 1024),
            memory_limit: Some(23 * 1024 * 1024 * 1024),
            net_rx: Some(532 * 1024),
            net_tx: Some(996 * 1024),
            block_read: Some(60 * 1024 * 1024),
            block_write: Some(15 * 1024 * 1024),
            pids: Some(37),
            ..Stats::default()
        }
    }

    fn card<'a>(cards: &'a [StatCard], title: &str) -> &'a StatCard {
        cards
            .iter()
            .find(|card| card.title == title)
            .unwrap_or_else(|| panic!("no {title} card in {cards:?}"))
    }

    #[test]
    fn each_card_is_one_number_with_what_it_is_out_of_below() {
        let cards = stat_cards(&sample(), Some(4));
        let titles: Vec<_> = cards.iter().map(|card| card.title).collect();
        assert_eq!(
            titles,
            ["CPU", "Memory", "Network I/O", "Block I/O", "PIDs"]
        );

        let cpu = card(&cards, "CPU");
        assert_eq!(
            (cpu.value.as_str(), cpu.detail.as_str()),
            ("2.9%", "4 vCPU")
        );
        let memory = card(&cards, "Memory");
        assert_eq!(memory.value, "1.0 GiB");
        assert_eq!(memory.detail, "of 23.0 GiB \u{b7} 4.3%");
        let network = card(&cards, "Network I/O");
        assert_eq!(network.value, "\u{2193} 532.0 KiB");
        assert_eq!(network.detail, "\u{2191} 996.0 KiB sent");
        let block = card(&cards, "Block I/O");
        assert_eq!(block.value, "60.0 MiB");
        assert_eq!(block.detail, "read \u{b7} write 15.0 MiB");
        let pids = card(&cards, "PIDs");
        assert_eq!(
            (pids.value.as_str(), pids.detail.as_str()),
            ("37", "processes")
        );
    }

    #[test]
    fn only_cpu_and_memory_have_a_bar_and_cpu_is_read_against_every_cpu() {
        let cards = stat_cards(&sample(), Some(4));
        let cpu_bar = card(&cards, "CPU").bar.expect("a CPU bar");
        assert!((cpu_bar - 2.9 / 400.0).abs() < 1e-6, "{cpu_bar}");
        let memory_bar = card(&cards, "Memory").bar.expect("a memory bar");
        assert!((memory_bar - 1.0 / 23.0).abs() < 1e-6, "{memory_bar}");
        for title in ["Network I/O", "Block I/O", "PIDs"] {
            assert_eq!(card(&cards, title).bar, None, "{title}");
        }
    }

    /// Without a CPU count the share is of one CPU, which a busy container
    /// passes: the bar stops full rather than overflowing.
    #[test]
    fn without_a_cpu_count_the_cpu_bar_is_capped_at_full() {
        let stats = Stats {
            cpu_percent: Some(250.0),
            ..sample()
        };
        let cards = stat_cards(&stats, None);
        let cpu = card(&cards, "CPU");
        assert_eq!(cpu.bar, Some(1.0));
        assert_eq!(cpu.detail, "");
    }

    #[test]
    fn unknown_numbers_are_a_dash_and_no_bar() {
        let cards = stat_cards(&Stats::default(), None);
        assert_eq!(card(&cards, "CPU").value, "\u{2014}");
        assert_eq!(card(&cards, "CPU").bar, None);
        assert_eq!(card(&cards, "Memory").value, "\u{2014}");
        assert_eq!(card(&cards, "Memory").bar, None);
        assert_eq!(card(&cards, "PIDs").value, "\u{2014}");
    }

    #[test]
    fn the_grid_has_three_columns_then_two_then_one() {
        assert_eq!(stats_columns(px(1000.)), 3);
        assert_eq!(stats_columns(px(640.)), 3);
        assert_eq!(stats_columns(px(639.)), 2);
        assert_eq!(stats_columns(px(420.)), 2);
        assert_eq!(stats_columns(px(419.)), 1);
    }

    #[test]
    fn bytes_read_in_binary_units_and_unknown_is_a_dash() {
        assert_eq!(bytes_text(Some(0)), "0 B");
        assert_eq!(bytes_text(Some(1023)), "1023 B");
        assert_eq!(bytes_text(Some(64 * 1024 * 1024)), "64.0 MiB");
        assert_eq!(bytes_text(Some(1536)), "1.5 KiB");
        assert_eq!(bytes_text(None), "\u{2014}");
    }

    #[test]
    fn memory_percent_needs_both_halves_and_a_nonzero_limit() {
        let stats = |used, limit| Stats {
            memory_used: used,
            memory_limit: limit,
            ..Stats::default()
        };
        assert_eq!(memory_percent(&stats(Some(50), Some(200))), Some(25.0));
        assert_eq!(memory_percent(&stats(Some(50), Some(0))), None);
        assert_eq!(memory_percent(&stats(None, Some(200))), None);
        assert_eq!(memory_percent(&stats(Some(50), None)), None);
    }
}
