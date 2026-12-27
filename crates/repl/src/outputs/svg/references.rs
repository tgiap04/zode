//! What an element refers to by its id, read with the functions that the
//! renderer reads it with. A value that holds a reference and that they do not
//! take as a single one is refused, so that nothing is left to a second opinion.

use anyhow::{Context as _, Result, bail};
use i18n::mark;
use roxmltree::Node;
use simplecss::DeclarationTokenizer;
use svgtypes::{FuncIRI, IRI, Paint};

const UNREADABLE: &str = mark("one of its references cannot be read");

/// The ids that an element refers to, as the renderer looks them up: compared
/// with the values of `id` byte for byte.
pub(super) fn references_of<'a>(element: Node<'a, '_>) -> Result<Vec<&'a str>> {
    let mut references = Vec::new();
    for attribute in element.attributes() {
        let (name, value) = (attribute.name(), attribute.value());
        match name {
            "href" if is_followed(element) => {
                let IRI(id) = IRI::from_str(value).ok().context(UNREADABLE)?;
                references.push(id);
            }
            "style" => references.extend(references_of_style(value)?),
            _ => references.extend(reference_in(name, value)?),
        }
    }
    Ok(references)
}

/// Links lead nowhere, as the renderer takes them for groups. The address of a
/// picture is judged with the picture.
fn is_followed(element: Node) -> bool {
    !matches!(element.tag_name().name(), "a" | "image")
}

fn references_of_style(style: &str) -> Result<Vec<&str>> {
    let mut references = Vec::new();
    for declaration in DeclarationTokenizer::from(style) {
        references.extend(reference_in(declaration.name, declaration.value)?);
    }
    // One that is in a comment, or behind what ends the reading of the rest.
    if references.len() != style.matches("url(").count() {
        bail!(UNREADABLE);
    }
    Ok(references)
}

/// The id in the `url(#…)` of a value. Only a paint can name something else to
/// fall back to.
fn reference_in<'a>(name: &str, value: &'a str) -> Result<Option<&'a str>> {
    if !value.contains("url(") {
        return Ok(None);
    }
    let id = if matches!(name, "fill" | "stroke") {
        match Paint::from_str(value) {
            Ok(Paint::FuncIRI(id, _)) => Some(id),
            _ => None,
        }
    } else {
        FuncIRI::from_str(value).ok().map(|FuncIRI(id)| id)
    };
    id.context(UNREADABLE).map(Some)
}
