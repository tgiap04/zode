//! An SVG comes from whoever wrote the notebook. Its renderer reads the files
//! that the SVG names, and takes the memory and the time that the SVG asks for,
//! and one that goes too far ends the whole app. So there are two defences.
//!
//! The first is that an SVG in a notebook's file is not even read until someone
//! asks for it: see `view`. The second is here: what the renderer would make of
//! the text is worked out before the renderer sees it.

mod drawing;
mod expansion;
mod graph;
mod markup;
mod painting;
mod parsing;
mod queue;
mod references;
mod shape;
mod style;
mod view;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use collections::HashMap;
use gpui::{AssetSource, SMOOTH_SVG_SCALE_FACTOR};
use i18n::mark;
use resvg::usvg;
use roxmltree::{Document, Node, NodeId, ParsingOptions};

use super::image::STANDARD_INDIFFERENT;
use super::limits::{IMAGE_BUDGET, fits_in_image, image_dimensions};
use expansion::Expanded;
#[cfg(test)]
pub(crate) use painting::drawings_started;
pub(crate) use view::SvgView;

/// The renderer parses a value again for every element that takes it from its
/// parent. Only outlines and pictures are long by nature, and they are not
/// handed down.
const MAX_VALUE_LENGTH: usize = 4096;

/// Each element that is painted with a gradient can take a copy of its stops.
const MAX_STOPS: usize = 64;

/// An SVG that may be drawn, as the renderer parsed it.
struct Svg {
    tree: usvg::Tree,
    /// The pixels that it is drawn on.
    canvas: (u32, u32),
}

/// `None` for an SVG that costs too much to draw, or even to parse.
fn inspect(text: &str, assets: &dyn AssetSource) -> Result<Option<Svg>> {
    if !markup::is_affordable_to_parse(text)? {
        return Ok(None);
    }
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document = Document::parse_with_options(text, options)?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        bail!(mark("not an SVG"));
    }
    require_size(root)?;

    let mut pictures = HashMap::<NodeId, Vec<(u32, u32)>>::default();
    for element in root.descendants().filter(Node::is_element) {
        refuse_costly_kind(element)?;
        if !is_affordable_to_read(element)? {
            return Ok(None);
        }
        if element.tag_name().name() == "image" {
            let found = element
                .attributes()
                .filter(|attribute| attribute.name() == "href")
                .map(|address| picture(address.value()))
                .collect::<Result<Vec<_>>>()?;
            pictures.insert(element.id(), found);
        }
    }

    let Some(style_sheet) = style::read(root)? else {
        return Ok(None);
    };
    let Some(mut expanded) = expansion::expand(root)? else {
        return Ok(None);
    };
    if !style::apply(&style_sheet, root, &mut expanded)
        || !expanded.is_affordable()
        || !are_affordable_to_decode(&pictures, root, &expanded)
    {
        return Ok(None);
    }

    let tree = parsing::parse(&document, assets)?;
    let canvas = (
        (tree.size().width() * SMOOTH_SVG_SCALE_FACTOR) as u32,
        (tree.size().height() * SMOOTH_SVG_SCALE_FACTOR) as u32,
    );
    if canvas.0 == 0 || canvas.1 == 0 {
        bail!(mark("it has no size that can be drawn"));
    }
    if !fits_in_image(canvas) || !drawing::is_affordable(&tree, canvas)? {
        return Ok(None);
    }
    Ok(Some(Svg { tree, canvas }))
}

/// Without a view box or both sides, its size would be that of what it draws.
fn require_size(root: Node) -> Result<()> {
    let attribute = |name: &str| {
        root.attributes()
            .find(|found| found.name() == name && found.namespace().is_none())
            .map(|found| found.value())
    };
    let is_length = |name: &str| attribute(name).is_some_and(|length| !length.contains('%'));
    if attribute("viewBox").is_none() && !(is_length("width") && is_length("height")) {
        bail!(mark("it gives no size that can be drawn"));
    }
    Ok(())
}

/// Refuses the elements whose cost no check here bounds.
fn refuse_costly_kind(element: Node) -> Result<()> {
    match element.tag_name().name() {
        // Its picture of the pattern is as large as the pattern says, times
        // whatever scales it, which the size of the canvas does not bound.
        "pattern" => bail!(mark("patterns are not drawn")),
        "feImage" => bail!(mark("filters that load images are not drawn")),
        // Numbers of theirs set how long and how much they take.
        "filter" => bail!(mark("filters are not drawn")),
        "mask" => bail!(mark("masks are not drawn")),
        // Drawn again at every point of a path.
        "marker" => bail!(mark("markers are not drawn")),
        // They copy the text or the outline of another element.
        "tref" | "textPath" => bail!(mark("text that refers to other elements is not drawn")),
        _ => Ok(()),
    }
}

/// Whether the values of an element, which the renderer may read once for every
/// element below it, are short enough.
fn is_affordable_to_read(element: Node) -> Result<bool> {
    let is_image = element.tag_name().name() == "image";
    for attribute in element.attributes() {
        let (name, value) = (attribute.name(), attribute.value());
        if name == "clip-path" && value.contains("inherit")
            || name == "style" && value.contains("inherit") && value.contains("clip-path")
        {
            bail!(mark("it hands down a clip path"));
        }
        let is_long_by_nature = name == "href" && is_image
            || matches!(name, "d" | "points") && attribute.namespace().is_none();
        if !is_long_by_nature && value.len() > MAX_VALUE_LENGTH {
            return Ok(false);
        }
    }
    let stops = element
        .children()
        .filter(|child| child.tag_name().name() == "stop")
        .count();
    Ok(stops <= MAX_STOPS)
}

/// The size of a picture that is written into the address itself. Every other
/// address names something to load.
fn picture(address: &str) -> Result<(u32, u32)> {
    let formats = [
        ("data:image/png;base64,", image::ImageFormat::Png),
        ("data:image/jpeg;base64,", image::ImageFormat::Jpeg),
        ("data:image/jpg;base64,", image::ImageFormat::Jpeg),
    ];
    let (data, format) = formats
        .iter()
        .find_map(|(prefix, format)| Some((address.strip_prefix(prefix)?, *format)))
        .context(mark("it loads an image from outside itself"))?;
    let mut encoded = data.to_string();
    encoded.retain(|character| !character.is_ascii_whitespace());
    let bytes = STANDARD_INDIFFERENT.decode(&encoded)?;
    if image::guess_format(&bytes)? != format {
        bail!(mark("an image inside it is not what it says it is"));
    }
    Ok(image_dimensions(&bytes, format)?)
}

/// Whether the pictures inside it are bearable, which the renderer decodes again
/// in every place that they are drawn.
fn are_affordable_to_decode(
    pictures: &HashMap<NodeId, Vec<(u32, u32)>>,
    root: Node,
    expanded: &Expanded,
) -> bool {
    let mut decoded = 0u64;
    for element in root.descendants().filter(Node::is_element) {
        for &(width, height) in pictures.get(&element.id()).into_iter().flatten() {
            if !fits_in_image((width, height)) {
                return false;
            }
            let bytes = u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(4);
            let places = expanded.times(element).max(1);
            decoded = decoded.saturating_add(bytes.saturating_mul(places));
        }
    }
    decoded <= IMAGE_BUDGET
}

#[cfg(test)]
mod tests;
