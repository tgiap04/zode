//! A column of rows inside a page that scrolls, of which only those in view
//! are built. GPUI's lists do that only where they scroll themselves.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Style, Window, point, px, relative, size,
};

/// How far outside the view rows are built, so that scrolling does not show a
/// gap.
const OVERDRAW: Pixels = px(200.);

type RenderRow = Box<dyn Fn(usize, &mut Window, &mut App) -> AnyElement>;

/// `count` rows of any height. `keep` is built in view or not: the row with
/// the box somebody types in, which would lose the focus otherwise.
pub fn rows_in_view(
    id: impl Into<ElementId>,
    count: usize,
    keep: Option<usize>,
    render: impl Fn(usize, &mut Window, &mut App) -> AnyElement + 'static,
) -> RowsInView {
    RowsInView {
        id: id.into(),
        count,
        keep,
        render: Box::new(render),
    }
}

pub struct RowsInView {
    id: ElementId,
    count: usize,
    keep: Option<usize>,
    render: RenderRow,
}

#[derive(Default)]
pub struct Heights {
    width: Pixels,
    /// `None` for a row that was not in view at this width yet.
    rows: Vec<Option<Pixels>>,
    /// What those are taken to be: as high as the lowest row that was.
    lowest: Option<Pixels>,
    line_height: Pixels,
}

impl Heights {
    fn of(&self, row: usize) -> Pixels {
        self.rows
            .get(row)
            .copied()
            .flatten()
            .or(self.lowest)
            .unwrap_or(self.line_height)
    }

    fn total(&self) -> Pixels {
        (0..self.rows.len()).fold(px(0.), |total, row| total + self.of(row))
    }

    fn measured(&mut self, row: usize, height: Pixels) {
        if let Some(measured) = self.rows.get_mut(row) {
            *measured = Some(height);
            self.lowest = Some(self.lowest.map_or(height, |lowest| lowest.min(height)));
        }
    }
}

impl IntoElement for RowsInView {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for RowsInView {
    type RequestLayoutState = Rc<RefCell<Heights>>;
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let heights = match id {
            Some(id) => window.with_element_state(id, |heights, _| {
                let heights: Rc<RefCell<Heights>> = heights.unwrap_or_default();
                (heights.clone(), heights)
            }),
            None => Default::default(),
        };
        {
            let mut heights = heights.borrow_mut();
            heights.line_height = window.line_height();
            if heights.rows.len() != self.count {
                heights.rows = vec![None; self.count];
            }
        }
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.flex_shrink = 0.;
        let layout = window.request_measured_layout(style, {
            let heights = heights.clone();
            move |known, available, _, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });
                size(width.unwrap_or_default(), heights.borrow().total())
            }
        });
        (layout, heights)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        heights: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let mut heights = heights.borrow_mut();
        let laid_out = heights.total();
        if heights.width != bounds.size.width {
            heights.width = bounds.size.width;
            heights.rows = vec![None; self.count];
        }
        let view = window.content_mask().bounds;
        let (from, to) = (view.top() - OVERDRAW, view.bottom() + OVERDRAW);
        let available = size(bounds.size.width.into(), AvailableSpace::MinContent);

        let mut rows = Vec::new();
        let mut top = bounds.top();
        for index in 0..self.count {
            let in_view = top < to && top + heights.of(index) > from;
            if in_view || self.keep == Some(index) {
                let mut row = (self.render)(index, window, cx);
                let height = row.layout_as_root(available, window, cx).height;
                row.prepaint_at(point(bounds.left(), top), window, cx);
                heights.measured(index, height);
                rows.push(row);
            }
            top += heights.of(index);
        }
        if heights.total() != laid_out {
            // The page was laid out for other heights: once more, when this
            // frame is done.
            let view = window.current_view();
            cx.defer(move |cx| cx.notify(view));
        }
        rows
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        rows: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui::{
        Context, InteractiveElement as _, ParentElement as _, Render, ScrollHandle,
        StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext, div,
    };

    use super::*;

    /// A page 400 pixels high with 1000 rows under a header, each 20 pixels
    /// high but every tenth, which is 50.
    struct Page {
        scroll: ScrollHandle,
        built: Rc<RefCell<Vec<usize>>>,
        keep: Rc<Cell<Option<usize>>>,
    }

    const HEIGHT_OF_ALL: f32 = 900. * 20. + 100. * 50.;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let built = self.built.clone();
            built.borrow_mut().clear();
            div()
                .id("page")
                .w(px(300.))
                .h(px(400.))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(div().h(px(100.)))
                .child(rows_in_view("rows", 1000, self.keep.get(), {
                    move |index, _, _| {
                        built.borrow_mut().push(index);
                        div()
                            .debug_selector(move || format!("row-{index}"))
                            .h(px(if index % 10 == 0 { 50. } else { 20. }))
                            .into_any_element()
                    }
                }))
        }
    }

    fn page(cx: &mut TestAppContext) -> (gpui::Entity<Page>, &mut VisualTestContext) {
        let (page, cx) = cx.add_window_view(|_, _| Page {
            scroll: ScrollHandle::new(),
            built: Rc::default(),
            keep: Rc::default(),
        });
        cx.run_until_parked();
        (page, cx)
    }

    fn scroll_to(page: &gpui::Entity<Page>, top: f32, cx: &mut VisualTestContext) -> Vec<usize> {
        page.update(cx, |page, cx| {
            page.scroll.set_offset(point(px(0.), px(-top)));
            cx.notify();
        });
        cx.run_until_parked();
        page.read_with(cx, |page, _| page.built.borrow().clone())
    }

    #[gpui::test]
    fn only_rows_in_view_are_built(cx: &mut TestAppContext) {
        let (page, cx) = page(cx);
        let built = scroll_to(&page, 0., cx);
        assert_eq!(built.first(), Some(&0));
        assert!(built.len() < 40, "{} rows for 400 pixels", built.len());

        let built = scroll_to(&page, 5000., cx);
        assert!(built.first().is_some_and(|first| *first > 100), "{built:?}");
        assert!(built.len() < 50, "{} rows for 400 pixels", built.len());
    }

    #[gpui::test]
    fn rows_follow_each_other_whatever_their_heights(cx: &mut TestAppContext) {
        let (page, cx) = page(cx);
        scroll_to(&page, 0., cx);
        let mut top = cx.debug_bounds("row-0").expect("in view").top();
        assert_eq!(top, px(100.), "under the header");
        for (row, height) in [("row-0", 50.), ("row-1", 20.), ("row-2", 20.)] {
            let bounds = cx.debug_bounds(row).expect("in view");
            assert_eq!(bounds.top(), top);
            assert_eq!(bounds.size.height, px(height));
            top = bounds.bottom();
        }
        // Once all were in view, the page is as long as they are.
        for step in 0..100 {
            scroll_to(&page, step as f32 * 300., cx);
        }
        let longest = page.read_with(cx, |page, _| page.scroll.max_offset().y);
        assert_eq!(longest, px(100. + HEIGHT_OF_ALL - 400.));
    }

    #[gpui::test]
    fn the_row_to_keep_is_built_out_of_view(cx: &mut TestAppContext) {
        let (page, cx) = page(cx);
        page.update(cx, |page, _| page.keep.set(Some(3)));
        let built = scroll_to(&page, 5000., cx);
        assert_eq!(built.first(), Some(&3));
        assert!(built.get(1).is_some_and(|next| *next > 100), "{built:?}");
    }
}
