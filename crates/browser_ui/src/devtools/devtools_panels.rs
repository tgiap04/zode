use gpui::{Pixels, Point, Size, point, px, size};
use i18n::t;
use std::collections::HashMap;

pub(crate) const MIN_PANEL_SIZE: Size<Pixels> = Size {
    width: px(280.),
    height: px(160.),
};
const DEFAULT_PANEL_SIZE: Size<Pixels> = Size {
    width: px(520.),
    height: px(300.),
};
const NOTES_PANEL_SIZE: Size<Pixels> = Size {
    width: px(320.),
    height: px(440.),
};
const PANEL_MARGIN: Pixels = px(12.);
const CASCADE_STEP: Pixels = px(24.);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PanelKind {
    Console,
    Network,
    Storage,
    Performance,
    /// The notes of Design Mode, open while elements are being picked.
    Notes,
}

impl PanelKind {
    /// In the order their buttons have in the toolbar.
    pub(crate) const ALL: [PanelKind; 5] = [
        PanelKind::Notes,
        PanelKind::Console,
        PanelKind::Network,
        PanelKind::Storage,
        PanelKind::Performance,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            PanelKind::Console => t("Console"),
            PanelKind::Network => t("Network"),
            PanelKind::Storage => t("Storage"),
            PanelKind::Performance => t("Performance"),
            PanelKind::Notes => t("Design Notes"),
        }
    }

    pub(crate) fn index(self) -> usize {
        match self {
            PanelKind::Console => 0,
            PanelKind::Network => 1,
            PanelKind::Storage => 2,
            PanelKind::Performance => 3,
            PanelKind::Notes => 4,
        }
    }
}

/// A panel's place, relative to the top left of the page area.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct PanelFrame {
    pub(crate) origin: Point<Pixels>,
    pub(crate) size: Size<Pixels>,
}

impl PanelFrame {
    /// The frame moved and shrunk to fit inside `area`, but never below the
    /// minimum size: an area smaller than that keeps the panel's top left in
    /// view.
    pub(crate) fn fitted(self, area: Size<Pixels>) -> Self {
        let width = self.size.width.min(area.width).max(MIN_PANEL_SIZE.width);
        let height = self.size.height.min(area.height).max(MIN_PANEL_SIZE.height);
        let x = self.origin.x.min(area.width - width).max(px(0.));
        let y = self.origin.y.min(area.height - height).max(px(0.));
        PanelFrame {
            origin: point(x, y),
            size: size(width, height),
        }
    }
}

/// Which edges a drag on a panel's border moves.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PanelDrag {
    Move,
    Resize { width: bool, height: bool },
}

#[derive(Copy, Clone, Debug)]
struct ActiveDrag {
    kind: PanelKind,
    drag: PanelDrag,
    start_mouse: Point<Pixels>,
    start_frame: PanelFrame,
}

/// The panels open over one browser tab, in drawing order: the last is in
/// front. Each keeps its frame for as long as the tab lives, open or not.
#[derive(Default)]
pub(crate) struct DevtoolsPanels {
    open: Vec<PanelKind>,
    frames: HashMap<PanelKind, PanelFrame>,
    /// The drag under way, if any. A new one always starts with a mouse down
    /// on a panel, so an old one need not be ended.
    drag: Option<ActiveDrag>,
}

impl DevtoolsPanels {
    pub(crate) fn open_panels(&self) -> &[PanelKind] {
        &self.open
    }

    pub(crate) fn is_open(&self, kind: PanelKind) -> bool {
        self.open.contains(&kind)
    }

    pub(crate) fn toggle(&mut self, kind: PanelKind) {
        if self.is_open(kind) {
            self.close(kind);
        } else {
            self.open.push(kind);
        }
    }

    pub(crate) fn close(&mut self, kind: PanelKind) {
        self.open.retain(|open| *open != kind);
        if self.drag.is_some_and(|active| active.kind == kind) {
            self.drag = None;
        }
    }

    /// Puts the panel in front; true when that changed the order.
    pub(crate) fn raise(&mut self, kind: PanelKind) -> bool {
        if self.open.last() == Some(&kind) || !self.is_open(kind) {
            return false;
        }
        self.open.retain(|open| *open != kind);
        self.open.push(kind);
        true
    }

    /// The panel's frame inside an area of the given size. A panel never
    /// placed opens at the bottom right, each kind a step up and to the left
    /// of the one before, so panels opened together do not hide each other;
    /// the notes, which stay open while the page is used, at the top right.
    pub(crate) fn frame(&self, kind: PanelKind, area: Size<Pixels>) -> PanelFrame {
        self.frames
            .get(&kind)
            .copied()
            .unwrap_or_else(|| {
                if kind == PanelKind::Notes {
                    return PanelFrame {
                        origin: point(
                            area.width - NOTES_PANEL_SIZE.width - PANEL_MARGIN,
                            PANEL_MARGIN,
                        ),
                        size: NOTES_PANEL_SIZE,
                    };
                }
                let step = CASCADE_STEP * kind.index() as f32;
                PanelFrame {
                    origin: point(
                        area.width - DEFAULT_PANEL_SIZE.width - PANEL_MARGIN - step,
                        area.height - DEFAULT_PANEL_SIZE.height - PANEL_MARGIN - step,
                    ),
                    size: DEFAULT_PANEL_SIZE,
                }
            })
            .fitted(area)
    }

    pub(crate) fn start_drag(
        &mut self,
        kind: PanelKind,
        drag: PanelDrag,
        mouse: Point<Pixels>,
        area: Size<Pixels>,
    ) {
        self.raise(kind);
        self.drag = Some(ActiveDrag {
            kind,
            drag,
            start_mouse: mouse,
            start_frame: self.frame(kind, area),
        });
    }

