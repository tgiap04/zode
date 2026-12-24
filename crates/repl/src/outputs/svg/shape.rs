//! The outline of a path on the pixels that it is drawn on.

use resvg::usvg::{
    self,
    tiny_skia_path::{PathSegment, Point, Transform},
};

#[derive(Clone, Copy)]
pub(super) struct Area {
    pub(super) left: f64,
    pub(super) top: f64,
    pub(super) right: f64,
    pub(super) bottom: f64,
}

impl Area {
    pub(super) fn width(&self) -> f64 {
        (self.right - self.left).max(0.)
    }

    pub(super) fn height(&self) -> f64 {
        (self.bottom - self.top).max(0.)
    }

    pub(super) fn pixels(&self) -> f64 {
        self.width() * self.height()
    }

    pub(super) fn within(&self, bounds: Area) -> Area {
        Area {
            left: self.left.max(bounds.left),
            top: self.top.max(bounds.top),
            right: self.right.min(bounds.right),
            bottom: self.bottom.min(bounds.bottom),
        }
    }
}

pub(super) fn map(transform: Transform, point: Point) -> Point {
    let mut points = [point];
    transform.map_points(&mut points);
    let [point] = points;
    point
}

/// The most that a transform stretches a length.
pub(super) fn scale_of(transform: Transform) -> f64 {
    let along_x = f64::from(transform.sx).hypot(f64::from(transform.ky));
    let along_y = f64::from(transform.kx).hypot(f64::from(transform.sy));
    along_x.max(along_y)
}

#[derive(Default)]
pub(super) struct Shape {
    pub(super) bounds: Option<Area>,
    pub(super) segments: f64,
    /// The rows that its edges cross, and those rows times how wide each edge is.
    pub(super) steep: f64,
    pub(super) slanted: f64,
    /// The length of its lines on the pixels, and in the units of the SVG.
    pub(super) length: f64,
    pub(super) length_as_written: f64,
}

impl Shape {
    pub(super) fn include(&mut self, point: Point) {
        let (x, y) = (f64::from(point.x), f64::from(point.y));
        let bounds = self.bounds.get_or_insert(Area {
            left: x,
            top: y,
            right: x,
            bottom: y,
        });
        bounds.left = bounds.left.min(x);
        bounds.top = bounds.top.min(y);
        bounds.right = bounds.right.max(x);
        bounds.bottom = bounds.bottom.max(y);
    }

    fn edge(&mut self, from: Point, to: Point, transform: Transform, target: Area) {
        let (start, end) = (map(transform, from), map(transform, to));
        self.include(start);
        self.include(end);
        let width = (f64::from(end.x) - f64::from(start.x)).abs();
        let height = (f64::from(end.y) - f64::from(start.y)).abs();
        // Only what is on the pixels is walked.
        let rows = height.min(target.height());
        self.segments += 1.;
        self.steep += rows;
        self.slanted += rows * width.min(target.width());
        self.length += width.min(target.width()).hypot(rows);
        self.length_as_written +=
            (f64::from(to.x) - f64::from(from.x)).hypot(f64::from(to.y) - f64::from(from.y));
    }

    /// Curves are measured along their control points, which are no nearer.
    pub(super) fn of(path: &usvg::Path, transform: Transform, target: Area) -> Self {
        let mut shape = Self::default();
        let mut start = Point::zero();
        let mut current = Point::zero();
        for segment in path.data().segments() {
            let (points, count) = match segment {
                PathSegment::MoveTo(point) => {
                    // A filled shape is closed whether it says so or not.
                    if current != start {
                        shape.edge(current, start, transform, target);
                    }
                    start = point;
                    current = point;
                    continue;
                }
                PathSegment::LineTo(end) => ([end, end, end], 1),
                PathSegment::QuadTo(control, end) => ([control, end, end], 2),
                PathSegment::CubicTo(first, second, end) => ([first, second, end], 3),
                PathSegment::Close => ([start, start, start], 1),
            };
            for point in points.into_iter().take(count) {
                shape.edge(current, point, transform, target);
                current = point;
            }
        }
        if current != start {
            shape.edge(current, start, transform, target);
        }
        shape
    }
}
