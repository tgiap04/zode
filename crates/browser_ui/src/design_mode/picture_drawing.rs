//! Drawing on a note's picture: freehand lines, rectangles and arrows, in one
//! colour.

use std::{cell::Cell, io::Cursor, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, Point, Render,
    RenderImage, Window, canvas, img, point,
};
use i18n::{mark, t};
use image::ImageFormat;
use ui::{Tooltip, prelude::*};
use workspace::ModalView;

/// The one colour drawings are made in.
pub(crate) const INK: image::Rgba<u8> = image::Rgba([255, 59, 48, 255]);
const INK_ON_SCREEN: u32 = 0xff3b30;
/// Bounds what one drawing costs to paint and to keep.
const MAX_SHAPES: usize = 100;
const MAX_FREEHAND_POINTS: usize = 2_000;
/// How much a small picture is enlarged to be drawn on.
const MAX_ENLARGEMENT: f32 = 4.;
const MAX_SHOWN_WIDTH: f32 = 900.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Freehand,
    Rectangle,
    Arrow,
}

/// What was drawn, in the picture's own pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shape {
    Freehand(Vec<Point<f32>>),
    Rectangle { from: Point<f32>, to: Point<f32> },
    Arrow { from: Point<f32>, to: Point<f32> },
}

impl Shape {
    /// The straight lines the shape is made of, in a picture drawn with lines
    /// `width` wide.
    fn segments(&self, width: f32) -> Vec<(Point<f32>, Point<f32>)> {
        match self {
            Shape::Freehand(points) => match points.as_slice() {
                [only] => vec![(*only, *only)],
                points => points
                    .windows(2)
                    .filter_map(|pair| match pair {
                        [from, to] => Some((*from, *to)),
                        _ => None,
                    })
                    .collect(),
            },
            Shape::Rectangle { from, to } => {
                let across = point(to.x, from.y);
                let down = point(from.x, to.y);
                vec![(*from, across), (across, *to), (*to, down), (down, *from)]
            }
            Shape::Arrow { from, to } => {
                let back = (from.y - to.y).atan2(from.x - to.x);
                let length = (width * 5.).max(10.);
                let side = |turn: f32| {
                    let angle = back + turn;
                    point(to.x + length * angle.cos(), to.y + length * angle.sin())
                };
                vec![(*from, *to), (*to, side(0.5)), (*to, side(-0.5))]
            }
        }
    }
}

fn line_width(width: u32, height: u32) -> f32 {
    (width.max(height) as f32 / 200.).clamp(3., 8.)
}

/// `png` with `shapes` drawn on it. Blocking.
pub(crate) fn draw_on(png: &[u8], shapes: &[Shape]) -> Result<Vec<u8>> {
    let mut picture = image::load_from_memory_with_format(png, ImageFormat::Png)
        .context(mark("reading the note's picture"))?
        .to_rgba8();
    let width = line_width(picture.width(), picture.height());
    for shape in shapes {
        for (from, to) in shape.segments(width) {
            ink_line(&mut picture, from, to, width / 2.);
        }
    }
    let mut drawn = Cursor::new(Vec::new());
    picture
        .write_to(&mut drawn, ImageFormat::Png)
        .context(mark("writing the drawn picture"))?;
    Ok(drawn.into_inner())
}

/// Marks every pixel within `radius` of the line.
fn ink_line(picture: &mut image::RgbaImage, from: Point<f32>, to: Point<f32>, radius: f32) {
    let span = |first: f32, second: f32, size: u32| {
        let low = (first.min(second) - radius).floor().max(0.) as u32;
        let high = (first.max(second) + radius).ceil().max(0.) as u32;
        low..high.saturating_add(1).min(size)
    };
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let length_squared = dx * dx + dy * dy;
    for y in span(from.y, to.y, picture.height()) {
        for x in span(from.x, to.x, picture.width()) {
            let along = if length_squared > 0. {
                (((x as f32 - from.x) * dx + (y as f32 - from.y) * dy) / length_squared)
                    .clamp(0., 1.)
            } else {
                0.
            };
            let distance = (x as f32 - from.x - along * dx).hypot(y as f32 - from.y - along * dy);
            if distance <= radius {
                picture.put_pixel(x, y, INK);
            }
        }
    }
}

