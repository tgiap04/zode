//! The bar item's row, laid out in the room the status bar leaves it.
//!
//! The element asks for the width of every chip in full and may shrink, so the
//! width it is given is the room there is; the form is chosen from that while
//! it is being placed, in the same frame. What it asks for never depends on the
//! form chosen, so one window width gives one row: there is nothing to feed
//! back and redraw.

use gpui::{
    AnyElement, AvailableSpace, Bounds, ContentMask, ElementId, GlobalElementId,
    InspectorElementId, LayoutId, Style, size,
};
use ui::{ButtonSize, design_metrics::overlay, prelude::*};

use crate::{
    usage_bar_marks::render_unit_word,
    usage_fit::{ChipSize, Fit, LEVELS, RowSizes, fit, row_width},
    usage_overflow_chip::widest_overflow_pill,
    usage_row_contents::{RowContents, refresh_button, trigger},
};

/// How much more than its neighbours the item shrinks, so that it is the one
/// to give way for as long as it can.
const SHRINKS_FIRST: f32 = 10_000.;

/// What a width may lose to the rounding of positions to whole device pixels.
const ROUNDING: f32 = 0.5;

/// The width to ask for so that a row of `row` beside `around` fits in what is
/// then given.
fn wanted_width(around: f32, row: f32) -> f32 {
    // Layout rounds edges to device pixels, so a width may come back up to one
    // of them short, which is one logical pixel at a scale of one.
    (around + row).ceil() + 1.
}

/// What the chips may take of a width of `granted`.
fn room_in(granted: f32, around: f32) -> f32 {
    granted - around + ROUNDING
}

/// The width `element` takes on one line with all the room it likes.
fn natural_width(element: impl IntoElement, window: &mut Window, cx: &mut App) -> f32 {
    let mut line = h_flex()
        .font_ui(cx)
        .whitespace_nowrap()
        .child(element)
        .into_any_element();
    let unbounded = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
    f32::from(line.layout_as_root(unbounded, window, cx).width)
}

pub(crate) struct FittedRow {
    contents: RowContents,
}

/// What was measured before the room was known.
pub(crate) struct Measured {
    /// Each full chip.
    full: Vec<f32>,
    unit_word: f32,
    /// The trigger's padding, the refresh button and the space before it.
    around: f32,
}

impl FittedRow {
    pub(crate) fn new(contents: RowContents) -> Self {
        Self { contents }
    }

    fn widths(&self, level: usize, window: &mut Window, cx: &mut App) -> Vec<f32> {
        (0..self.contents.level(level, cx).len())
            .filter_map(|index| {
                let chip = self.contents.chip(level, index, cx)?;
                Some(natural_width(chip, window, cx))
            })
            .collect()
    }

    /// The chips at their full widths, before any narrower form is measured.
    fn full_sizes(&self, widths: &[f32]) -> Vec<ChipSize> {
        widths
            .iter()
            .zip(&self.contents.full)
            .map(|(width, chip)| ChipSize {
                widths: [*width; 3],
                percentage: [chip.percentage; 3],
                urgent: chip.urgent,
            })
            .collect()
    }

    /// Which chips stay, and in what form, in `room`.
    fn choose(
        &self,
        measured: &Measured,
        room: f32,
        window: &mut Window,
        cx: &mut App,
    ) -> (Fit, f32) {
        let gap = self.contents.gap();
        let mut sizes = self.full_sizes(&measured.full);
        let count = sizes.len();
        let mut row = RowSizes {
            gap,
            unit_word: measured.unit_word,
            more: 0.,
        };
        // Most bars are wide enough, and then nothing else is worth measuring.
        if row_width(&sizes, &row, 0) <= room {
            let all = Fit {
                level: LEVELS[0],
                shown: (0..count).collect(),
                folded: Vec::new(),
            };
            return (all, 0.);
        }
        for level in 1..LEVELS.len() {
            let widths = self.widths(level, window, cx);
            let chips = self.contents.level(level, cx);
            for ((size, width), chip) in sizes.iter_mut().zip(widths).zip(chips) {
                size.widths[level] = width;
                size.percentage[level] = chip.percentage;
            }
        }
        row.more = natural_width(widest_overflow_pill(count), window, cx).ceil();
        (fit(&sizes, &row, room), row.more)
    }
}

impl IntoElement for FittedRow {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// The part of the window the row may draw in: its own bounds and a little
/// more, for the rims of what is pressed.
fn clip(bounds: Bounds<Pixels>) -> Option<ContentMask<Pixels>> {
    Some(ContentMask {
        bounds: bounds.dilate(px(overlay::USAGE_CLIP_MARGIN)),
    })
}

impl Element for FittedRow {
    type RequestLayoutState = Measured;
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Measured) {
        let full = self.widths(0, window, cx);
        let unit_word = natural_width(render_unit_word(self.contents.percent), window, cx);
        let gap = self.contents.gap();
        let around = natural_width(trigger(Vec::new(), gap), window, cx)
            + f32::from(rems_from_px(overlay::STATUS_BAR_ITEM_GAP).to_pixels(window.rem_size()))
            + natural_width(
                refresh_button(
                    self.contents.indicator.clone(),
                    false,
                    self.contents.by_hand,
                ),
                window,
                cx,
            );

        let sizes = self.full_sizes(&full);
        let row = RowSizes {
            gap,
            unit_word,
            more: 0.,
        };
        let wanted = wanted_width(around, row_width(&sizes, &row, 0));

        let mut style = Style::default();
        style.size.width = px(wanted).into();
        style.size.height = ButtonSize::None.rems().into();
        style.min_size.width = px(overlay::USAGE_AREA_MIN_WIDTH).into();
        style.flex_shrink = SHRINKS_FIRST;
        let layout_id = window.request_layout(style, [], cx);
        (
            layout_id,
            Measured {
                full,
                unit_word,
                around,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        measured: &mut Measured,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let room = room_in(f32::from(bounds.size.width), measured.around);
        let (chosen, pill_width) = self.choose(measured, room, window, cx);
        let row = self.contents.row(&chosen, pill_width, cx);
        let mut element = h_flex()
            .h(bounds.size.height)
            .font_ui(cx)
            .whitespace_nowrap()
            .child(row)
            .into_any_element();
        let space = size(
            AvailableSpace::MaxContent,
            AvailableSpace::Definite(bounds.size.height),
        );
        window.with_content_mask(clip(bounds), |window| {
            element.prepaint_as_root(bounds.origin, space, window, cx);
        });
        element
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _measured: &mut Measured,
        element: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(clip(bounds), |window| element.paint(window, cx));
    }
}

#[cfg(test)]
#[path = "usage_fitted_row_tests.rs"]
mod tests;
