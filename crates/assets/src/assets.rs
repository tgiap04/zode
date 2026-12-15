// This crate was essentially pulled out verbatim from main `zed` crate to avoid having to run RustEmbed macro whenever zed has to be rebuilt. It saves a second or two on an incremental build.

use std::borrow::Cow;

use anyhow::Context as _;
use gpui::{App, AssetSource, Result, SharedString};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../assets"]
#[include = "fonts/**/*"]
#[include = "icons/**/*"]
#[include = "images/**/*"]
#[include = "themes/**/*"]
#[exclude = "themes/src/*"]
#[include = "*.md"]
#[exclude = "*.DS_Store"]
pub struct Assets;

/// Where the built-in file and folder icons live: `theme::FILE_ICON_PREFIX`.
pub const FILE_ICON_PREFIX: &str = "icons/file_icons/zode/";

/// The file icons' stroke on their 24-unit grid. At 16 px it is 0.83 of a pixel,
/// which a Retina screen draws across almost two device pixels.
const FILE_ICON_STROKE: &str = r#"stroke-width="1.25""#;

/// The stroke on Windows and Linux, which mostly run at 1x to 1.5x, where the
/// drawn stroke is faint: 1.17 pixels at 16 px on a 1x screen. A 2.0 stroke fills
/// in the small marks inside the icons.
const HEAVIER_FILE_ICON_STROKE: &str = r#"stroke-width="1.75""#;

fn with_heavier_stroke(data: Cow<'static, [u8]>) -> Cow<'static, [u8]> {
    let heavier = std::str::from_utf8(&data)
        .ok()
        .filter(|svg| svg.contains(FILE_ICON_STROKE))
        .map(|svg| svg.replacen(FILE_ICON_STROKE, HEAVIER_FILE_ICON_STROKE, 1));
    match heavier {
        Some(svg) => Cow::Owned(svg.into_bytes()),
        None => data,
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let data = Self::get(path)
            .map(|f| f.data)
            .with_context(|| format!("loading asset at path {path:?}"))?;
        if cfg!(not(target_os = "macos")) && path.starts_with(FILE_ICON_PREFIX) {
            return Ok(Some(with_heavier_stroke(data)));
        }
        Ok(Some(data))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Self::iter()
            .filter_map(|p| {
                if p.starts_with(path) {
                    Some(p.into())
                } else {
                    None
                }
            })
            .collect())
    }
}

impl Assets {
    /// Populate the [`TextSystem`] of the given [`AppContext`] with all `.ttf` fonts in the `fonts` directory.
    pub fn load_fonts(&self, cx: &App) -> anyhow::Result<()> {
        let font_paths = self.list("fonts")?;
        let mut embedded_fonts = Vec::new();
        for font_path in font_paths {
            if font_path.ends_with(".ttf") {
                let font_bytes = cx
                    .asset_source()
                    .load(&font_path)?
                    .expect("Assets should never return None");
                embedded_fonts.push(font_bytes);
            }
        }

        cx.text_system().add_fonts(embedded_fonts)
    }

    #[cfg(test)]
    fn embedded_font_paths() -> Vec<String> {
        Self::iter()
            .filter(|path| path.ends_with(".ttf"))
            .map(|path| path.to_string())
            .collect()
    }