/// The dialog a note's picture is drawn on in.
pub(crate) struct PictureDrawing {
    focus_handle: FocusHandle,
    image: Arc<RenderImage>,
    pub(crate) shapes: Vec<Shape>,
    /// The one the mouse is still drawing.
    current: Option<Shape>,
    tool: Tool,
    /// Where the picture was last laid out, for the mouse to be read against.
    area: Rc<Cell<Bounds<Pixels>>>,
    done: Option<Box<dyn FnOnce(Vec<Shape>, &mut App)>>,
}

impl EventEmitter<DismissEvent> for PictureDrawing {}

impl Focusable for PictureDrawing {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for PictureDrawing {}

impl PictureDrawing {
    /// `image` is the picture without any drawing, and `shapes` what was drawn
    /// on it before. `done` is told of the drawing unless it is cancelled.
    pub(crate) fn new(
        image: Arc<RenderImage>,
        shapes: Vec<Shape>,
        done: impl FnOnce(Vec<Shape>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            let image = this.image.clone();
            // A window being updated is out of reach until the update is over.
            cx.defer(move |cx| cx.drop_image(image, None));
        })
        .detach();
        Self {
            focus_handle: cx.focus_handle(),
            image,
            shapes,
            current: None,
            tool: Tool::Freehand,
            area: Rc::default(),
            done: Some(Box::new(done)),
        }
    }

    fn pixels(&self) -> (f32, f32) {
        let size = self.image.size(0);
        (size.width.0.max(1) as f32, size.height.0.max(1) as f32)
    }

    /// Where on the picture the mouse is, kept within it.
    fn place(&self, position: Point<Pixels>) -> Option<Point<f32>> {
        let area = self.area.get();
        let (width, height) = self.pixels();
        if area.size.width <= px(0.) || area.size.height <= px(0.) {
            return None;
        }
        let across = (position.x - area.origin.x) / area.size.width;
        let down = (position.y - area.origin.y) / area.size.height;
        Some(point(
            (across * width).clamp(0., width - 1.),
            (down * height).clamp(0., height - 1.),
        ))
    }

    fn press(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.shapes.len() >= MAX_SHAPES {
            return;
        }
        let Some(at) = self.place(position) else {
            return;
        };
        self.current = Some(match self.tool {
            Tool::Freehand => Shape::Freehand(vec![at]),
            Tool::Rectangle => Shape::Rectangle { from: at, to: at },
            Tool::Arrow => Shape::Arrow { from: at, to: at },
        });
        cx.notify();
    }

    fn drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(at) = self.place(position) else {
            return;
        };
        match &mut self.current {
            Some(Shape::Freehand(points)) => {
                if points.len() < MAX_FREEHAND_POINTS && points.last() != Some(&at) {
                    points.push(at);
                }
            }
            Some(Shape::Rectangle { to, .. } | Shape::Arrow { to, .. }) => *to = at,
            None => return,
        }
        cx.notify();
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(shape) = self.current.take() else {
            return;
        };
        // A click with no drag makes a dot by hand, and no box or arrow.
        let is_empty = matches!(
            &shape,
            Shape::Rectangle { from, to } | Shape::Arrow { from, to } if from == to
        );
        if !is_empty {
            self.shapes.push(shape);
        }
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.shapes.pop();
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.release(cx);
        if let Some(done) = self.done.take() {
            let shapes = self.shapes.clone();
            cx.defer(move |cx| done(shapes, cx));
        }
        cx.emit(DismissEvent);
    }

    fn render_tool(
        &self,
        tool: Tool,
        icon: IconName,
        name: &'static str,
        cx: &mut Context<Self>,
    ) -> IconButton {
        IconButton::new(name, icon)
            .icon_size(IconSize::Small)
            .toggle_state(self.tool == tool)
            .tooltip(Tooltip::text(name))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tool = tool;
                cx.notify();
            }))
    }
}

