//! Parses an SVG the way that gpui does for the interface, but without reading
//! anything from disk except the fonts of the system.

use std::sync::{Arc, OnceLock};

use anyhow::Result;
use gpui::AssetSource;
use resvg::usvg::{self, fontdb};

/// Takes the document that the checks have read, so that nothing is read twice
/// and nothing can be read in two ways.
pub(super) fn parse(
    document: &roxmltree::Document,
    assets: &dyn AssetSource,
) -> Result<usvg::Tree> {
    let default_font = usvg::FontResolver::default_font_selector();
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_: &str, _: &usvg::Options| None),
        },
        font_resolver: usvg::FontResolver {
            select_font: Box::new(
                move |font: &usvg::Font, database: &mut Arc<fontdb::Database>| {
                    // Loading the fonts of the system takes long, and only text
                    // needs them.
                    if database.is_empty() {
                        *database = fonts(assets);
                    }
                    default_font(font, database)
                        .or_else(|| {
                            database.query(&fontdb::Query {
                                families: &[fontdb::Family::SansSerif],
                                ..Default::default()
                            })
                        })
                        .or_else(|| database.faces().next().map(|face| face.id))
                },
            ),
            select_fallback: usvg::FontResolver::default_fallback_selector(),
        },
        ..Default::default()
    };
    Ok(usvg::Tree::from_xmltree(document, &options)?)
}

fn fonts(assets: &dyn AssetSource) -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut database = fontdb::Database::new();
            database.load_system_fonts();
            for path in [
                "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf",
                "fonts/lilex/Lilex-Regular.ttf",
            ] {
                match assets.load(path) {
                    Ok(Some(data)) => database.load_font_data(data.into_owned()),
                    Ok(None) => log::warn!("bundled font not found: {path}"),
                    Err(error) => log::warn!("failed to load the bundled font {path}: {error:#}"),
                }
            }
            name_missing_families(&mut database);
            Arc::new(database)
        })
        .clone()
}

/// Text in a family that the system has no font for would not be drawn.
fn name_missing_families(database: &mut fontdb::Database) {
    let is_missing = |database: &fontdb::Database, family: fontdb::Family| {
        let query = fontdb::Query {
            families: &[family],
            ..Default::default()
        };
        database.query(&query).is_none()
    };
    if is_missing(database, fontdb::Family::SansSerif) {
        database.set_sans_serif_family("IBM Plex Sans");
    }
    if is_missing(database, fontdb::Family::Serif) {
        database.set_serif_family("IBM Plex Sans");
    }
    if is_missing(database, fontdb::Family::Monospace) {
        database.set_monospace_family("Lilex");
    }
    if is_missing(database, fontdb::Family::Cursive) {
        database.set_cursive_family("IBM Plex Sans");
    }
    if is_missing(database, fontdb::Family::Fantasy) {
        database.set_fantasy_family("IBM Plex Sans");
    }
}