    pub fn load_test_fonts(&self, cx: &App) {
        cx.text_system()
            .add_fonts(vec![
                self.load("fonts/lilex/Lilex-Regular.ttf").unwrap().unwrap(),
            ])
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A font the settings default to is only real once it reaches the binary.
    // The include globs above take whole directories, so a new family arrives by
    // side effect -- or silently fails to, and the app quietly renders something
    // else on every machine except the one that installed the font by hand.
    #[test]
    fn the_default_font_families_are_embedded() {
        let embedded = Assets::embedded_font_paths();

        // The design draws weights 400, 500, 600 and 700 in both families, so
        // each of them needs its own file -- a missing one is faked by the
        // platform rather than reported.
        for (family, styles) in [
            (
                "JetBrainsMono",
                &[
                    "Regular",
                    "Italic",
                    "Medium",
                    "MediumItalic",
                    "SemiBold",
                    "SemiBoldItalic",
                    "Bold",
                    "BoldItalic",
                ][..],
            ),
            (
                "JetBrainsMonoNL",
                &["Regular", "Italic", "Bold", "BoldItalic"][..],
            ),
        ] {
            for style in styles {
                let path = format!("fonts/jetbrains-mono/{family}-{style}.ttf");
                assert!(
                    embedded.contains(&path),
                    "not embedded: {path}\nembedded fonts: {embedded:#?}"
                );
            }
        }

        // `ui_font_family` defaults to `Inter`, and `.ZodeSans` resolves to it too
        // (`gpui::font_name_with_fallbacks`), so both routes land here. Only the
        // `.ttf` builds: `Assets::load_fonts` takes `.ttf` alone -- the `.otf` and
        // variable builds Inter also ships would be skipped in silence.
        for style in [
            "Regular",
            "Italic",
            "Medium",
            "MediumItalic",
            "SemiBold",
            "SemiBoldItalic",
            "Bold",
            "BoldItalic",
        ] {
            let path = format!("fonts/inter/Inter-{style}.ttf");
            assert!(
                embedded.contains(&path),
                "not embedded: {path}\nembedded fonts: {embedded:#?}"
            );
        }
    }

    // The heavier stroke replaces one exact attribute. An icon drawn with any other
    // stroke would stay thin on Windows and Linux without a word.
    #[test]
    fn every_file_icon_carries_the_stroke_the_heavier_one_replaces() {
        let icons = Assets::iter()
            .filter(|path| path.starts_with(FILE_ICON_PREFIX) && path.ends_with(".svg"))
            .collect::<Vec<_>>();
        assert!(!icons.is_empty(), "no file icons under {FILE_ICON_PREFIX}");
        for path in icons {
            let data = Assets::get(&path).expect("listed").data;
            let svg = std::str::from_utf8(&data).expect("an SVG is text");
            assert_eq!(
                svg.matches(FILE_ICON_STROKE).count(),
                1,
                "{path} must set {FILE_ICON_STROKE} once"
            );
        }
    }

    #[test]
    fn the_heavier_stroke_replaces_only_the_file_icon_stroke() {
        let svg = r#"<svg stroke-width="1.25"><path d="M0 0"/></svg>"#;
        let heavier = with_heavier_stroke(Cow::Borrowed(svg.as_bytes()));
        assert_eq!(
            std::str::from_utf8(&heavier).expect("text"),
            r#"<svg stroke-width="1.75"><path d="M0 0"/></svg>"#
        );

        let other = r#"<svg stroke-width="1.2"/>"#;
        assert_eq!(
            &*with_heavier_stroke(Cow::Borrowed(other.as_bytes())),
            other.as_bytes()
        );
    }

    #[test]
    fn file_icons_load_with_this_platforms_stroke() {
        let loaded = |path: &str| {
            let data = Assets.load(path).expect("loads").expect("embedded");
            String::from_utf8(data.into_owned()).expect("an SVG is text")
        };
        let icon = loaded(&format!("{FILE_ICON_PREFIX}dark/rust.svg"));
        let expected = if cfg!(target_os = "macos") {
            FILE_ICON_STROKE
        } else {
            HEAVIER_FILE_ICON_STROKE
        };
        assert!(icon.contains(expected), "{icon}");

        let chevron = "icons/file_icons/chevron_right.svg";
        assert_eq!(
            loaded(chevron).as_bytes(),
            &*Assets::get(chevron).expect("embedded").data,
            "only the file and folder icons change weight"
        );
    }

    // The welcome and onboarding screens draw the logo by path. A rename or a
    // missing file leaves an empty space where it was, with no error anywhere.
    #[test]
    fn the_app_logo_is_embedded() {
        let bytes = Assets
            .load("images/zode_app_icon.png")
            .ok()
            .flatten()
            .expect("images/zode_app_icon.png is not embedded");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
    }
}
