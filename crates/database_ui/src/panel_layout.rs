//! How tall each of the column's three regions stands, and the handles that
//! change it.
//!
//! A local implementation rather than `workspace::pane_group::pane_axis`, which
//! is what gives the docks their resizable sections: that is `pub(crate)` to
//! `workspace`, and widening it to reach three fixed regions inside one panel
//! would be a larger change to shared code than the thing it buys.

use crate::database_panel::DatabasePanel;
use gpui::{Axis, DragMoveEvent, Empty, MouseButton, MouseDownEvent, Pixels, Render, px};
use ui::design_metrics::split_handle as split_metrics;
use ui::{SplitGrip, prelude::*};

/// Where the tree stops and the scratch buffer starts, before anyone drags it.
/// About a dozen rows: enough for a connection and its tables without pushing
/// the grid off the bottom.
pub(crate) const DEFAULT_TREE_HEIGHT: Pixels = px(240.0);

/// Sized to about seven lines: a statement, plus room to think.
pub(crate) const DEFAULT_SQL_HEIGHT: Pixels = px(150.0);

/// How wide the table list stands in full screen, before anyone drags it.
/// Enough for a schema-qualified table name without wrapping.
pub(crate) const DEFAULT_TREE_WIDTH: Pixels = px(330.0);

/// Below this a region is a sliver that cannot be read or dragged back, which
/// is a state the user cannot undo with the same gesture that caused it.
pub(crate) const MIN_REGION_HEIGHT: Pixels = px(56.0);

/// How tall a region may be dragged. Generous, and only a backstop: the panel's
/// own height is the real limit, and a region past it is shrunk by the flexbox
/// rather than by this.
const MAX_REGION_HEIGHT: Pixels = px(1200.0);

/// Narrower than this and a table name is unreadable, which is the only thing
/// the list is for.
const MIN_REGION_WIDTH: Pixels = px(160.0);

/// A backstop of the same kind as `MAX_REGION_HEIGHT`: past this the list is
/// eating the data it exists to open.
const MAX_REGION_WIDTH: Pixels = px(900.0);

/// The most of a side-by-side view the table list may take, however wide it
/// was dragged. A width chosen on a large display would otherwise leave a
/// laptop screen with the list and a sliver of data beside it.
const MAX_TREE_SHARE: f32 = 0.4;

/// How wide a side-by-side view has to be for a row's detail to stand beside
/// the rows. Narrower, the detail and the table list together leave the rows
/// too little to read, so the detail goes under them instead.
pub(crate) const ROW_DETAIL_BESIDE_WIDTH: Pixels = px(1100.0);

/// The rows keep at least this much height when the panel is short; the
/// table list gives way first, since it scrolls and the rows are what was asked
/// for.
pub(crate) const MIN_RESULTS_HEIGHT: Pixels = px(120.0);

/// The height a region was last drawn at. A region yields to a short panel, so
/// this can be less than the height it was dragged to, and a drag has to start
/// from what is on screen: from the stored height, the handle would stay put
/// while that crawled down to the drawn one.
#[derive(Clone, Default)]
pub(crate) struct DrawnHeight(std::rc::Rc<std::cell::Cell<Option<Pixels>>>);

impl DrawnHeight {
    /// `stored`, or the drawn height when that is less.
    fn fit(&self, stored: Pixels) -> Pixels {
        self.0.get().map_or(stored, |drawn| stored.min(drawn))
    }

    /// Forgets the measurement of a region not drawn at a height a drag changes:
    /// the next drag would otherwise keep a stale one.
    pub(crate) fn clear(&self) {
        self.0.set(None);
    }