impl Render for PictureDrawing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (width, height) = self.pixels();
        let viewport = window.viewport_size();
        let widest = (viewport.width * 0.8).min(px(MAX_SHOWN_WIDTH));
        let tallest = viewport.height * 0.6;
        let scale = (widest / px(width))
            .min(tallest / px(height))
            .min(MAX_ENLARGEMENT);
        let line = line_width(width as u32, height as u32);
        let segments: Vec<_> = self
            .shapes
            .iter()
            .chain(&self.current)
            .flat_map(|shape| shape.segments(line))
            .collect();
        let area = self.area.clone();
        let strokes = canvas(
            move |bounds, _, _| area.set(bounds),
            move |bounds, _, window, _| {
                let on_screen =
                    |at: Point<f32>| bounds.origin + point(px(at.x * scale), px(at.y * scale));
                for (from, to) in segments {
                    let mut path = PathBuilder::stroke(px(line * scale));
                    path.move_to(on_screen(from));
                    // A dot is a line too short to see the length of.
                    let to = if from == to {
                        point(to.x + 0.5, to.y)
                    } else {
                        to
                    };
                    path.line_to(on_screen(to));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, gpui::rgb(INK_ON_SCREEN));
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let undo_drawn = !self.shapes.is_empty();

        v_flex()
            .key_context("PictureDrawing")
            .track_focus(&self.focus_handle)
            .elevation_3(cx)
            .p_2()
            .gap_2()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.finish(cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.secondary() && event.keystroke.key == "z" {
                    this.undo(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .gap_1()
                    .child(self.render_tool(Tool::Freehand, IconName::Pencil, t("Draw"), cx))
                    .child(self.render_tool(
                        Tool::Rectangle,
                        IconName::SquareDot,
                        t("Rectangle"),
                        cx,
                    ))
                    .child(self.render_tool(Tool::Arrow, IconName::ArrowUpRight, t("Arrow"), cx))
                    .child(
                        div()
                            .debug_selector(|| "picture-drawing-undo".into())
                            .child(
                                IconButton::new("picture-drawing-undo", IconName::Undo)
                                    .icon_size(IconSize::Small)
                                    .disabled(!undo_drawn)
                                    .tooltip(Tooltip::text(t("Undo")))
                                    .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .id("picture-drawing")
                    .debug_selector(|| "picture-drawing".into())
                    .relative()
                    .w(px(width * scale))
                    .h(px(height * scale))
                    .cursor_crosshair()
                    .child(img(self.image.clone()).size_full())
                    .child(strokes)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.press(event.position, cx)
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            this.drag(event.position, cx)
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.release(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.release(cx)),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("picture-drawing-cancel", t("Cancel"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("picture-drawing-done", t("Done"))
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.finish(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn white(width: u32, height: u32) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(width, height, Rgba([255; 4]))
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    fn drawn(shapes: &[Shape]) -> RgbaImage {
        let png = draw_on(&white(200, 100), shapes).unwrap();
        image::load_from_memory(&png).unwrap().to_rgba8()
    }

    fn marked(picture: &RgbaImage, x: u32, y: u32) -> bool {
        *picture.get_pixel(x, y) == INK
    }

    #[test]
    fn a_rectangle_marks_its_edges_and_nothing_inside() {
        let picture = drawn(&[Shape::Rectangle {
            from: point(150., 80.),
            to: point(40., 20.),
        }]);
        for (x, y) in [(40, 20), (95, 20), (150, 50), (95, 80), (40, 50)] {
            assert!(marked(&picture, x, y), "({x}, {y})");
        }
        for (x, y) in [(95, 50), (10, 10), (190, 95)] {
            assert!(!marked(&picture, x, y), "({x}, {y})");
        }
    }

    #[test]
    fn an_arrow_has_its_head_where_the_drag_ended() {
        let picture = drawn(&[Shape::Arrow {
            from: point(20., 50.),
            to: point(180., 50.),
        }]);
        assert!(marked(&picture, 100, 50));
        assert!(!marked(&picture, 100, 42));
        // The head's two sides open away from the tip.
        let beside =
            |x: u32, rows: std::ops::Range<u32>| rows.into_iter().any(|y| marked(&picture, x, y));
        assert!(beside(171, 40..47));
        assert!(beside(171, 54..61));
        assert!(!beside(29, 40..47), "there is no head at the other end");
    }

    #[test]
    fn a_line_past_the_edge_and_a_single_point_are_drawn_within_the_picture() {
        let picture = drawn(&[
            Shape::Freehand(vec![point(-50., -50.), point(30., 30.), point(500., 30.)]),
            Shape::Freehand(vec![point(100., 70.)]),
        ]);
        assert!(marked(&picture, 10, 10));
        assert!(marked(&picture, 199, 30));
        assert!(marked(&picture, 100, 70));
        assert!(!marked(&picture, 100, 80));
    }
}
