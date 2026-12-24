//! The status bar's usage bars, and the slide of a fill from the percentage it
//! last showed to a new one.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{Div, ease_in_out};
use project::AgentId;
use ui::{design_metrics::badge, prelude::*};

use crate::{UsageBarColors, WindowKind};

/// Which bar this is, wherever it sits on the status bar.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BarKey {
    pub(crate) agent: AgentId,
    pub(crate) kind: WindowKind,
    pub(crate) label: Option<SharedString>,
    /// Tells apart windows of one agent that share a kind and a label, which
    /// would otherwise slide to and from each other for ever.
    pub(crate) nth: usize,
}

/// How long a fill takes to reach a new percentage.
const SLIDE: Duration = Duration::from_millis(300);

/// One fill on its way, or arrived.
#[derive(Clone, Copy)]
struct Slide {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl Slide {
    /// The percentage at `now`, and whether it is still moving.
    fn at(&self, now: Instant) -> (f32, bool) {
        let elapsed = now.saturating_duration_since(self.started_at);
        if self.from == self.to || elapsed >= SLIDE {
            return (self.to, false);
        }
        let progress = ease_in_out(elapsed.as_secs_f32() / SLIDE.as_secs_f32());
        (self.from + (self.to - self.from) * progress, true)
    }
}

/// The bars of the draw under way and of the one before it.
#[derive(Default)]
pub(crate) struct BarSlides {
    before: HashMap<BarKey, Slide>,
    drawn: HashMap<BarKey, Slide>,
}

impl BarSlides {
    /// Starts a draw. A bar the draw before did not ask for is forgotten, so
    /// that one shown again does not slide from an old value.
    pub(crate) fn next_draw(&mut self) {
        self.before = std::mem::take(&mut self.drawn);
    }

    /// The percentage to draw at `now` for a bar heading to `percent`, and
    /// whether it is still on its way there.
    pub(crate) fn percent(&mut self, key: &BarKey, percent: f32, now: Instant) -> (f32, bool) {
        let slide = match self.before.get(key) {
            Some(slide) if slide.to == percent => *slide,
            // From wherever the fill has got to, so that a change during a
            // slide does not jump.
            Some(slide) => Slide {
                from: slide.at(now).0,
                to: percent,
                started_at: now,
            },
            None => Slide {
                from: percent,
                to: percent,
                started_at: now,
            },
        };
        self.drawn.insert(key.clone(), slide);
        slide.at(now)
    }
}

/// The compact bar of `ui::ProgressBar`, drawn here so that its fill can be
/// measured.
pub(crate) fn render_bar(percent: f32, colors: UsageBarColors, fill_selector: String) -> Div {
    let radius = px(badge::PROGRESS_COMPACT_RADIUS);
    div()
        .w_full()
        .h(px(badge::PROGRESS_COMPACT_HEIGHT))
        .rounded(radius)
        .overflow_hidden()
        .bg(colors.track)
        .child(
            div()
                .debug_selector(move || fill_selector)
                .h_full()
                .rounded(radius)
                .bg(colors.fill)
                // The sliver an empty window keeps, so that it reads as a bar.
                .w(relative((percent / 100.).clamp(0.02, 1.))),
        )
}
