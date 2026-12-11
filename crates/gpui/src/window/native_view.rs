use crate::{App, Bounds, ContentMask, Hitbox, HitboxBehavior, Pixels, Point, Window};
use collections::FxHashMap;
use std::{
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

/// Identifies a platform-native view (such as a webview) that an element
/// positions inside a GPUI window.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NativeViewId(u64);

impl NativeViewId {
    /// Allocates an id that is unique for the lifetime of the process.
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Default for NativeViewId {
    fn default() -> Self {
        Self::new()
    }
}

/// Where a native view should be and whether it may be shown, as decided once
/// a whole frame has been laid out.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct NativeViewState {
    /// The part of the view's bounds that is not clipped away, in window coordinates.
    pub bounds: Bounds<Pixels>,
    /// False when the view was not drawn this frame (its tab is hidden, its pane
    /// closed) or when it is clipped away entirely.
    pub visible: bool,
    /// True when something GPUI draws on top of the view (a menu, modal, toast,
    /// tooltip or a drag) overlaps it. The view stays on screen beneath it, but
    /// must not take the mouse: clicks there belong to what covers it, or
    /// dismiss it.
    pub occluded: bool,
}

impl NativeViewState {
    /// Whether the native view is on screen with nothing drawn over it, so it
    /// takes the mouse and sets the cursor there.
    pub fn takes_input(&self) -> bool {
        self.visible && !self.occluded
    }
}

/// Called after a frame with the view's new state, only when it changed.
pub type NativeViewListener = Rc<dyn Fn(NativeViewState, &mut Window, &mut App)>;

#[derive(Clone)]
pub(crate) struct NativeViewRequest {
    pub(crate) id: NativeViewId,
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) content_mask: ContentMask<Pixels>,
    /// How many hitboxes the frame held when the view was inserted. Every
    /// hitbox after this one was drawn later, so it sits on top of the view.
    pub(crate) hitbox_index: usize,
    pub(crate) listener: NativeViewListener,
}

/// Where hitboxes drawn over a shown, uncovered view take the mouse from it.
fn in_place_cutouts(
    request: &NativeViewRequest,
    state: &NativeViewState,
    hitboxes: &[Hitbox],
) -> impl Iterator<Item = Bounds<Pixels>> {
    let bounds = state.bounds;
    let shown = state.takes_input();
    hitboxes
        .get(request.hitbox_index..)
        .unwrap_or_default()
        .iter()
        .filter(move |hitbox| {
            shown && hitbox.visible && hitbox.behavior == HitboxBehavior::BlockMouseInPlace
        })
        .map(move |hitbox| {
            hitbox
                .bounds
                .intersect(&hitbox.content_mask.bounds)
                .intersect(&bounds)
        })
        .filter(|cutout| !cutout.is_empty())
}

/// What, besides hitboxes, is drawn on top of everything else this frame.
pub(crate) struct FrameOverlays {
    pub(crate) tooltip: Option<Bounds<Pixels>>,
    pub(crate) drag_active: bool,
    /// Whether the platform draws over a native view and can take its input
    /// in just some regions (see `PlatformWindow::can_draw_over_native_views`).
    /// Without it, a hitbox that blocks the mouse in place takes the whole
    /// view's input, as any blocking hitbox does.
    pub(crate) splits_native_view_input: bool,
}

pub(crate) fn compute_native_view_state(
    request: &NativeViewRequest,
    hitboxes: &[Hitbox],
    overlays: &FrameOverlays,
) -> NativeViewState {
    let bounds = request.bounds.intersect(&request.content_mask.bounds);
    let visible = !bounds.is_empty();
    let covers = |other: Bounds<Pixels>| !other.intersect(&bounds).is_empty();
    let blocks_the_view = |behavior: HitboxBehavior| match behavior {
        HitboxBehavior::Normal => false,
        HitboxBehavior::BlockMouse | HitboxBehavior::BlockMouseExceptScroll => true,
        HitboxBehavior::BlockMouseInPlace => !overlays.splits_native_view_input,
    };
    let occluded = visible
        && (overlays.drag_active
            || overlays.tooltip.is_some_and(covers)
            || hitboxes
                .get(request.hitbox_index..)
                .unwrap_or_default()
                .iter()
                // Layers that let the mouse through (drop targets, drag
                // trackers spanning the workspace) draw nothing over the view;
                // menus, popovers and modals all block the mouse.
                .filter(|hitbox| hitbox.visible && blocks_the_view(hitbox.behavior))
                .any(|hitbox| covers(hitbox.bounds.intersect(&hitbox.content_mask.bounds))));
    NativeViewState {
        bounds,
        visible,
        occluded,
    }
}

