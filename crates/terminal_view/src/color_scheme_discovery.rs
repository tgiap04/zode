//! Finds the colour schemes Ghostty and Warp keep on this machine, and reads
//! the one that is picked. Files are only ever read, and only as data.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use fs::Fs;
use futures::StreamExt as _;
use settings::{MergeFromTrait as _, TerminalColorScheme};
use terminal::{
    GhosttyConfig, GhosttyTheme, ImportedScheme, parse_ghostty, parse_warp, scheme_name,
};
use util::{ResultExt as _, normalize_path};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_GHOSTTY_THEMES: usize = 2000;
const MAX_WARP_THEMES: usize = 200;
/// How many files and folders are looked at in search of Warp themes.
pub(crate) const MAX_WARP_ENTRIES: usize = 5000;
const MAX_WARP_FOLDER_DEPTH: usize = 3;
const GHOSTTY_CONFIG_NAMES: [&str; 2] = ["config", "config.ghostty"];

/// Where Ghostty and Warp keep their configs and themes.
#[derive(Clone, Debug)]
pub(crate) struct SchemeLocations {
    pub home: PathBuf,
    /// Read in this order, a later one overriding an earlier one.
    pub ghostty_configs: Vec<PathBuf>,
    /// Searched in this order: the user's themes shadow the bundled ones.
    pub ghostty_themes: Vec<PathBuf>,
    pub warp_themes: Vec<PathBuf>,
}

impl SchemeLocations {
    pub fn from_environment() -> Self {
        let folder = |variable: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        Self::new(
            util::paths::home_dir().clone(),
            folder("XDG_CONFIG_HOME"),
            folder("XDG_DATA_HOME"),
            folder("APPDATA"),
        )
    }

    pub fn new(
        home: PathBuf,
        config_home: Option<PathBuf>,
        data_home: Option<PathBuf>,
        app_data: Option<PathBuf>,
    ) -> Self {
        let mut config_folders = vec![
            config_home
                .unwrap_or_else(|| home.join(".config"))
                .join("ghostty"),
        ];
        if cfg!(target_os = "macos") {
            config_folders.push(home.join("Library/Application Support/com.mitchellh.ghostty"));
        }
        let ghostty_configs = config_folders
            .iter()
            .flat_map(|folder| GHOSTTY_CONFIG_NAMES.map(|name| folder.join(name)))
            .collect();
        let mut ghostty_themes: Vec<PathBuf> = config_folders
            .iter()
            .map(|folder| folder.join("themes"))
            .collect();
        if cfg!(target_os = "macos") {
            ghostty_themes
                .push("/Applications/Ghostty.app/Contents/Resources/ghostty/themes".into());
        } else if cfg!(target_os = "linux") {
            ghostty_themes.push("/usr/share/ghostty/themes".into());
        }
        let warp_themes = if cfg!(target_os = "macos") {
            Some(home.join(".warp/themes"))
        } else if cfg!(target_os = "windows") {
            app_data.map(|app_data| app_data.join("warp/Warp/data/themes"))
        } else {
            Some(
                data_home
                    .unwrap_or_else(|| home.join(".local/share"))
                    .join("warp-terminal/themes"),
            )
        };
        Self {
            home,
            ghostty_configs,
            ghostty_themes,
            warp_themes: warp_themes.into_iter().collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SchemeSource {
    /// What the Ghostty config itself sets, laid over the theme it names.
    GhosttyConfig {
        name: &'static str,
        colors: TerminalColorScheme,
        theme: Option<String>,
    },
    GhosttyFile(PathBuf),
    WarpFile(PathBuf),
}

impl SchemeSource {
    /// A file the user chose: Warp themes are YAML, Ghostty files are not.
    pub fn for_file(path: PathBuf) -> Self {
        if is_yaml(&path) {
            Self::WarpFile(path)
        } else {
            Self::GhosttyFile(path)
        }
    }
}

fn is_yaml(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml")
    })
}

#[derive(Debug)]
pub(crate) struct ImportEntry {
    pub label: String,
    pub source: SchemeSource,
}

#[derive(Debug)]
pub(crate) struct Discovery {
    pub entries: Vec<ImportEntry>,
    /// What is there but had to be left out of the list.
    pub problems: Vec<String>,
}

pub(crate) async fn discover(fs: &dyn Fs, locations: &SchemeLocations) -> Discovery {
    let mut discovery = Discovery {
        entries: Vec::new(),
        problems: Vec::new(),
    };
    add_current_config(fs, locations, &mut discovery).await;
    add_ghostty_themes(fs, locations, &mut discovery).await;
    add_warp_themes(fs, locations, &mut discovery).await;
    discovery
}

async fn add_current_config(fs: &dyn Fs, locations: &SchemeLocations, discovery: &mut Discovery) {
    let mut config = GhosttyConfig::default();
    for path in &locations.ghostty_configs {
        if !fs.is_file(path).await {
            continue;
        }
        match read_limited(fs, path).await {
            Ok(text) => {
                let read = parse_ghostty(&text);
                config.colors.merge_from(&read.colors);
                config.theme = read.theme.or(config.theme);
            }
            Err(error) => discovery.problems.push(format!("{error:#}")),
        }
    }

    let colors = config.colors;
    let mut add = |label: String, name: &'static str, theme: Option<String>| {
        discovery.entries.push(ImportEntry {
            label,
            source: SchemeSource::GhosttyConfig {
                name,
                colors: colors.clone(),
                theme,
            },
        })
    };
    match config.theme {
        Some(GhosttyTheme::LightDark { light, dark }) => {
            add(
                format!("Ghostty: current config (light: {light})"),
                "Ghostty config (light)",
                Some(light),
            );
            add(
                format!("Ghostty: current config (dark: {dark})"),
                "Ghostty config (dark)",
                Some(dark),
            );
        }
        Some(GhosttyTheme::Single(theme)) => add(
            "Ghostty: current config".to_string(),
            "Ghostty config",
            Some(theme),
        ),
        None if colors != TerminalColorScheme::default() => add(
            "Ghostty: current config".to_string(),
            "Ghostty config",
            None,
        ),
        None => {}
    }
}

