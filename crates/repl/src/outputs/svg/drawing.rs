//! What drawing the parsed SVG takes, found by walking it as the renderer does:
//! the layers that it holds at once, and the time it spends.

use anyhow::{Result, bail};
use gpui::SMOOTH_SVG_SCALE_FACTOR;
use i18n::mark;
use resvg::usvg::{
    self,
    tiny_skia_path::{Point, Transform},
};

use super::shape::{Area, Shape, map, scale_of};

/// Bytes held at once while drawing: the canvas, and every layer, clip path and
/// decoded picture that is open on top of it.
const MAX_MEMORY: f64 = (384 * 1024 * 1024) as f64;

/// Pixels painted, and work of about the same weight. A few seconds of a
/// background thread.
const MAX_WORK: f64 = 1e9;

/// The work of one segment of a path, and of one dash.
const WORK_OF_SEGMENT: f64 = 32.;
const WORK_OF_DASH: f64 = 64.;

/// The renderer gives up on a path of more dashes than this.
const MAX_DASHES: f64 = 1e6;

/// The parts of a row of pixels that the edges of a filled shape are walked in.
const SUBPIXEL_ROWS: f64 = 4.;

/// Whether the parsed SVG can be drawn on a canvas of this size in a bearable
/// time and room.
pub(super) fn is_affordable(tree: &usvg::Tree, canvas: (u32, u32)) -> Result<bool> {
    let target = Area {
        left: 0.,
        top: 0.,
        right: f64::from(canvas.0),
        bottom: f64::from(canvas.1),
    };
    let mut walk = Walk {
        // What the renderer cuts a layer to.
        largest_layer: Area {
            left: -2. * target.right,
            top: -2. * target.bottom,
            right: 3. * target.right,
            bottom: 3. * target.bottom,
        },
        peak_memory: 4. * target.pixels(),
        work: target.pixels(),
    };
    let transform = Transform::from_scale(SMOOTH_SVG_SCALE_FACTOR, SMOOTH_SVG_SCALE_FACTOR);
    let held = walk.peak_memory;
    walk.children(tree.root(), transform, target, held)?;

    Ok(walk.peak_memory <= MAX_MEMORY && walk.work <= MAX_WORK)
}

struct Walk {
    largest_layer: Area,
    peak_memory: f64,
    work: f64,
}

impl Walk {
    fn hold(&mut self, held: f64) -> f64 {
        self.peak_memory = self.peak_memory.max(held);
        held
    }

    fn children(
        &mut self,
        group: &usvg::Group,
        transform: Transform,
        target: Area,
        held: f64,
    ) -> Result<()> {
        for child in group.children() {
            match child {
                usvg::Node::Group(group) => self.group(group, transform, target, held)?,
                usvg::Node::Text(text) => self.group(text.flattened(), transform, target, held)?,
                usvg::Node::Path(path) => self.path(path, transform, target),
                usvg::Node::Image(image) => self.image(image, transform, target, held)?,
            }
        }
        Ok(())
    }

    fn group(
        &mut self,
        group: &usvg::Group,
        transform: Transform,
        target: Area,
        held: f64,
    ) -> Result<()> {
        // Their work and memory follow from numbers that nothing here bounds.
        if !group.filters().is_empty() || group.mask().is_some() {
            bail!(mark("filters and masks are not drawn"));
        }
        let transform = transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.children(group, transform, target, held);
        }