/// Moves a tooltip off the native views where it fits elsewhere in the window:
/// above the mouse, to its left, or both. A tooltip over a view would cover
/// its content and take its mouse for as long as it shows. Where no such place
/// exists the tooltip keeps its place.
pub(crate) fn place_tooltip_off_native_views(
    tooltip: Bounds<Pixels>,
    mouse_position: Point<Pixels>,
    window: Bounds<Pixels>,
    native_views: impl Iterator<Item = Bounds<Pixels>> + Clone,
) -> Bounds<Pixels> {
    let covers_a_view = |candidate: &Bounds<Pixels>| {
        native_views
            .clone()
            .any(|view| !view.intersect(candidate).is_empty())
    };
    if !covers_a_view(&tooltip) {
        return tooltip;
    }
    let above = mouse_position.y - tooltip.size.height - Pixels(1.);
    let left = mouse_position.x - tooltip.size.width - Pixels(1.);
    let candidates = [
        Point::new(tooltip.origin.x, above),
        Point::new(left, tooltip.origin.y),
        Point::new(left, above),
    ];
    candidates
        .into_iter()
        .map(|origin| Bounds::new(origin, tooltip.size))
        .find(|candidate| {
            candidate.origin.x >= window.left()
                && candidate.origin.y >= window.top()
                && candidate.right() <= window.right()
                && candidate.bottom() <= window.bottom()
                && !covers_a_view(candidate)
        })
        .unwrap_or(tooltip)
}

#[derive(Default)]
pub(crate) struct NativeViewHost {
    states: FxHashMap<NativeViewId, (NativeViewState, NativeViewListener)>,
    /// The bounds of the views on screen with something drawn over them, as
    /// last handed to the platform.
    blocked_regions: Vec<Bounds<Pixels>>,
    blocked_regions_changed: bool,
    /// The parts of uncovered views that something drawn over them keeps the
    /// mouse in; part of `blocked_regions`.
    cutouts: Vec<Bounds<Pixels>>,
}