    /// Measures the element it is a child of, taking no room and no input.
    /// Read on the next drag rather than redrawn for, so it records without a
    /// notify.
    pub(crate) fn measure(&self) -> gpui::AnyElement {
        let drawn = self.0.clone();
        gpui::canvas(
            move |bounds, _, _| drawn.set(Some(bounds.size.height)),
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

/// The width the table list is drawn at: the one it was given, held to its
/// share of the view.
pub(crate) fn fitted_tree_width(width: Pixels, measured: Option<Pixels>) -> Pixels {
    match measured {
        Some(measured) => width.min((measured * MAX_TREE_SHARE).max(MIN_REGION_WIDTH)),
        None => width,
    }
}

pub(crate) const LAYOUT_KEY: &str = "database-column-layout";

/// Which boundary is being dragged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Split {
    /// Between the connection tree and the scratch buffer.
    TreeAndSql,
    /// Between the scratch buffer and the results.
    SqlAndResults,
    /// Between the table list and the data and statement beside it. Full screen
    /// only, and the one boundary here that is a vertical line.
    TreeAndBody,
}

impl Split {
    /// Whether the boundary is a vertical line, and therefore whether a drag
    /// along it is measured on the pointer's x rather than its y.
    pub(crate) fn is_vertical(self) -> bool {
        matches!(self, Split::TreeAndBody)
    }
}

/// The payload GPUI carries for the length of a drag. Empty on purpose -- the
/// handle is the thing being moved, and a preview drawn under the pointer would
/// be a second thing to look at.
#[derive(Clone, Copy)]
pub(crate) struct DraggedSplit(pub(crate) Split);

impl Render for DraggedSplit {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl DatabasePanel {
    /// Applies one step of a drag.
    ///
    /// By delta from the last position rather than from the pointer's absolute
    /// place in the window: a region's own bounds are not known here, and
    /// tracking them would mean measuring on every frame to answer a question
    /// only asked while a handle is held.
    pub(crate) fn drag_split(&mut self, split: Split, pointer: Pixels, cx: &mut Context<Self>) {
        let previous = match self.split_drag {
            Some((dragged, last)) if dragged == split => Some(last),
            _ => None,
        };
        self.split_drag = Some((split, pointer));

        // The first move of a drag only sets the reference the rest measure
        // against. Moving on it would jump the region by the distance from
        // wherever the pointer last was. It is also where both stacked regions
        // take the height they are drawn at: with either squeezed, moving one
        // handle changes how much the other yields, and the handle jumps.
        let Some(last) = previous else {
            if !self.side_by_side() {
                self.tree_height = self.drawn_tree_height.fit(self.tree_height);
            }
            self.sql_height = self.drawn_sql_height.fit(self.sql_height);
            return;
        };

        // The list's drag starts from the width it is drawn at, not the one
        // stored: on a narrow view the two differ, and moving from the stored
        // one would leave the handle still under the pointer for the whole gap.
        let side_by_side = self.side_by_side();
        if split == Split::TreeAndBody {
            self.tree_width = fitted_tree_width(self.tree_width, self.measured_width);
        }
        let (size, minimum, maximum) = match split {
            Split::TreeAndSql => (&mut self.tree_height, MIN_REGION_HEIGHT, MAX_REGION_HEIGHT),
            Split::SqlAndResults => (&mut self.sql_height, MIN_REGION_HEIGHT, MAX_REGION_HEIGHT),
            Split::TreeAndBody => (
                &mut self.tree_width,
                MIN_REGION_WIDTH,
                fitted_tree_width(MAX_REGION_WIDTH, self.measured_width),
            ),
        };
        // Side by side, the statement sits under its handle rather than over
        // it, so the handle is its top edge and moving it down takes height
        // away. Every other stored size belongs to the region before its handle.
        let travelled = pointer - last;
        let delta = if split == Split::SqlAndResults && side_by_side {
            -travelled
        } else {
            travelled
        };
        *size = (*size + delta).clamp(minimum, maximum);

        self.persist_layout(cx);
        cx.notify();
    }

    /// A double click puts a region back where it started, which is the only
    /// way out of a layout someone has dragged into a corner.
    fn reset_split(&mut self, split: Split, cx: &mut Context<Self>) {
        match split {
            Split::TreeAndSql => self.tree_height = DEFAULT_TREE_HEIGHT,
            Split::SqlAndResults => self.sql_height = DEFAULT_SQL_HEIGHT,
            Split::TreeAndBody => self.tree_width = DEFAULT_TREE_WIDTH,
        }
        self.persist_layout(cx);
        cx.notify();
    }

    /// The width goes under its own key rather than as a third entry in the
    /// heights list: that list is read positionally, and a width sitting in it
    /// would be read back as a height by any build that predates this.
    fn persist_layout(&mut self, cx: &mut Context<Self>) {
        let heights = vec![f32::from(self.tree_height), f32::from(self.sql_height)];
        let tree_width = f32::from(self.tree_width);
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.persist_workspace_state(LAYOUT_KEY, "heights", &heights, cx);
                workspace.persist_workspace_state(LAYOUT_KEY, "tree-width", &tree_width, cx);
            })
            .ok();
    }

    /// The grab strip between two regions.
    pub(crate) fn render_split_handle(
        &self,
        split: Split,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = match split {
            Split::TreeAndSql => "database-split-tree",
            Split::SqlAndResults => "database-split-sql",
            Split::TreeAndBody => "database-split-body",
        };
        let vertical = split.is_vertical();
        // `split_drag` outlives the drag (it is cleared when the next one
        // starts), so the active drag is what says the grip is held now.
        let dragging =
            cx.has_active_drag() && self.split_drag.is_some_and(|(dragged, _)| dragged == split);

        let panel = cx.weak_entity();

        div()
            .id(id)
            .debug_selector(|| id.into())
            .flex_none()
            .map(|handle| {
                if vertical {
                    handle
                        .w(px(split_metrics::SIZE))
                        .h_full()
                        .cursor_col_resize()
                        .child(SplitGrip::new(Axis::Horizontal).highlighted(dragging))
                } else {
                    handle
                        .h(px(split_metrics::SIZE))
                        .w_full()
                        .cursor_row_resize()
                        .child(SplitGrip::new(Axis::Vertical).highlighted(dragging))
                }
            })
            .on_drag(DraggedSplit(split), move |dragged, _offset, _window, cx| {
                // Cleared here, at the *start* of a drag, rather than when the
                // last one ended: a drag released outside this handle never
                // reaches its mouse-up, and a reference left over from then
                // would make this grab jump by the distance between the two.
                panel.update(cx, |panel, _cx| panel.split_drag = None).ok();
                cx.stop_propagation();
                cx.new(|_| *dragged)
            })
            // Claimed so the drag does not also reach the tree row underneath,
            // which would open a connection every time a handle is grabbed.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _window, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseUpEvent, _window, cx| {
                    if event.click_count == 2 {
                        this.reset_split(split, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .occlude()
    }

    /// Routes a drag-move to the handle it belongs to.
    pub(crate) fn on_split_dragged(
        &mut self,
        event: &DragMoveEvent<DraggedSplit>,
        cx: &mut Context<Self>,
    ) {
        let DraggedSplit(split) = *event.drag(cx);
        let pointer = if split.is_vertical() {
            event.event.position.x
        } else {
            event.event.position.y
        };
        self.drag_split(split, pointer, cx);
    }

    /// The heights this project was last left with.
    ///
    /// Read once at load, like the pins: nothing else writes them.
    pub(crate) fn saved_heights(heights: Option<Vec<f32>>) -> (Pixels, Pixels) {
        let read = |index: usize, fallback: Pixels| {
            heights
                .as_ref()
                .and_then(|heights| heights.get(index).copied())
                .filter(|height| height.is_finite() && *height > 0.0)
                .map_or(fallback, px)
                .clamp(MIN_REGION_HEIGHT, MAX_REGION_HEIGHT)
        };
        (read(0, DEFAULT_TREE_HEIGHT), read(1, DEFAULT_SQL_HEIGHT))
    }

    /// How wide this project last left the table list, held to the same limits
    /// a drag is: nothing validates what is in the key-value store.
    pub(crate) fn saved_tree_width(width: Option<f32>) -> Pixels {
        width
            .filter(|width| width.is_finite() && *width > 0.0)
            .map_or(DEFAULT_TREE_WIDTH, px)
            .clamp(MIN_REGION_WIDTH, MAX_REGION_WIDTH)
    }
}

impl DatabasePanel {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_or_partial_saved_heights_fall_back_rather_than_collapse() {
        assert_eq!(
            DatabasePanel::saved_heights(None),
            (DEFAULT_TREE_HEIGHT, DEFAULT_SQL_HEIGHT)
        );
        assert_eq!(
            DatabasePanel::saved_heights(Some(vec![300.0])).1,
            DEFAULT_SQL_HEIGHT,
            "a truncated record must not take the second region down with it"
        );
    }

    /// The key-value store is not a schema and nothing validates what lands in
    /// it. A zero or a NaN here would draw a region nobody can grab to undo it.
    #[test]
    fn a_nonsensical_saved_height_is_ignored() {
        for bad in [0.0, -50.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                DatabasePanel::saved_heights(Some(vec![bad, bad])),
                (DEFAULT_TREE_HEIGHT, DEFAULT_SQL_HEIGHT),
                "{bad} is not a height"
            );
        }
    }

    #[test]
    fn a_nonsensical_or_absent_saved_tree_width_is_ignored() {
        assert_eq!(DatabasePanel::saved_tree_width(None), DEFAULT_TREE_WIDTH);
        for bad in [0.0, -50.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                DatabasePanel::saved_tree_width(Some(bad)),
                DEFAULT_TREE_WIDTH,
                "{bad} is not a width"
            );
        }
        assert_eq!(
            DatabasePanel::saved_tree_width(Some(9.0)),
            MIN_REGION_WIDTH,
            "a width too narrow to read a table name is brought back"
        );
    }

    #[test]
    fn the_table_list_keeps_to_its_share_of_a_narrow_view() {
        assert_eq!(
            fitted_tree_width(px(600.), Some(px(800.))),
            px(320.),
            "a list dragged wide on a large display gives way on a small one"
        );
        assert_eq!(
            fitted_tree_width(DEFAULT_TREE_WIDTH, Some(px(1600.))),
            DEFAULT_TREE_WIDTH,
            "a list within its share is drawn as it was left"
        );
        assert_eq!(
            fitted_tree_width(px(600.), Some(px(200.))),
            MIN_REGION_WIDTH,
            "never narrower than a table name can be read in"
        );
        assert_eq!(fitted_tree_width(px(600.), None), px(600.));
    }

    #[test]
    fn a_saved_height_beyond_the_limits_is_brought_back_inside_them() {
        let (tree, sql) = DatabasePanel::saved_heights(Some(vec![4.0, 99_000.0]));
        assert_eq!(tree, MIN_REGION_HEIGHT);
        assert_eq!(sql, MAX_REGION_HEIGHT);
    }
}
