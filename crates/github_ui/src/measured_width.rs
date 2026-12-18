//! How wide a part of the GitHub view was last drawn, for a layout that has to
//! drop columns rather than squeeze them when the view sits in a narrow panel.
//! GPUI has no container queries, so the width is read while painting and the
//! next frame uses it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{IntoElement, Pixels, Styled as _, canvas};

/// How far past a breakpoint a narrow layout has to grow before it turns
/// wide again. A scrollbar that appears once the wide layout is taller
/// takes its own width from the view; without the margin that would tip a
/// view sitting at the breakpoint back and forth on every frame.
const DEAD_ZONE: f32 = 8.;

#[derive(Clone, Default)]
pub(crate) struct MeasuredWidth {
    width: Rc<Cell<Option<Pixels>>>,
    /// For each breakpoint asked about, whether the layout was narrow.
    narrow: Rc<RefCell<Vec<(f32, bool)>>>,
}

impl MeasuredWidth {
    /// The last width drawn; `None` before the first frame, when a layout
    /// should assume it has room.
    pub(crate) fn get(&self) -> Option<Pixels> {
        self.width.get()
    }

    /// Whether the last width drawn was under `width`. Once under, it stays
    /// so until the width is [`DEAD_ZONE`] past `width`.
    pub(crate) fn narrower_than(&self, width: f32) -> bool {
        let Some(measured) = self.get() else {
            return false;
        };
        let mut states = self.narrow.borrow_mut();
        let position = states
            .iter()
            .position(|(breakpoint, _)| *breakpoint == width);
        let was_narrow = position.is_some_and(|position| states[position].1);
        let narrow = if was_narrow {
            measured < gpui::px(width + DEAD_ZONE)
        } else {
            measured < gpui::px(width)
        };
        match position {
            Some(position) => states[position].1 = narrow,
            None => states.push((width, narrow)),
        }
        narrow
    }

    /// An invisible element filling its parent that records the parent's
    /// width, and redraws its view when it changed.
    pub(crate) fn probe(&self) -> impl IntoElement {
        let cell = self.width.clone();
        canvas(
            move |bounds, window, cx| {
                if cell.get() != Some(bounds.size.width) {
                    cell.set(Some(bounds.size.width));
                    // `refresh` does nothing while a frame is being drawn, so
                    // the view is notified once this frame is done.
                    let view = window.current_view();
                    cx.defer(move |cx| cx.notify(view));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(width: f32) -> MeasuredWidth {
        let measured = MeasuredWidth::default();
        measured.width.set(Some(gpui::px(width)));
        measured
    }

    #[test]
    fn a_width_not_measured_yet_has_room() {
        assert!(!MeasuredWidth::default().narrower_than(500.));
    }

    #[test]
    fn a_narrow_layout_turns_wide_only_past_the_dead_zone() {
        let measured = measured(499.);
        assert!(measured.narrower_than(500.));
        measured.width.set(Some(gpui::px(500.)));
        assert!(
            measured.narrower_than(500.),
            "at the breakpoint it stays narrow"
        );
        measured.width.set(Some(gpui::px(507.)));
        assert!(measured.narrower_than(500.), "inside the dead zone too");
        measured.width.set(Some(gpui::px(508.)));
        assert!(!measured.narrower_than(500.), "past it, wide");
        measured.width.set(Some(gpui::px(500.)));
        assert!(
            !measured.narrower_than(500.),
            "and wide holds down to the breakpoint"
        );
        measured.width.set(Some(gpui::px(499.)));
        assert!(measured.narrower_than(500.), "under it, narrow again");
    }

    #[test]
    fn each_breakpoint_keeps_its_own_state() {
        let measured = measured(300.);
        assert!(measured.narrower_than(400.));
        assert!(!measured.narrower_than(200.));
        measured.width.set(Some(gpui::px(405.)));
        assert!(measured.narrower_than(400.));
        assert!(!measured.narrower_than(200.));
    }
}
