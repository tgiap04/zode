use std::sync::{Arc, LazyLock};

use collections::HashMap;
use gpui::SharedString;

use crate::Appearance;
use crate::icon_theme_zode::{
    file_stems, file_suffixes, icon_keys, icon_path, named_folders, open_key,
};

/// A family of icon themes.
pub struct IconThemeFamily {
    /// The unique ID for the icon theme family.
    pub id: String,
    /// The name of the icon theme family.
    pub name: SharedString,
    /// The author of the icon theme family.
    pub author: SharedString,
    /// The list of icon themes in the family.
    pub themes: Vec<IconTheme>,
}

/// An icon theme.
#[derive(Debug, PartialEq)]
pub struct IconTheme {
    /// The unique ID for the icon theme.
    pub id: String,
    /// The name of the icon theme.
    pub name: SharedString,
    /// The appearance of the icon theme (e.g., light or dark).
    pub appearance: Appearance,
    /// The icons used for directories.
    pub directory_icons: DirectoryIcons,
    /// The icons used for named directories.
    pub named_directory_icons: HashMap<String, DirectoryIcons>,
    /// The icons used for chevrons.
    pub chevron_icons: ChevronIcons,
    /// The mapping of file stems to their associated icon keys.
    pub file_stems: HashMap<String, String>,
    /// The mapping of file suffixes to their associated icon keys.
    pub file_suffixes: HashMap<String, String>,
    /// The mapping of icon keys to icon definitions.
    pub file_icons: HashMap<String, IconDefinition>,
}

/// The icons used for directories.
#[derive(Debug, PartialEq, Clone)]
pub struct DirectoryIcons {
    /// The path to the icon to use for a collapsed directory.
    pub collapsed: Option<SharedString>,
    /// The path to the icon to use for an expanded directory.
    pub expanded: Option<SharedString>,
}

/// The icons used for chevrons.
#[derive(Debug, PartialEq)]
pub struct ChevronIcons {
    /// The path to the icon to use for a collapsed chevron.
    pub collapsed: Option<SharedString>,
    /// The path to the icon to use for an expanded chevron.
    pub expanded: Option<SharedString>,
}

/// An icon definition.
#[derive(Debug, PartialEq)]
pub struct IconDefinition {
    /// The path to the icon file.
    pub path: SharedString,
}

/// The name of the default icon theme.
///
/// The set is drawn once per appearance, because its colours are part of the
/// artwork and a tint that reads on a dark surface does not read on a light one.
/// Both are named this, so the `icon_theme` setting has a single value; which of
/// the two is served follows the active theme. See `icon_theme_zode.rs` for the
/// mapping tables.
pub const DEFAULT_ICON_THEME_NAME: &str = "Zode Icons";

static DARK_ICON_THEME: LazyLock<Arc<IconTheme>> =
    LazyLock::new(|| Arc::new(build_icon_theme(Appearance::Dark)));
static LIGHT_ICON_THEME: LazyLock<Arc<IconTheme>> =
    LazyLock::new(|| Arc::new(build_icon_theme(Appearance::Light)));

fn build_icon_theme(appearance: Appearance) -> IconTheme {
    let path = |key: &str| SharedString::from(icon_path(appearance, key));
    IconTheme {
        id: match appearance {
            Appearance::Dark => "zode-dark",
            Appearance::Light => "zode-light",
        }
        .into(),
        name: DEFAULT_ICON_THEME_NAME.into(),
        appearance,
        directory_icons: DirectoryIcons {
            collapsed: Some(path("folder")),
            expanded: Some(path(&open_key("folder"))),
        },
        named_directory_icons: named_folders()
            .map(|(name, (collapsed, expanded))| {
                (
                    name,
                    DirectoryIcons {
                        collapsed: Some(path(&collapsed)),
                        expanded: Some(path(&expanded)),
                    },
                )
            })
            .collect(),
        // The chevrons are the editor's own monochrome icons, tinted by the
        // surface they sit on, so they are shared by both appearances.
        chevron_icons: ChevronIcons {
            collapsed: Some("icons/file_icons/chevron_right.svg".into()),
            expanded: Some("icons/file_icons/chevron_down.svg".into()),
        },
        file_stems: file_stems(),
        file_suffixes: file_suffixes(),
        file_icons: icon_keys()
            .map(|key| {
                let definition = IconDefinition { path: path(&key) };
                (key, definition)
            })
            .collect(),
    }
}

/// Returns the default icon theme, the set made for dark surfaces.
pub fn default_icon_theme() -> Arc<IconTheme> {
    DARK_ICON_THEME.clone()
}

