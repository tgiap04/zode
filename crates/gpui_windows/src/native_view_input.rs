//! Takes the mouse from native views (webviews) where something the window
//! draws covers part of them.
//!
//! DirectComposition shows the window's content above its child windows, so an
//! overlay is seen over a webview, but Windows still sends the mouse to the
//! child window under it. A child given a window region without the covered
//! parts gives those points back: hit-testing skips a window, and everything
//! inside it (WebView2's own windows, in another process), where the point is
//! outside its region, so the click reaches this window.

use std::cell::RefCell;

use ::util::ResultExt as _;
use collections::HashMap;
use gpui::{Bounds, Pixels};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, MapWindowPoints, RGN_DIFF, RGN_ERROR, SetWindowRgn,
    },
    UI::WindowsAndMessaging::{GW_CHILD, GW_HWNDNEXT, GetWindow, GetWindowRect},
};

#[derive(Default)]
pub(crate) struct NativeViewInput {
    /// Where native views must not take the mouse, in the window's logical
    /// coordinates.
    blocked: RefCell<Vec<Bounds<Pixels>>>,
    /// The region last given to each child, so an unchanged frame makes no
    /// calls.
    applied: RefCell<HashMap<isize, AppliedRegion>>,
}

#[derive(Clone, Debug, PartialEq)]
struct AppliedRegion {
    size: (i32, i32),
    cutouts: Vec<RECT>,
}

impl NativeViewInput {
    pub(crate) fn block(&self, parent: HWND, regions: &[Bounds<Pixels>], scale_factor: f32) {
        *self.blocked.borrow_mut() = regions.to_vec();
        self.follow_children(parent, scale_factor);
    }

    /// Gives every child window the region it should have now. Also called
    /// after each frame: a native view moves after the frame that laid it
    /// out, and its region is relative to where it is.
    pub(crate) fn follow_children(&self, parent: HWND, scale_factor: f32) {
        let blocked = self.blocked.borrow();
        let mut applied = self.applied.borrow_mut();
        if blocked.is_empty() && applied.is_empty() {
            return;
        }
        let mut next = HashMap::default();
        for child in direct_children(parent) {
            let Some(child_rect) = rect_in_parent(parent, child) else {
                continue;
            };
            let region = AppliedRegion {
                size: (
                    child_rect.right - child_rect.left,
                    child_rect.bottom - child_rect.top,
                ),
                cutouts: cutouts_for_child(child_rect, &blocked, scale_factor),
            };
            let key = child.0 as isize;
            let previous = applied.remove(&key);
            let unchanged = match &previous {
                Some(previous) => *previous == region,
                None => region.cutouts.is_empty(),
            };
            if !unchanged {
                set_region(child, &region);
            }
            if !region.cutouts.is_empty() {
                next.insert(key, region);
            }
        }
        *applied = next;
    }
}

/// The parts of `blocked` over the child at `child` (in the parent's client
/// pixels), relative to the child.
///
/// A region holding the whole child is left out: GPUI sends one when the
/// whole view is covered (by a menu, a modal, a drag), and its owner takes
/// that view's input itself. Cutting all of it away would also stop the view
/// from being drawn, and a page under a small menu would vanish.
///
/// "Whole" allows a pixel on each side: the native view is placed with its
/// position and size each rounded to the nearest pixel, while a region is
/// rounded outward from its edges, and at a fractional scale the two can
/// differ by one. Such a region would cut away all of the view but a strip.
fn cutouts_for_child(child: RECT, blocked: &[Bounds<Pixels>], scale_factor: f32) -> Vec<RECT> {
    let (width, height) = (child.right - child.left, child.bottom - child.top);
    blocked
        .iter()
        .filter_map(|bounds| {
            let to_device =
                |value: Pixels, round: fn(f32) -> f32| round(value.as_f32() * scale_factor) as i32;
            let left = to_device(bounds.origin.x, f32::floor) - child.left;
            let top = to_device(bounds.origin.y, f32::floor) - child.top;
            let right = to_device(bounds.origin.x + bounds.size.width, f32::ceil) - child.left;
            let bottom = to_device(bounds.origin.y + bounds.size.height, f32::ceil) - child.top;
            let cutout = RECT {
                left: left.max(0),
                top: top.max(0),
                right: right.min(width),
                bottom: bottom.min(height),
            };
            let empty = cutout.left >= cutout.right || cutout.top >= cutout.bottom;
            let whole = cutout.left <= 1
                && cutout.top <= 1
                && cutout.right >= width - 1
                && cutout.bottom >= height - 1;
            (!empty && !whole).then_some(cutout)
        })
        .collect()
}

fn direct_children(parent: HWND) -> impl Iterator<Item = HWND> {
    // SAFETY: GetWindow only reads the window list.
    let first = unsafe { GetWindow(parent, GW_CHILD) }.ok();
    std::iter::successors(first, |child| {
        unsafe { GetWindow(*child, GW_HWNDNEXT) }.ok()
    })
}

fn rect_in_parent(parent: HWND, child: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: both handles are windows this thread owns or reads; the points
    // are a local buffer.
    unsafe {
        GetWindowRect(child, &mut rect).ok()?;
        let mut points = [
            POINT {
                x: rect.left,
                y: rect.top,
            },
            POINT {
                x: rect.right,
                y: rect.bottom,
            },
        ];
        MapWindowPoints(None, Some(parent), &mut points);
        Some(RECT {
            left: points[0].x,
            top: points[0].y,
            right: points[1].x,
            bottom: points[1].y,
        })
    }
}

