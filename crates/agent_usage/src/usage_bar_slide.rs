//! The status bar's usage bars, and the slide of a fill from the percentage it
//! last showed to a new one.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{Div, ease_in_out};
use project::AgentId;
use ui::{design_metrics::overlay, prelude::*};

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

/// The bars of the draw under way and of the one before it, one to an agent.
#[derive(Default)]
pub(crate) struct BarSlides {
    before: HashMap<AgentId, Slide>,
    drawn: HashMap<AgentId, Slide>,
}

impl BarSlides {
    /// Starts a draw. A bar the draw before did not ask for is forgotten, so
    /// that one shown again does not slide from an old value.
    pub(crate) fn next_draw(&mut self) {
        self.before = std::mem::take(&mut self.drawn);
    }

    /// The percentage to draw at `now` for a bar heading to `percent`, and
    /// whether it is still on its way there.
    pub(crate) fn percent(&mut self, agent: &AgentId, percent: f32, now: Instant) -> (f32, bool) {
        let slide = match self.before.get(agent) {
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
        self.drawn.insert(agent.clone(), slide);
        slide.at(now)
    }
}

/// An agent's mini bar. Grey whatever the use: the status bar is not coloured
/// by how full a window is.
pub(crate) fn render_bar(agent: &AgentId, percent: f32, cx: &App) -> Div {
    let colors = cx.theme().colors();
    let fill = colors.text_muted.opacity(0.4);
    let bar_selector = format!("agent-usage-bar-{}", agent.as_ref());
    let fill_selector = format!("agent-usage-fill-{}", agent.as_ref());
    div()
        .debug_selector(move || bar_selector)
        .w(px(overlay::USAGE_BAR_WIDTH))
        .h(px(overlay::USAGE_BAR_HEIGHT))
        .rounded_full()
        .overflow_hidden()
        .bg(colors.border)
        .child(
            div()
                .debug_selector(move || fill_selector)
                .h_full()
                .rounded_full()
                .bg(fill)
                .w(relative((percent / 100.).clamp(0., 1.))),
        )
}
