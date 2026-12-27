//! Draws an SVG into pixels, from its text on, away from the UI thread.

use i18n::mark;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{
    AssetSource, Image, ImageFormat, RenderImage, SMOOTH_SVG_SCALE_FACTOR, swap_rgba_pa_to_bgra,
};
use resvg::tiny_skia::{Pixmap, Transform};

use super::queue::{Charge, PixelBudget};
use super::{Svg, inspect};
use crate::outputs::image::ImageView;

/// Enough for the parser and the renderer to call themselves for every level of
/// the deepest SVG that is let through. The threads of the background executor
/// have half a megabyte on some systems.
const STACK_SIZE: usize = 16 * 1024 * 1024;

pub(super) struct Drawn {
    pub(super) picture: ImageView,
    pub(super) charge: Charge,
}

/// Draws the SVG, and returns when that is done. The panics of the renderer are
/// errors here.
pub(super) fn draw(
    text: String,
    assets: Arc<dyn AssetSource>,
    budget: Arc<PixelBudget>,
) -> Result<Drawn> {
    #[cfg(test)]
    DRAWINGS_STARTED.with(|started| started.set(started.get() + 1));
    std::thread::Builder::new()
        .name("draw-svg".to_string())
        .stack_size(STACK_SIZE)
        .spawn(move || draw_here(text, assets.as_ref(), &budget))?
        .join()
        .map_err(|_| anyhow!(mark("its renderer gave up")))?
}

fn draw_here(text: String, assets: &dyn AssetSource, budget: &Arc<PixelBudget>) -> Result<Drawn> {
    let Some(svg) = inspect(&text, assets)? else {
        bail!(mark("it is too large"));
    };
    let charge = budget
        .take(svg.canvas)
        .context(mark("the SVG pictures on screen leave no room for it"))?;
    let displayed = |side: f32| side.round().max(1.) as u32;
    let size = (
        displayed(svg.tree.size().width()),
        displayed(svg.tree.size().height()),
    );
    let pixels = paint(&svg)?;
    let source = Image::from_bytes(ImageFormat::Svg, text.into_bytes());
    Ok(Drawn {
        picture: ImageView::drawn(source, size, pixels),
        charge,
    })
}

/// The pixels as gpui makes them of an SVG.
fn paint(svg: &Svg) -> Result<RenderImage> {
    let (width, height) = svg.canvas;
    let mut pixmap =
        Pixmap::new(width, height).context(mark("it has no size that can be drawn"))?;
    let transform = Transform::from_scale(SMOOTH_SVG_SCALE_FACTOR, SMOOTH_SVG_SCALE_FACTOR);
    resvg::render(&svg.tree, transform, &mut pixmap.as_mut());
    let mut buffer = image::ImageBuffer::from_raw(width, height, pixmap.take())
        .context(mark("its pixels are not all there"))?;
    for pixel in buffer.chunks_exact_mut(4) {
        swap_rgba_pa_to_bgra(pixel);
    }
    Ok(RenderImage::new(vec![image::Frame::new(buffer)]))
}

#[cfg(test)]
thread_local! {
    static DRAWINGS_STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many SVGs were handed over to be read. The background tasks of a test run
/// on its own thread, so this leaves out those of other tests.
#[cfg(test)]
pub(crate) fn drawings_started() -> usize {
    DRAWINGS_STARTED.with(std::cell::Cell::get)
}