    /// Follows the mouse of the drag under way; false when none is.
    pub(crate) fn drag_to(&mut self, mouse: Point<Pixels>, area: Size<Pixels>) -> bool {
        let Some(ActiveDrag {
            kind,
            drag,
            start_mouse,
            start_frame: frame,
        }) = self.drag
        else {
            return false;
        };
        let delta = mouse - start_mouse;
        let next = match drag {
            PanelDrag::Move => PanelFrame {
                origin: frame.origin + delta,
                ..frame
            },
            PanelDrag::Resize { width, height } => {
                let mut next_size = frame.size;
                if width {
                    next_size.width = (frame.size.width + delta.x)
                        .min(area.width - frame.origin.x)
                        .max(MIN_PANEL_SIZE.width);
                }
                if height {
                    next_size.height = (frame.size.height + delta.y)
                        .min(area.height - frame.origin.y)
                        .max(MIN_PANEL_SIZE.height);
                }
                PanelFrame {
                    size: next_size,
                    ..frame
                }
            }
        };
        self.frames.insert(kind, next.fitted(area));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Size<Pixels> = Size {
        width: px(1000.),
        height: px(700.),
    };

    #[test]
    fn panels_open_at_the_bottom_right_stepped_apart() {
        let panels = DevtoolsPanels::default();
        let console = panels.frame(PanelKind::Console, AREA);
        let network = panels.frame(PanelKind::Network, AREA);
        assert_eq!(
            console.origin + console.size.into(),
            point(AREA.width - PANEL_MARGIN, AREA.height - PANEL_MARGIN)
        );
        assert_eq!(
            network.origin,
            console.origin - point(CASCADE_STEP, CASCADE_STEP)
        );
    }

    #[test]
    fn toggling_and_raising_keep_the_drawing_order() {
        let mut panels = DevtoolsPanels::default();
        panels.toggle(PanelKind::Console);
        panels.toggle(PanelKind::Network);
        assert!(panels.raise(PanelKind::Console));
        assert_eq!(
            panels.open_panels(),
            [PanelKind::Network, PanelKind::Console]
        );
        assert!(!panels.raise(PanelKind::Console), "already in front");
        assert!(!panels.raise(PanelKind::Storage), "not open");
        panels.toggle(PanelKind::Network);
        assert_eq!(panels.open_panels(), [PanelKind::Console]);
    }

    #[test]
    fn a_dragged_panel_follows_the_mouse_and_stays_inside() {
        let mut panels = DevtoolsPanels::default();
        panels.toggle(PanelKind::Console);
        let start = panels.frame(PanelKind::Console, AREA);
        panels.start_drag(
            PanelKind::Console,
            PanelDrag::Move,
            point(px(500.), px(500.)),
            AREA,
        );
        assert!(panels.drag_to(point(px(400.), px(450.)), AREA));
        let moved = panels.frame(PanelKind::Console, AREA);
        assert_eq!(moved.origin, start.origin - point(px(100.), px(50.)));
        assert_eq!(moved.size, start.size);

        panels.drag_to(point(px(-5000.), px(-5000.)), AREA);
        assert_eq!(
            panels.frame(PanelKind::Console, AREA).origin,
            point(px(0.), px(0.))
        );
        panels.close(PanelKind::Console);
        assert!(
            !panels.drag_to(point(px(0.), px(0.)), AREA),
            "a panel closed mid-drag stops following"
        );
    }

    #[test]
    fn resizing_respects_the_minimum_and_the_area() {
        let mut panels = DevtoolsPanels::default();
        panels.toggle(PanelKind::Console);
        let start = panels.frame(PanelKind::Console, AREA);
        let corner = PanelDrag::Resize {
            width: true,
            height: true,
        };
        panels.start_drag(PanelKind::Console, corner, point(px(0.), px(0.)), AREA);
        panels.drag_to(point(px(-1000.), px(-1000.)), AREA);
        assert_eq!(panels.frame(PanelKind::Console, AREA).size, MIN_PANEL_SIZE);
        panels.drag_to(point(px(5000.), px(5000.)), AREA);
        let grown = panels.frame(PanelKind::Console, AREA);
        assert_eq!(grown.origin, start.origin);
        assert_eq!(
            grown.origin + grown.size.into(),
            point(AREA.width, AREA.height)
        );

        let bottom = PanelDrag::Resize {
            width: false,
            height: true,
        };
        panels.start_drag(PanelKind::Console, bottom, point(px(0.), px(0.)), AREA);
        panels.drag_to(point(px(-300.), px(-50.)), AREA);
        let shorter = panels.frame(PanelKind::Console, AREA);
        assert_eq!(
            shorter.size.width, grown.size.width,
            "only the height moves"
        );
        assert_eq!(shorter.size.height, grown.size.height - px(50.));
    }

    #[test]
    fn a_smaller_tab_brings_a_panel_back_inside() {
        let mut panels = DevtoolsPanels::default();
        panels.toggle(PanelKind::Console);
        let small = size(px(400.), px(200.));
        let frame = panels.frame(PanelKind::Console, small);
        assert_eq!(frame.origin, point(px(0.), px(0.)));
        assert_eq!(frame.size, size(px(400.), px(200.)));
        let tiny = size(px(100.), px(100.));
        assert_eq!(panels.frame(PanelKind::Console, tiny).size, MIN_PANEL_SIZE);
        assert_eq!(
            panels.frame(PanelKind::Console, tiny).origin,
            point(px(0.), px(0.))
        );
    }
}