impl NativeViewHost {
    /// Records the states of this frame's views and returns the listener calls
    /// owed for every state that changed, including views no longer drawn.
    pub(crate) fn update(
        &mut self,
        requests: &[NativeViewRequest],
        hitboxes: &[Hitbox],
        overlays: &FrameOverlays,
    ) -> Vec<(NativeViewListener, NativeViewState)> {
        let mut changes = Vec::new();
        let mut next_states = FxHashMap::default();
        let mut cutouts = Vec::new();
        for request in requests {
            let state = compute_native_view_state(request, hitboxes, overlays);
            if overlays.splits_native_view_input {
                cutouts.extend(in_place_cutouts(request, &state, hitboxes));
            }
            let changed = self
                .states
                .get(&request.id)
                .is_none_or(|(previous, _)| *previous != state);
            if changed {
                changes.push((request.listener.clone(), state));
            }
            next_states.insert(request.id, (state, request.listener.clone()));
        }
        for (id, (state, listener)) in self.states.drain() {
            if !next_states.contains_key(&id) && state.visible {
                changes.push((
                    listener,
                    NativeViewState {
                        visible: false,
                        occluded: false,
                        ..state
                    },
                ));
            }
        }
        self.states = next_states;
        let mut blocked_regions: Vec<_> = self
            .states
            .values()
            .filter(|(state, _)| state.visible && state.occluded)
            .map(|(state, _)| state.bounds)
            .chain(cutouts.iter().copied())
            .collect();
        self.cutouts = cutouts;
        blocked_regions.sort_by(|a, b| {
            (a.origin.x, a.origin.y, a.size.width, a.size.height)
                .partial_cmp(&(b.origin.x, b.origin.y, b.size.width, b.size.height))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if blocked_regions != self.blocked_regions {
            self.blocked_regions = blocked_regions;
            self.blocked_regions_changed = true;
        }
        changes
    }

    /// Where native views must not take the mouse, when that changed since
    /// the platform last heard.
    pub(crate) fn take_changed_blocked_regions(&mut self) -> Option<Vec<Bounds<Pixels>>> {
        std::mem::take(&mut self.blocked_regions_changed).then(|| self.blocked_regions.clone())
    }

    /// Whether the point is over a native view that takes the mouse. GPUI must
    /// not set the cursor there, or it would fight the view's own cursor.
    pub(crate) fn native_view_takes_input_at(&self, point: Point<Pixels>) -> bool {
        self.states
            .values()
            .any(|(state, _)| state.takes_input() && state.bounds.contains(&point))
            && !self.cutouts.iter().any(|cutout| cutout.contains(&point))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        StatefulInteractiveElement as _, Styled as _, TestAppContext, canvas, div, point,
        prelude::FluentBuilder as _, px, size,
    };
    use std::cell::RefCell;

    struct Host {
        id: NativeViewId,
        log: Rc<RefCell<Vec<NativeViewState>>>,
        show_view: bool,
        overlay: Option<Bounds<Pixels>>,
        yielding_overlay: bool,
        in_place_overlay: bool,
        /// A shadow on the overlay, and a yielding child inside it.
        overlay_shadow: Option<crate::BoxShadow>,
        nested_yielding: bool,
        hidden_overlay: bool,
        passthrough_layer: bool,
        clip_away: bool,
        invisible: bool,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let id = self.id;
            let log = self.log.clone();
            let listener: NativeViewListener =
                Rc::new(move |state, _window, _cx| log.borrow_mut().push(state));
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .id("content")
                        .absolute()
                        .left(px(10.))
                        .top(px(10.))
                        .size(px(100.))
                        .when(self.clip_away, |this| this.w(px(0.)))
                        .when(self.invisible, |this| this.invisible())
                        .overflow_hidden()
                        .when(self.show_view, |this| {
                            this.child(
                                canvas(
                                    move |bounds, window, _cx| {
                                        window.insert_native_view(id, bounds, listener)
                                    },
                                    |bounds, _, window, _| window.paint_native_view_hole(bounds),
                                )
                                .size(px(100.)),
                            )
                        }),
                )
                .when_some(self.overlay, |this, overlay| {
                    this.child(
                        div()
                            .id("overlay")
                            .absolute()
                            .left(overlay.origin.x)
                            .top(overlay.origin.y)
                            .size(overlay.size.width)
                            .h(overlay.size.height)
                            .occlude()
                            .when(self.in_place_overlay, |this| this.occlude_in_place())
                            .when(self.yielding_overlay, |this| this.yield_to_native_views())
                            .when_some(self.overlay_shadow.clone(), |this, shadow| {
                                this.shadow(vec![shadow])
                            })
                            .when(self.nested_yielding, |this| {
                                this.child(
                                    div()
                                        .id("nested")
                                        .size_full()
                                        .occlude()
                                        .yield_to_native_views(),
                                )
                            }),
                    )
                })
                .when(self.passthrough_layer, |this| {
                    this.child(
                        div()
                            .absolute()
                            .size_full()
                            .on_mouse_up(crate::MouseButton::Left, |_, _, _| {}),
                    )
                })
                .when(self.hidden_overlay, |this| {
                    this.child(
                        div()
                            .id("hidden-overlay")
                            .invisible()
                            .absolute()
                            .inset_0()
                            .on_click(|_, _, _| {})
                            .child(div().id("hidden-child").size_full().occlude()),
                    )
                })
        }
    }

    fn new_host(cx: &mut TestAppContext) -> (crate::Entity<Host>, &mut crate::VisualTestContext) {
        cx.add_window_view(|_, _| Host {
            id: NativeViewId::new(),
            log: Rc::default(),
            show_view: true,
            overlay: None,
            yielding_overlay: false,
            in_place_overlay: false,
            overlay_shadow: None,
            nested_yielding: false,
            hidden_overlay: false,
            passthrough_layer: false,
            clip_away: false,
            invisible: false,
        })
    }

    fn last_state(
        host: &crate::Entity<Host>,
        cx: &mut crate::VisualTestContext,
    ) -> NativeViewState {
        host.read_with(cx, |host, _| {
            *host.log.borrow().last().expect("listener was never called")
        })
    }

    #[crate::test]
    fn a_drawn_view_is_visible_and_not_occluded(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        let state = last_state(&host, cx);
        assert!(state.visible);
        assert!(!state.occluded);
        assert_eq!(state.bounds.size, size(px(100.), px(100.)));
    }