async fn add_ghostty_themes(fs: &dyn Fs, locations: &SchemeLocations, discovery: &mut Discovery) {
    let mut seen = HashSet::default();
    let mut themes = Vec::new();
    'folders: for folder in &locations.ghostty_themes {
        for path in folder_children(fs, folder, usize::MAX).await {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || seen.contains(name) || !fs.is_file(&path).await {
                continue;
            }
            if themes.len() == MAX_GHOSTTY_THEMES {
                discovery.problems.push(format!(
                    "{}: only the first {MAX_GHOSTTY_THEMES} Ghostty themes are listed",
                    folder.display()
                ));
                break 'folders;
            }
            seen.insert(name.to_string());
            themes.push((name.to_string(), path));
        }
    }
    themes.sort();
    discovery
        .entries
        .extend(themes.into_iter().map(|(name, path)| ImportEntry {
            label: format!("Ghostty: {name}"),
            source: SchemeSource::GhosttyFile(path),
        }));
}

async fn add_warp_themes(fs: &dyn Fs, locations: &SchemeLocations, discovery: &mut Discovery) {
    for root in &locations.warp_themes {
        let mut themes = Vec::new();
        let mut folders = vec![(root.clone(), 1)];
        let mut visited = 0;
        let mut links_out = 0;
        'folders: while let Some((folder, depth)) = folders.pop() {
            let unvisited = MAX_WARP_ENTRIES - visited;
            for path in folder_children(fs, &folder, unvisited + 1).await {
                if visited == MAX_WARP_ENTRIES {
                    discovery.problems.push(format!(
                        "{}: only the first {MAX_WARP_ENTRIES} files and folders were looked at",
                        root.display()
                    ));
                    break 'folders;
                }
                visited += 1;
                if leads_out_of(fs, root, &path).await {
                    // Whether it is a file is not asked, for the answer may
                    // have to come from a disk that is not there any more.
                    if is_yaml(&path) {
                        themes.push(path);
                    } else {
                        links_out += 1;
                    }
                } else if fs.is_dir(&path).await {
                    if depth < MAX_WARP_FOLDER_DEPTH {
                        folders.push((path, depth + 1));
                    }
                } else if is_yaml(&path) {
                    themes.push(path);
                }
            }
        }
        if links_out > 0 {
            discovery.problems.push(format!(
                "{}: links out of this folder are not followed ({links_out} found)",
                root.display()
            ));
        }
        themes.sort();
        if themes.len() > MAX_WARP_THEMES {
            themes.truncate(MAX_WARP_THEMES);
            discovery.problems.push(format!(
                "{}: only the first {MAX_WARP_THEMES} Warp themes are listed",
                root.display()
            ));
        }
        discovery.entries.extend(themes.into_iter().map(|path| {
            let shown = path.strip_prefix(root).unwrap_or(&path).with_extension("");
            ImportEntry {
                label: format!("Warp: {}", shown.display()),
                source: SchemeSource::WarpFile(path),
            }
        }));
    }
}

