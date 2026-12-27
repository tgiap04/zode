//! The statistics page's chart of how full each quota window has been over the
//! last fourteen days, one chart an account.

use chrono::Utc;
use gpui::{Context, Hsla, PathBuilder, Pixels, Render, Task, Window, canvas, point};
use i18n::{t, tr};
use ui::prelude::*;
use util::ResultExt as _;

use super::parts::{muted, section};

#[path = "quota_history/lines.rs"]
mod lines;

use lines::{Chart, DAYS, Line, charts, last_value, stretches};

const HEIGHT: Pixels = px(96.);
/// What tells the lines apart besides their colour, taken in turn.
const DASHES: [&[f32]; 4] = [&[], &[6., 3.], &[2., 2.], &[8., 3., 2., 3.]];

/// The history of every agent's quota, read once as the page opens.
pub(super) struct QuotaHistory {
    /// `None` while it is being read.
    charts: Option<Vec<Chart>>,
    _load: Task<()>,
}

impl QuotaHistory {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let read = agent_usage::readings(cx);
        Self {
            charts: None,
            _load: cx.spawn(async move |this, cx| {
                let series = read.await;
                this.update(cx, |this, cx| {
                    this.charts = Some(charts(series));
                    cx.notify();
                })
                .log_err();
            }),
        }
    }
}

impl Render for QuotaHistory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = section(t("Quota history"));
        match &self.charts {
            None => body.child(muted(t("Reading…"))),
            Some(charts) if charts.is_empty() => body.child(muted(t("No readings yet"))),
            Some(charts) => {
                let now = Utc::now().timestamp();
                body.children(charts.iter().map(|chart| drawn(chart, now, cx)))
            }
        }
    }
}

fn line_color(index: usize, cx: &App) -> Hsla {
    cx.theme().accents().color_for_index(index as u32)
}

fn dashes(index: usize) -> Vec<Pixels> {
    DASHES
        .get(index % DASHES.len())
        .map(|dashes| dashes.iter().map(|length| px(*length)).collect())
        .unwrap_or_default()
}

/// Strokes `corners`, given from the top left of what is being drawn in.
fn stroke(
    corners: &[(f32, f32)],
    origin: gpui::Point<Pixels>,
    width: Pixels,
    dashes: &[Pixels],
    color: Hsla,
    window: &mut Window,
) {
    let mut path = PathBuilder::stroke(width);
    if !dashes.is_empty() {
        path = path.dash_array(dashes);
    }
    let mut corners = corners.iter().map(|(x, y)| origin + point(px(*x), px(*y)));
    let Some(first) = corners.next() else {
        return;
    };
    path.move_to(first);
    for corner in corners {
        path.line_to(corner);
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
}

fn plot(lines: &[Line], now: i64, cx: &App) -> impl IntoElement + use<> {
    let grid = cx.theme().colors().border_variant;
    let lines: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| (line.points.clone(), dashes(index), line_color(index, cx)))
        .collect();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            for level in [0., 0.5, 1.] {
                let y = (height * level).min(height - 1.);
                let across = [(0., y), (width, y)];
                stroke(&across, bounds.origin, px(1.), &[], grid, window);
            }
            for (points, dashes, color) in &lines {
                for corners in stretches(points, now, width, height) {
                    stroke(&corners, bounds.origin, px(1.5), dashes, *color, window);
                }
            }
        },
    )
    .w_full()
    .h(HEIGHT)
}

/// A line's entry in the legend: how it is drawn, its window and its last value.
fn key(index: usize, line: &Line, now: i64, cx: &App) -> impl IntoElement + use<> {
    let (dashes, color) = (dashes(index), line_color(index, cx));
    let last = last_value(line, now);
    h_flex()
        .gap_2()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let y = f32::from(bounds.size.height) / 2.;
                    let across = [(0., y), (f32::from(bounds.size.width), y)];
                    stroke(&across, bounds.origin, px(1.5), &dashes, color, window);
                },
            )
            .w(px(24.))
            .h(px(8.)),
        )
        .child(div().flex_1().child(muted(line.tag.clone())))
        .children(last.map(|last| Label::new(last).size(LabelSize::Small)))
}

fn drawn(chart: &Chart, now: i64, cx: &App) -> impl IntoElement + use<> {
    v_flex()
        .w_full()
        .gap_2()
        .px_4()
        .py_3()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().colors().border_variant)
        .bg(cx.theme().colors().editor_background)
        .child(Label::new(chart.title.clone()).size(LabelSize::Small))
        .child(
            h_flex()
                .items_start()
                .gap_3()
                .child(v_flex().h(HEIGHT).justify_between().items_end().children(
                    ["100%", "50%", "0%"].map(|level| {
                        Label::new(level)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                    }),
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(plot(&chart.lines, now, cx))
                        .child(
                            h_flex()
                                .justify_between()
                                .child(muted(tr!("{days} days ago", days = DAYS)))
                                .child(muted(t("Now"))),
                        ),
                )
                .child(
                    v_flex().flex_none().min_w(px(112.)).gap_1().children(
                        chart
                            .lines
                            .iter()
                            .enumerate()
                            .map(|(index, line)| key(index, line, now, cx)),
                    ),
                ),
        )
}