/// Returns the default icon theme made for `appearance`.
pub fn icon_theme_for_appearance(appearance: Appearance) -> Arc<IconTheme> {
    match appearance {
        Appearance::Dark => DARK_ICON_THEME.clone(),
        Appearance::Light => LIGHT_ICON_THEME.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assets::Assets;
    use gpui::AssetSource as _;

    const DARK_DIRECTORY: &str = "icons/file_icons/zode/dark/";

    fn text(path: &Option<SharedString>) -> Option<&str> {
        path.as_ref().map(|path| path.as_ref())
    }

    #[test]
    fn default_icon_theme_is_named_zode_icons() {
        let theme = default_icon_theme();
        assert_eq!(theme.name.as_ref(), DEFAULT_ICON_THEME_NAME);
        assert_eq!(theme.name.as_ref(), "Zode Icons");
    }

    #[test]
    fn every_mapping_points_at_a_defined_icon() {
        let theme = default_icon_theme();
        for (name, key) in theme.file_stems.iter().chain(theme.file_suffixes.iter()) {
            assert!(
                theme.file_icons.contains_key(key),
                "{name:?} maps to {key:?}, which has no icon"
            );
        }
        for key in ["default", "folder", "folder_open"] {
            assert!(theme.file_icons.contains_key(key), "missing {key:?}");
        }
        for (name, directory) in &theme.named_directory_icons {
            for path in [&directory.collapsed, &directory.expanded] {
                let path = path.as_ref().expect("a named folder has both states");
                assert!(
                    theme.file_icons.values().any(|icon| &icon.path == path),
                    "folder {name:?} uses {path}, which is not a defined icon"
                );
            }
        }
    }

    #[test]
    fn every_icon_path_has_an_svg_in_the_dark_set() {
        let theme = default_icon_theme();
        for icon in theme.file_icons.values() {
            assert!(
                icon.path.starts_with(DARK_DIRECTORY),
                "{} is not in the dark set",
                icon.path
            );
            let svg = Assets
                .load(&icon.path)
                .ok()
                .flatten()
                .unwrap_or_else(|| panic!("{} is not an embedded asset", icon.path));
            assert!(!svg.is_empty());
        }
    }

    #[test]
    fn every_embedded_svg_is_small_and_inert() {
        let listed = Assets.list("icons/file_icons/zode/").unwrap();
        assert!(!listed.is_empty(), "the icon set is embedded");
        for path in listed {
            let bytes = Assets.load(&path).unwrap().unwrap();
            assert!(bytes.len() <= 1024, "{path} is {} bytes", bytes.len());
            let text = std::str::from_utf8(&bytes).unwrap().to_lowercase();
            for forbidden in ["<style", "<script"] {
                assert!(!text.contains(forbidden), "{path} contains {forbidden}");
            }
        }
    }

    // The asset source draws the icons under its own copy of the prefix heavier on
    // Windows and Linux; a move that updates one copy would leave them thin there.
    #[test]
    fn the_asset_source_knows_where_the_file_icons_live() {
        assert_eq!(assets::FILE_ICON_PREFIX, crate::FILE_ICON_PREFIX);
    }

    #[test]
    fn both_appearances_embed_exactly_the_same_icons() {
        let names = |directory: &str| {
            let mut names = Assets
                .list(directory)
                .unwrap()
                .into_iter()
                .map(|path| path.rsplit('/').next().unwrap_or_default().to_string())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        let dark = names("icons/file_icons/zode/dark/");
        assert!(!dark.is_empty());
        assert_eq!(dark, names("icons/file_icons/zode/light/"));
    }

    #[test]
    fn default_icon_theme_has_populated_directory_and_chevron_icons() {
        let theme = default_icon_theme();

        assert_eq!(
            text(&theme.directory_icons.collapsed),
            Some("icons/file_icons/zode/dark/folder.svg")
        );
        assert_eq!(
            text(&theme.directory_icons.expanded),
            Some("icons/file_icons/zode/dark/folder_open.svg")
        );
        assert_eq!(
            text(&theme.chevron_icons.collapsed),
            Some("icons/file_icons/chevron_right.svg")
        );
        assert_eq!(
            text(&theme.chevron_icons.expanded),
            Some("icons/file_icons/chevron_down.svg")
        );
    }

    #[test]
    fn named_folders_have_a_closed_and_an_open_icon() {
        let theme = default_icon_theme();
        for (name, key) in [
            ("node_modules", "folder_node_modules"),
            ("src", "folder_src"),
            (".github", "folder_git"),
        ] {
            let directory = theme
                .named_directory_icons
                .get(name)
                .unwrap_or_else(|| panic!("{name} has a folder icon"));
            assert_eq!(
                text(&directory.collapsed),
                Some(format!("{DARK_DIRECTORY}{key}.svg").as_str())
            );
            assert_eq!(
                text(&directory.expanded),
                Some(format!("{DARK_DIRECTORY}{key}_open.svg").as_str())
            );
        }
    }

    #[test]
    fn mapping_keys_are_lowercase() {
        let theme = default_icon_theme();
        for name in theme
            .file_stems
            .keys()
            .chain(theme.file_suffixes.keys())
            .chain(theme.named_directory_icons.keys())
        {
            assert_eq!(name, &name.to_lowercase(), "lookups lowercase the name");
        }
    }
}