/// Whether `path` is a link to somewhere outside `folder`. What the link says
/// is looked at first, because following one may take for ever.
async fn leads_out_of(fs: &dyn Fs, folder: &Path, path: &Path) -> bool {
    let Ok(target) = fs.read_link(path).await else {
        return false;
    };
    let Ok(real_folder) = fs.canonicalize(folder).await else {
        return true;
    };
    let target = match path.parent() {
        Some(parent) => normalize_path(&parent.join(target)),
        None => target,
    };
    if !target.starts_with(folder) && !target.starts_with(&real_folder) {
        return true;
    }
    match fs.canonicalize(path).await {
        Ok(real_path) => !real_path.starts_with(&real_folder),
        Err(_) => true,
    }
}

/// The paths in `folder`, sorted, or some `limit` of them when it has more;
/// none for a folder that is not there.
async fn folder_children(fs: &dyn Fs, folder: &Path, limit: usize) -> Vec<PathBuf> {
    if !fs.is_dir(folder).await {
        return Vec::new();
    }
    let Some(children) = fs.read_dir(folder).await.log_err() else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = children
        .take(limit)
        .filter_map(|child| async move { child.log_err() })
        .collect()
        .await;
    paths.sort();
    paths
}

/// Reads all of `reader`, refusing one that has more than a theme file may.
/// The size a file reports is no such limit: some report none, and are endless.
pub(crate) fn read_text(reader: &mut dyn Read) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("could not be read")?;
    ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "larger than 1 MB");
    String::from_utf8(bytes).context("could not be read")
}

/// The text of a file of another app's, refusing what is too large to be one.
async fn read_limited(fs: &dyn Fs, path: &Path) -> Result<String> {
    let shown = path.display();
    let metadata = fs
        .metadata(path)
        .await
        .with_context(|| format!("{shown}: could not be read"))?
        .with_context(|| format!("{shown}: no such file"))?;
    // Reading a pipe or a device would never end.
    ensure!(metadata.is_regular_file, "{shown}: not a file");
    let mut file = fs
        .open_sync(path)
        .await
        .with_context(|| format!("{shown}: could not be read"))?;
    let text = read_text(&mut file).with_context(|| shown.to_string())?;
    // Some Windows editors start a file with a byte order mark, which would
    // become part of the first key.
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// Reads the scheme behind `source`. `light` picks the half of a
/// `light:A,dark:B` theme in a chosen config file.
pub(crate) async fn load_scheme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    source: SchemeSource,
    light: bool,
) -> Result<ImportedScheme> {
    let (name, origin, colors) = match source {
        SchemeSource::WarpFile(path) => {
            let text = read_limited(fs, &path).await?;
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            return parse_warp(&text, stem).with_context(|| path.display().to_string());
        }
        SchemeSource::GhosttyFile(path) => {
            let config = parse_ghostty(&read_limited(fs, &path).await?);
            let theme = config.theme.map(|theme| match theme {
                GhosttyTheme::Single(name) => name,
                GhosttyTheme::LightDark { light: name, .. } if light => name,
                GhosttyTheme::LightDark { dark, .. } => dark,
            });
            let origin = path.display().to_string();
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let colors = over_theme(fs, locations, theme.as_deref(), config.colors)
                .await
                .with_context(|| origin.clone())?;
            let name = if GHOSTTY_CONFIG_NAMES.contains(&file_name) {
                "Ghostty config".to_string()
            } else {
                scheme_name(file_name).with_context(|| format!("{origin}: no name"))?
            };
            (name, origin, colors)
        }
        SchemeSource::GhosttyConfig {
            name,
            colors,
            theme,
        } => {
            let colors = over_theme(fs, locations, theme.as_deref(), colors)
                .await
                .context("Ghostty config")?;
            (name.to_string(), "Ghostty config".to_string(), colors)
        }
    };
    ensure!(
        colors != TerminalColorScheme::default(),
        "{origin}: no colour found"
    );
    Ok(ImportedScheme { name, colors })
}

async fn over_theme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    theme: Option<&str>,
    own: TerminalColorScheme,
) -> Result<TerminalColorScheme> {
    let Some(theme) = theme else {
        return Ok(own);
    };
    let path = find_ghostty_theme(fs, locations, theme).await?;
    let mut colors = parse_ghostty(&read_limited(fs, &path).await?).colors;
    colors.merge_from(&own);
    Ok(colors)
}

async fn find_ghostty_theme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    name: &str,
) -> Result<PathBuf> {
    if let Some(in_home) = name.strip_prefix("~/") {
        return Ok(locations.home.join(in_home));
    }
    if Path::new(name).is_absolute() {
        return Ok(PathBuf::from(name));
    }
    // A bare name is a file in a theme folder, never a path out of one.
    ensure!(
        !name.contains(['/', '\\']) && name != "." && name != "..",
        "`{name}` is not a theme name"
    );
    for folder in &locations.ghostty_themes {
        let path = folder.join(name);
        if fs.is_file(&path).await {
            return Ok(path);
        }
    }
    bail!("Ghostty theme `{name}` was not found")
}