    #[crate::test]
    fn a_view_no_longer_drawn_becomes_invisible(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        host.update(cx, |host, cx| {
            host.show_view = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!last_state(&host, cx).visible);
    }

    #[crate::test]
    fn a_later_hitbox_overlapping_the_view_occludes_it(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.overlay = Some(Bounds::new(point(px(50.), px(50.)), size(px(20.), px(20.))));
            cx.notify();
        });
        cx.run_until_parked();
        let state = last_state(&host, cx);
        assert!(state.visible);
        assert!(state.occluded);
    }

    #[crate::test]
    fn an_element_that_yields_to_native_views_does_not_occlude_them(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.overlay = Some(Bounds::new(point(px(50.), px(50.)), size(px(20.), px(20.))));
            host.yielding_overlay = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            last_state(&host, cx).takes_input(),
            "a control that yields must not hide the view it overlaps"
        );
    }

    #[crate::test]
    fn an_invisible_element_over_the_view_does_not_occlude_it(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.hidden_overlay = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(last_state(&host, cx).takes_input());
    }

    #[crate::test]
    fn a_layer_that_lets_the_mouse_through_does_not_occlude(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.passthrough_layer = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(last_state(&host, cx).takes_input());
    }

    #[crate::test]
    fn a_later_hitbox_that_only_touches_the_edge_does_not_occlude(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.overlay = Some(Bounds::new(
                point(px(110.), px(10.)),
                size(px(20.), px(20.)),
            ));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!last_state(&host, cx).occluded);
    }

    #[crate::test]
    fn closing_the_overlay_shows_the_view_again(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.overlay = Some(Bounds::new(point(px(50.), px(50.)), size(px(20.), px(20.))));
            cx.notify();
        });
        cx.run_until_parked();
        host.update(cx, |host, cx| {
            host.overlay = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(last_state(&host, cx).takes_input());
    }

    fn painted_holes(cx: &mut crate::VisualTestContext) -> Vec<Bounds<Pixels>> {
        cx.update(|window, _| window.native_view_holes())
    }

    fn blocked_regions(cx: &mut crate::VisualTestContext) -> Vec<Bounds<Pixels>> {
        cx.update(|window, _| window.native_view_host.blocked_regions.clone())
    }

    #[crate::test]
    fn the_hole_lies_where_the_view_is_drawn(cx: &mut TestAppContext) {
        let (_host, cx) = new_host(cx);
        cx.run_until_parked();
        assert_eq!(
            painted_holes(cx),
            [Bounds::new(
                point(px(10.), px(10.)),
                size(px(100.), px(100.))
            )]
        );
    }

    #[crate::test]
    fn a_view_clipped_away_leaves_no_hole(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.clip_away = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(painted_holes(cx).is_empty());
    }

    #[crate::test]
    fn an_element_that_yields_to_native_views_stays_beneath_them(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        let overlay = Bounds::new(point(px(100.), px(100.)), size(px(20.), px(20.)));
        host.update(cx, |host, cx| {
            host.overlay = Some(overlay);
            host.yielding_overlay = true;
            cx.notify();
        });
        cx.run_until_parked();
        let view = Bounds::new(point(px(10.), px(10.)), size(px(100.), px(100.)));
        assert_eq!(
            painted_holes(cx),
            [view, overlay.intersect(&view)],
            "the view's hole is punched again over the part of the element on it"
        );
    }

    #[crate::test]
    fn yielding_elements_inside_one_another_punch_each_place_once(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        let overlay = Bounds::new(point(px(100.), px(100.)), size(px(20.), px(20.)));
        host.update(cx, |host, cx| {
            host.overlay = Some(overlay);
            host.yielding_overlay = true;
            host.nested_yielding = true;
            cx.notify();
        });
        cx.run_until_parked();
        let view = Bounds::new(point(px(10.), px(10.)), size(px(100.), px(100.)));
        let on_view = overlay.intersect(&view);
        assert_eq!(
            painted_holes(cx),
            [view, on_view, on_view],
            "one hole for each element over the view, not one per earlier hole"
        );
    }

    #[crate::test]
    fn a_yielding_element_keeps_its_shadow_beneath_native_views(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        let overlay = Bounds::new(point(px(80.), px(80.)), size(px(20.), px(20.)));
        host.update(cx, |host, cx| {
            host.overlay = Some(overlay);
            host.yielding_overlay = true;
            host.overlay_shadow = Some(crate::BoxShadow {
                color: crate::black(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(2.),
                spread_radius: px(1.),
            });
            cx.notify();
        });
        cx.run_until_parked();
        // Spread, three times the blur, and the larger offset: 1 + 6 + 2.
        let shadow = overlay.dilate(px(9.));
        let view = Bounds::new(point(px(10.), px(10.)), size(px(100.), px(100.)));
        assert_eq!(painted_holes(cx), [view, shadow.intersect(&view)]);
    }

    #[crate::test]
    fn a_covered_view_blocks_its_input_until_uncovered(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        assert!(blocked_regions(cx).is_empty());

        host.update(cx, |host, cx| {
            host.overlay = Some(Bounds::new(point(px(50.), px(50.)), size(px(20.), px(20.))));
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            blocked_regions(cx),
            [Bounds::new(
                point(px(10.), px(10.)),
                size(px(100.), px(100.))
            )],
            "the whole view stops taking the mouse, not just the covered part"
        );

        host.update(cx, |host, cx| {
            host.overlay = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(blocked_regions(cx).is_empty());
    }

    #[crate::test]
    fn an_in_place_overlay_takes_only_its_own_area_from_the_view(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        let overlay = Bounds::new(point(px(50.), px(50.)), size(px(100.), px(20.)));
        host.update(cx, |host, cx| {
            host.overlay = Some(overlay);
            host.in_place_overlay = true;
            cx.notify();
        });
        cx.run_until_parked();
        let takes_input_at = |cx: &mut crate::VisualTestContext, x: f32, y: f32| {
            cx.update(|window, _| {
                window
                    .native_view_host
                    .native_view_takes_input_at(point(px(x), px(y)))
            })
        };
        assert!(!last_state(&host, cx).occluded, "the view keeps the mouse");
        assert_eq!(
            blocked_regions(cx),
            [Bounds::new(point(px(50.), px(50.)), size(px(60.), px(20.)))],
            "only the overlay's part of the view, cut to the view"
        );
        assert!(takes_input_at(cx, 20., 20.));
        assert!(!takes_input_at(cx, 60., 60.));

        host.update(cx, |host, cx| {
            host.overlay = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(blocked_regions(cx).is_empty());
        assert!(takes_input_at(cx, 60., 60.));
    }

    #[test]
    fn the_platform_hears_of_blocked_regions_only_when_they_change() {
        let request_bounds = Bounds::new(point(px(0.), px(0.)), size(px(10.), px(10.)));
        let mut host = NativeViewHost::default();
        let request = NativeViewRequest {
            id: NativeViewId::new(),
            bounds: request_bounds,
            content_mask: ContentMask {
                bounds: request_bounds,
            },
            hitbox_index: 0,
            listener: Rc::new(|_, _, _| {}),
        };
        let covered = FrameOverlays {
            tooltip: None,
            drag_active: true,
            splits_native_view_input: true,
        };
        host.update(std::slice::from_ref(&request), &[], &covered);
        assert_eq!(
            host.take_changed_blocked_regions(),
            Some(vec![request_bounds])
        );
        host.update(std::slice::from_ref(&request), &[], &covered);
        assert_eq!(host.take_changed_blocked_regions(), None);

        let uncovered = FrameOverlays {
            tooltip: None,
            drag_active: false,
            splits_native_view_input: true,
        };
        host.update(std::slice::from_ref(&request), &[], &uncovered);
        assert_eq!(
            host.take_changed_blocked_regions(),
            Some(Vec::new()),
            "the platform must hear that nothing is blocked any more"
        );
    }

    #[crate::test]
    fn a_view_clipped_away_is_invisible(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.clip_away = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!last_state(&host, cx).visible);
    }

    #[crate::test]
    fn an_unchanged_state_is_not_reported_twice(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let calls = host.read_with(cx, |host, _| host.log.borrow().len());
        assert_eq!(calls, 1);
    }

    #[crate::test]
    fn a_drag_occludes_the_view(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        cx.update(|window, cx| {
            cx.active_drag = Some(crate::AnyDrag {
                view: cx.new(|_| crate::EmptyView).into(),
                value: std::sync::Arc::new(()),
                cursor_offset: point(px(0.), px(0.)),
                cursor_style: None,
            });
            window.refresh();
        });
        cx.run_until_parked();
        assert!(last_state(&host, cx).occluded);
    }

    struct CachedParent {
        child: crate::Entity<Host>,
        extra_hitbox_before_child: bool,
    }

    impl Render for CachedParent {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .when(self.extra_hitbox_before_child, |this| {
                    this.child(
                        div()
                            .id("extra")
                            .absolute()
                            .left(px(50.))
                            .top(px(50.))
                            .size(px(20.))
                            .occlude(),
                    )
                })
                .child(
                    crate::AnyView::from(self.child.clone())
                        .cached(crate::StyleRefinement::default().size_full()),
                )
                .child(div().id("sibling").size(px(10.)))
        }
    }

    #[crate::test]
    fn a_view_inside_a_reused_cached_subtree_stays_visible(cx: &mut TestAppContext) {
        let (parent, cx) = cx.add_window_view(|_, cx| CachedParent {
            child: cx.new(|_| Host {
                id: NativeViewId::new(),
                log: Rc::default(),
                show_view: true,
                overlay: None,
                yielding_overlay: false,
                in_place_overlay: false,
                overlay_shadow: None,
                nested_yielding: false,
                hidden_overlay: false,
                passthrough_layer: false,
                clip_away: false,
                invisible: false,
            }),
            extra_hitbox_before_child: false,
        });
        cx.run_until_parked();
        let child = parent.read_with(cx, |parent, _| parent.child.clone());
        parent.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let log = child.read_with(cx, |host, _| host.log.borrow().clone());
        assert_eq!(
            log.len(),
            1,
            "reusing the cached subtree must not report a change"
        );
        assert!(log[0].visible);
    }

    #[crate::test]
    fn a_view_under_an_invisible_element_counts_as_not_drawn(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        assert!(last_state(&host, cx).visible);
        host.update(cx, |host, cx| {
            host.invisible = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!last_state(&host, cx).visible);
    }

    #[crate::test]
    fn the_cursor_is_left_alone_over_a_shown_view_only(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        cx.run_until_parked();
        let over_view = |cx: &mut crate::VisualTestContext, x: f32, y: f32| {
            cx.update(|window, _| {
                window
                    .native_view_host
                    .native_view_takes_input_at(point(px(x), px(y)))
            })
        };
        assert!(over_view(cx, 20., 20.), "an uncovered part of the view");
        assert!(!over_view(cx, 200., 200.), "outside the view");
        host.update(cx, |host, cx| {
            host.show_view = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!over_view(cx, 20., 20.), "a view no longer drawn");
    }

    #[crate::test]
    fn a_covered_view_does_not_claim_the_cursor(cx: &mut TestAppContext) {
        let (host, cx) = new_host(cx);
        host.update(cx, |host, cx| {
            host.overlay = Some(rect(0., 0., 300., 300.));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.update(|window, _| {
            !window
                .native_view_host
                .native_view_takes_input_at(point(px(20.), px(20.)))
        }));
    }

    #[crate::test]
    fn a_hitbox_before_a_reused_subtree_does_not_occlude_its_view(cx: &mut TestAppContext) {
        let (parent, cx) = cx.add_window_view(|_, cx| CachedParent {
            child: cx.new(|_| Host {
                id: NativeViewId::new(),
                log: Rc::default(),
                show_view: true,
                overlay: None,
                yielding_overlay: false,
                in_place_overlay: false,
                overlay_shadow: None,
                nested_yielding: false,
                hidden_overlay: false,
                passthrough_layer: false,
                clip_away: false,
                invisible: false,
            }),
            extra_hitbox_before_child: false,
        });
        cx.run_until_parked();
        let child = parent.read_with(cx, |parent, _| parent.child.clone());
        parent.update(cx, |parent, cx| {
            // The hitbox is drawn before the view, so it sits below it, and the
            // reused child's hitboxes now start one index later.
            parent.extra_hitbox_before_child = true;
            cx.notify();
        });
        cx.run_until_parked();
        let log = child.read_with(cx, |host, _| host.log.borrow().clone());
        assert!(
            log.iter().all(|state| !state.occluded),
            "a hitbox drawn before the view was taken for one drawn over it: {log:?}"
        );
    }

    struct FixedSizeTooltip;

    impl Render for FixedSizeTooltip {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(40.)).h(px(30.))
        }
    }

    struct TooltipHost;

    impl Render for TooltipHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let listener: NativeViewListener = Rc::new(|_, _, _| {});
            div()
                .size_full()
                .relative()
                .child(
                    div().absolute().left(px(0.)).top(px(100.)).child(
                        canvas(
                            move |bounds, window, _cx| {
                                window.insert_native_view(NativeViewId::new(), bounds, listener)
                            },
                            |_, _, _, _| {},
                        )
                        .size(px(300.)),
                    ),
                )
                .child(
                    div()
                        .id("button")
                        .absolute()
                        .left(px(100.))
                        .top(px(80.))
                        .w(px(20.))
                        .h(px(10.))
                        .tooltip(|_, cx| cx.new(|_| FixedSizeTooltip).into()),
                )
        }
    }

    #[crate::test]
    fn a_shown_tooltip_is_placed_off_the_native_view(cx: &mut TestAppContext) {
        let (_host, cx) = cx.add_window_view(|_, _| TooltipHost);
        cx.run_until_parked();
        cx.simulate_mouse_move(point(px(110.), px(85.)), None, crate::Modifiers::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();
        let placed = cx
            .update(|window, _| window.tooltip_bounds.as_ref().map(|tooltip| tooltip.bounds))
            .expect("the tooltip never showed");
        // Below the mouse it would sit over the view; above it, it does not.
        assert_eq!(placed, rect(111., 54., 40., 30.));
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn a_tooltip_clear_of_every_view_keeps_its_place() {
        let tooltip = rect(10., 21., 50., 20.);
        let placed = place_tooltip_off_native_views(
            tooltip,
            point(px(9.), px(20.)),
            rect(0., 0., 400., 400.),
            [rect(0., 100., 400., 300.)].into_iter(),
        );
        assert_eq!(placed, tooltip);
    }

    #[test]
    fn a_tooltip_below_a_toolbar_button_moves_above_it_off_the_page() {
        // A toolbar button just above the page: the tooltip would hang over it.
        let placed = place_tooltip_off_native_views(
            rect(301., 91., 120., 24.),
            point(px(300.), px(90.)),
            rect(0., 0., 600., 400.),
            [rect(0., 100., 600., 300.)].into_iter(),
        );
        assert_eq!(placed, rect(301., 65., 120., 24.));
    }

    #[test]
    fn a_tooltip_beside_a_view_moves_to_the_left_of_the_mouse() {
        // A button left of a page that starts at the top of the window.
        let placed = place_tooltip_off_native_views(
            rect(91., 11., 50., 20.),
            point(px(90.), px(10.)),
            rect(0., 0., 400., 400.),
            [rect(100., 0., 300., 400.)].into_iter(),
        );
        assert_eq!(placed, rect(39., 11., 50., 20.));
    }

    #[test]
    fn a_tooltip_with_nowhere_else_to_go_keeps_its_place() {
        let tooltip = rect(11., 11., 50., 20.);
        let placed = place_tooltip_off_native_views(
            tooltip,
            point(px(10.), px(10.)),
            rect(0., 0., 400., 400.),
            [rect(0., 0., 400., 400.)].into_iter(),
        );
        assert_eq!(placed, tooltip);
    }

    #[test]
    fn without_drawing_over_views_an_in_place_blocker_takes_the_whole_view() {
        let view = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        let request = NativeViewRequest {
            id: NativeViewId::new(),
            bounds: view,
            content_mask: ContentMask { bounds: view },
            hitbox_index: 0,
            listener: Rc::new(|_, _, _| {}),
        };
        let blocker = Hitbox {
            id: crate::window::HitboxId(0),
            bounds: Bounds::new(point(px(40.), px(40.)), size(px(10.), px(10.))),
            content_mask: ContentMask { bounds: view },
            behavior: HitboxBehavior::BlockMouseInPlace,
            visible: true,
        };
        let overlays = |splits_native_view_input| FrameOverlays {
            tooltip: None,
            drag_active: false,
            splits_native_view_input,
        };
        let hitboxes = std::slice::from_ref(&blocker);
        assert!(
            !compute_native_view_state(&request, hitboxes, &overlays(true)).occluded,
            "where the view keeps the rest of its input the blocker only cuts a hole"
        );
        assert!(
            compute_native_view_state(&request, hitboxes, &overlays(false)).occluded,
            "where input cannot be split the whole view is blocked"
        );
        let mut host = NativeViewHost::default();
        host.update(std::slice::from_ref(&request), hitboxes, &overlays(false));
        assert!(!host.native_view_takes_input_at(point(px(5.), px(5.))));
    }
}
