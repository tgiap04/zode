use gpui::TestAppContext;

use super::*;

const RED_SQUARE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;

/// The pixels of the red square: twice as many a side as it is shown with.
const BYTES_OF_CANVAS: u64 = 16 * 16 * 4;

#[gpui::test]
async fn test_every_svg_pays_for_its_whole_canvas(cx: &mut TestAppContext) {
    cx.set_global(SvgQueue::with_budget(2 * BYTES_OF_CANVAS));
    let mut views: Vec<_> = (0..3)
        .map(|_| cx.update(|cx| cx.new(|cx| SvgView::live(RED_SQUARE, cx))))
        .collect();
    cx.run_until_parked();

    let is_drawn = |view: &Entity<SvgView>, cx: &mut TestAppContext| {
        view.read_with(cx, |view, _| view.picture().is_some())
    };
    assert!(is_drawn(&views[0], cx) && is_drawn(&views[1], cx));
    let refused = views[2].read_with(cx, |view, _| view.shown());
    assert_eq!(
        refused,
        "The picture is not shown: the SVG pictures on screen leave no room for it."
    );

    // One that is gone makes room.
    views.remove(0);
    cx.run_until_parked();
    let next = cx.update(|cx| cx.new(|cx| SvgView::live(RED_SQUARE, cx)));
    cx.run_until_parked();
    assert!(is_drawn(&next, cx));
}

#[gpui::test]
async fn test_a_view_that_is_dropped_leaves_the_queue(cx: &mut TestAppContext) {
    let started = painting::drawings_started();
    let first = cx.update(|cx| cx.new(|cx| SvgView::live(RED_SQUARE, cx)));
    let second = cx.update(|cx| cx.new(|cx| SvgView::live(RED_SQUARE, cx)));
    // The app lets go of a dropped view at the end of an update.
    cx.update(|_| drop(first));
    cx.run_until_parked();

    assert!(second.read_with(cx, |view, _| view.picture().is_some()));
    assert_eq!(painting::drawings_started() - started, 1);
}