fn set_region(child: HWND, region: &AppliedRegion) {
    // SAFETY: every region made here is either handed to the system by a
    // successful SetWindowRgn, which then owns it, or deleted.
    unsafe {
        if region.cutouts.is_empty() {
            if SetWindowRgn(child, None, true) == 0 {
                log::error!("could not give a native view back its whole input region");
            }
            return;
        }
        let (width, height) = region.size;
        let shape = CreateRectRgn(0, 0, width, height);
        for cutout in &region.cutouts {
            let hole = CreateRectRgn(cutout.left, cutout.top, cutout.right, cutout.bottom);
            if CombineRgn(Some(shape), Some(shape), Some(hole), RGN_DIFF) == RGN_ERROR {
                log::error!("could not cut a covered part out of a native view's region");
            }
            DeleteObject(hole.into()).ok().log_err();
        }
        if SetWindowRgn(child, Some(shape), true) == 0 {
            log::error!("could not give a native view its input region");
            DeleteObject(shape.into()).ok().log_err();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_panel_over_part_of_the_view_is_cut_out_relative_to_it() {
        let child = rect(100, 50, 900, 650);
        let cutouts = cutouts_for_child(child, &[bounds(300., 200., 200., 100.)], 1.);
        assert_eq!(cutouts, vec![rect(200, 150, 400, 250)]);
    }

    #[test]
    fn scaling_rounds_outward_so_no_covered_pixel_stays_with_the_view() {
        let child = rect(0, 0, 1000, 1000);
        let cutouts = cutouts_for_child(child, &[bounds(10.3, 10.3, 20.2, 20.2)], 1.5);
        assert_eq!(cutouts, vec![rect(15, 15, 46, 46)]);
    }

    #[test]
    fn a_panel_reaching_past_the_view_is_clipped_to_it() {
        let child = rect(100, 100, 500, 500);
        let cutouts = cutouts_for_child(child, &[bounds(400., 50., 300., 200.)], 1.);
        assert_eq!(cutouts, vec![rect(300, 0, 400, 150)]);
    }

    #[test]
    fn a_region_off_the_view_cuts_nothing() {
        let child = rect(100, 100, 500, 500);
        let cutouts = cutouts_for_child(child, &[bounds(600., 600., 50., 50.)], 1.);
        assert!(cutouts.is_empty());
    }

    /// A hidden window with one child, as a webview's container sits in the
    /// editor's window.
    struct Windows {
        parent: HWND,
        child: HWND,
    }

    impl Windows {
        fn new() -> Self {
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, WINDOW_EX_STYLE, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
            };
            use windows::core::w;
            // SAFETY: plain STATIC windows, destroyed on drop.
            unsafe {
                let parent = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    None,
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    1000,
                    800,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("parent window");
                let child = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    None,
                    WS_CHILD | WS_VISIBLE,
                    100,
                    50,
                    600,
                    400,
                    Some(parent),
                    None,
                    None,
                    None,
                )
                .expect("child window");
                Self { parent, child }
            }
        }

        /// Whether the child takes the mouse at a point in its own pixels.
        fn child_takes(&self, x: i32, y: i32) -> bool {
            use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion, RGN_ERROR};
            // SAFETY: the region is made and deleted here.
            unsafe {
                let region = CreateRectRgn(0, 0, 0, 0);
                let kind = GetWindowRgn(self.child, region);
                let takes = kind == RGN_ERROR || PtInRegion(region, x, y).as_bool();
                DeleteObject(region.into()).ok().expect("region deleted");
                takes
            }
        }

        fn move_child(&self, x: i32, y: i32) {
            use windows::Win32::UI::WindowsAndMessaging::{SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};
            // SAFETY: the child is alive until drop.
            unsafe { SetWindowPos(self.child, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER) }
                .expect("child moved");
        }
    }

    impl Drop for Windows {
        fn drop(&mut self) {
            use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
            // SAFETY: the parent was made by this test; its child goes with it.
            unsafe { DestroyWindow(self.parent) }.ok();
        }
    }

    #[test]
    fn a_covered_part_of_a_child_window_stops_taking_the_mouse() {
        let windows = Windows::new();
        let input = NativeViewInput::default();
        assert!(windows.child_takes(250, 200));

        input.block(windows.parent, &[bounds(300., 200., 200., 100.)], 1.);
        assert!(!windows.child_takes(250, 200), "under the panel");
        assert!(windows.child_takes(50, 50), "beside the panel");

        input.block(windows.parent, &[], 1.);
        assert!(windows.child_takes(250, 200), "the panel closed");
    }

    #[test]
    fn a_child_that_moved_gets_its_cutout_where_the_panel_now_is() {
        let windows = Windows::new();
        let input = NativeViewInput::default();
        input.block(windows.parent, &[bounds(300., 200., 200., 100.)], 1.);

        windows.move_child(200, 50);
        input.follow_children(windows.parent, 1.);
        assert!(
            !windows.child_takes(150, 200),
            "under the panel after the move"
        );
        assert!(windows.child_takes(350, 200), "where the cutout was before");
    }

    /// At 150%, a view at x = 255 and 601 wide is placed from round(382.5)
    /// = 383 and round(901.5) = 902 pixels wide, so it ends at 1285; its own
    /// bounds rounded outward end at ceil(1284) = 1284.
    #[test]
    fn the_whole_view_at_a_fractional_scale_is_left_to_its_owner() {
        let child = rect(383, 0, 1285, 900);
        let cutouts = cutouts_for_child(child, &[bounds(255., 0., 601., 600.)], 1.5);
        assert!(cutouts.is_empty(), "{cutouts:?}");
    }

    #[test]
    fn a_region_holding_the_whole_view_is_left_to_its_owner() {
        let child = rect(100, 100, 500, 500);
        let cutouts = cutouts_for_child(child, &[bounds(50., 50., 600., 600.)], 1.);
        assert!(cutouts.is_empty());
    }
}