        // The layer that the renderer allocates for such a group.
        let Some(bounds) = group.layer_bounding_box().transform(transform) else {
            return Ok(());
        };
        let left = f64::from(bounds.x()).floor() - 2.;
        let top = f64::from(bounds.y()).floor() - 2.;
        let layer = Area {
            left,
            top,
            right: left + f64::from(bounds.width()).ceil() + 4.,
            bottom: top + f64::from(bounds.height()).ceil() + 4.,
        }
        .within(self.largest_layer);
        if layer.pixels() == 0. {
            return Ok(());
        }
        let size = Area {
            left: 0.,
            top: 0.,
            right: layer.width(),
            bottom: layer.height(),
        };
        let held = self.hold(held + 4. * size.pixels());
        // Cleared when it is made, and painted onto the one below.
        self.work += 2. * size.pixels();
        // The renderer would allocate no layer above this.
        if held > MAX_MEMORY {
            return Ok(());
        }
        let transform =
            Transform::from_translate(-layer.left as f32, -layer.top as f32).pre_concat(transform);
        if let Some(clip) = group.clip_path() {
            self.clip(clip, transform, size, held);
        }
        self.children(group, transform, size, held)
    }

    /// A clip path is drawn into pixels as large as the layer that it clips, and
    /// holds them while what clips it in turn is drawn.
    fn clip(&mut self, clip: &usvg::ClipPath, transform: Transform, target: Area, held: f64) {
        let held = self.hold(held + 5. * target.pixels());
        self.work += 3. * target.pixels();
        if held > MAX_MEMORY {
            return;
        }
        self.clip_content(
            clip.root(),
            transform.pre_concat(clip.transform()),
            target,
            held,
        );
        if let Some(next) = clip.clip_path() {
            self.clip(next, transform, target, held);
        }
    }

    fn clip_content(&mut self, group: &usvg::Group, transform: Transform, target: Area, held: f64) {
        for child in group.children() {
            match child {
                usvg::Node::Path(path) => self.path(path, transform, target),
                usvg::Node::Text(text) => {
                    self.clip_content(text.flattened(), transform, target, held)
                }
                usvg::Node::Group(group) => {
                    let transform = transform.pre_concat(group.transform());
                    match group.clip_path() {
                        Some(clip) => {
                            let held = self.hold(held + 4. * target.pixels());
                            self.work += 2. * target.pixels();
                            if held <= MAX_MEMORY {
                                self.clip_content(group, transform, target, held);
                                self.clip(clip, transform, target, held);
                            }
                        }
                        None => self.clip_content(group, transform, target, held),
                    }
                }
                usvg::Node::Image(_) => {}
            }
        }
    }

    /// A picture is decoded again in every place it is drawn.
    fn image(
        &mut self,
        image: &usvg::Image,
        transform: Transform,
        target: Area,
        held: f64,
    ) -> Result<()> {
        if matches!(image.kind(), usvg::ImageKind::SVG(_)) {
            bail!(mark("it draws another SVG inside itself"));
        }
        if !image.is_visible() {
            return Ok(());
        }
        let size = image.size();
        let decoded = f64::from(size.width()) * f64::from(size.height());
        // Its bytes as they are decoded, and as they are painted from.
        self.hold(held + 8. * decoded);
        let corners = [
            Point::from_xy(0., 0.),
            Point::from_xy(size.width(), 0.),
            Point::from_xy(0., size.height()),
            Point::from_xy(size.width(), size.height()),
        ];
        let mut shape = Shape::default();
        for corner in corners {
            shape.include(map(transform, corner));
        }
        self.work += 4. * decoded
            + 2. * shape
                .bounds
                .map_or(0., |bounds| bounds.within(target).pixels());
        Ok(())
    }

    fn path(&mut self, path: &usvg::Path, transform: Transform, target: Area) {
        if !path.is_visible() {
            return;
        }
        let shape = Shape::of(path, transform, target);
        let Some(bounds) = shape.bounds else {
            return;
        };
        self.work += WORK_OF_SEGMENT * shape.segments;

        let stroke_width = path.stroke().map_or(0., |stroke| {
            f64::from(stroke.width().get()) * scale_of(transform)
        });
        let covered = Area {
            left: bounds.left - stroke_width - 1.,
            top: bounds.top - stroke_width - 1.,
            right: bounds.right + stroke_width + 1.,
            bottom: bounds.bottom + stroke_width + 1.,
        }
        .within(target);
        // Every row of an edge is walked, and edges that cross on a row are put
        // in order again: how often, from how far apart they are.
        let crossings = shape.steep * shape.slanted
            / (bounds.width().clamp(1., target.width().max(1.))
                * bounds.height().clamp(1., target.height().max(1.)));
        let edges = SUBPIXEL_ROWS * (shape.steep + crossings);

        if path.fill().is_some() {
            self.work += covered.pixels() + edges;
        }
        if let Some(stroke) = path.stroke() {
            // A line covers no more than its length times its width, unless the
            // points of its corners reach far from it.
            let along_line = shape.length * (stroke_width + 2.);
            let painted = if stroke.miterlimit().get() > 10. {
                covered.pixels()
            } else {
                covered.pixels().min(along_line)
            };
            // A stroke has an edge on each side.
            self.work += painted + 4. * edges;
            if let Some(dashes) = stroke.dasharray() {
                let period: f64 = dashes.iter().map(|&dash| f64::from(dash)).sum();
                let count = shape.length_as_written / period.max(f64::MIN_POSITIVE)
                    * (dashes.len() as f64 / 2.);
                self.work += WORK_OF_DASH * count.min(MAX_DASHES);
            }
        }
    }
}
