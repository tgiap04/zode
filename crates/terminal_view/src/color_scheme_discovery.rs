//! Finds the colour schemes Ghostty, Kitty and Warp keep on this machine, and
//! reads the one that is picked. Files are only ever read, and only as data.

use std::io::Read;
use std::path::{Component, Path, PathBuf, Prefix};

use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use fs::Fs;
use futures::StreamExt as _;
use i18n::{Message, tr_message};
use settings::{MergeFromTrait as _, TerminalColorScheme};
use terminal::{
    GhosttyConfig, GhosttyTheme, ImportedScheme, parse_ghostty, parse_warp, scheme_name,
};
use util::{ResultExt as _, normalize_path};

use crate::kitty_config::read_kitty_config;

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_GHOSTTY_THEMES: usize = 2000;
const MAX_WARP_THEMES: usize = 200;
/// How many files and folders are looked at in search of Warp themes.
pub(crate) const MAX_WARP_ENTRIES: usize = 5000;
const MAX_WARP_FOLDER_DEPTH: usize = 3;
const GHOSTTY_CONFIG_NAMES: [&str; 2] = ["config", "config.ghostty"];
const KITTY_CONFIG_NAME: &str = "kitty.conf";

/// Where Ghostty, Kitty and Warp keep their configs and themes.
#[derive(Clone, Debug)]
pub(crate) struct SchemeLocations {
    pub home: PathBuf,
    /// Read in this order, a later one overriding an earlier one.
    pub ghostty_configs: Vec<PathBuf>,
    /// Read, in the same way, only when none of those is there.
    pub ghostty_fallback_configs: Vec<PathBuf>,
    /// Searched in this order: the user's themes shadow the bundled ones.
    pub ghostty_themes: Vec<PathBuf>,
    pub warp_themes: Vec<PathBuf>,
    /// The first of these that is there is the one Kitty reads.
    pub kitty_configs: Vec<PathBuf>,
}

impl SchemeLocations {
    pub fn from_environment() -> Self {
        let folder = |variable: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let config_home = folder("XDG_CONFIG_HOME");
        let app_data = folder("APPDATA");
        // It stands in for `XDG_CONFIG_HOME`, and only where that is unset.
        let local_app_data = folder("LOCALAPPDATA").filter(|_| config_home.is_none());
        let locations = Self::new(
            util::paths::home_dir().clone(),
            config_home,
            folder("XDG_DATA_HOME"),
            app_data.clone(),
        )
        .with_kitty_config_directory(folder("KITTY_CONFIG_DIRECTORY"));
        if cfg!(windows) {
            locations.with_windows_folders(local_app_data, app_data)
        } else {
            locations
        }
    }

    pub fn new(
        home: PathBuf,
        config_home: Option<PathBuf>,
        data_home: Option<PathBuf>,
        app_data: Option<PathBuf>,
    ) -> Self {
        let dot_config = home.join(".config");
        let config_home = config_home.unwrap_or_else(|| dot_config.clone());
        // Kitty has no Windows build.
        let mut kitty_folders = Vec::new();
        if !cfg!(windows) {
            kitty_folders.push(config_home.join("kitty"));
            if config_home != dot_config {
                kitty_folders.push(dot_config.join("kitty"));
            }
            if cfg!(target_os = "macos") {
                kitty_folders.push(home.join("Library/Preferences/kitty"));
            }
        }
        let mut config_folders = vec![config_home.join("ghostty")];
        if cfg!(target_os = "macos") {
            config_folders.push(home.join("Library/Application Support/com.mitchellh.ghostty"));
        }
        let ghostty_configs = ghostty_config_files(&config_folders);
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
            ghostty_fallback_configs: Vec::new(),
            ghostty_themes,
            warp_themes: warp_themes.into_iter().collect(),
            kitty_configs: kitty_folders
                .iter()
                .map(|folder| folder.join(KITTY_CONFIG_NAME))
                .collect(),
        }
    }

    /// `KITTY_CONFIG_DIRECTORY`, when it is set, is the only folder Kitty reads.
    pub fn with_kitty_config_directory(mut self, directory: Option<PathBuf>) -> Self {
        if let Some(directory) = directory {
            self.kitty_configs = vec![directory.join(KITTY_CONFIG_NAME)];
        }
        self
    }

    /// Adds where Ghostty's files are looked for on Windows: a config in
    /// `app_data` counts only when there is none anywhere else.
    pub fn with_windows_folders(
        mut self,
        local_app_data: Option<PathBuf>,
        app_data: Option<PathBuf>,
    ) -> Self {
        if let Some(folder) = local_app_data.map(|folder| folder.join("ghostty")) {
            self.ghostty_themes.push(folder.join("themes"));
            self.ghostty_configs.extend(ghostty_config_files(&[folder]));
        }
        if let Some(folder) = app_data.map(|folder| folder.join("ghostty")) {
            self.ghostty_themes.push(folder.join("themes"));
            self.ghostty_fallback_configs = ghostty_config_files(&[folder]);
        }
        self
    }
}

fn ghostty_config_files(folders: &[PathBuf]) -> Vec<PathBuf> {
    folders
        .iter()
        .flat_map(|folder| GHOSTTY_CONFIG_NAMES.map(|name| folder.join(name)))
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SchemeSource {
    /// What the Ghostty config itself sets, laid over the theme it names.
    GhosttyConfig {
        name: &'static str,
        colors: TerminalColorScheme,
        theme: Option<String>,
    },
    /// The colours of the Kitty config and of the files it includes.
    KittyConfig {
        colors: TerminalColorScheme,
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
    pub problems: Vec<Message>,
}

pub(crate) async fn discover(fs: &dyn Fs, locations: &SchemeLocations) -> Discovery {
    let mut discovery = Discovery {
        entries: Vec::new(),
        problems: Vec::new(),
    };
    add_current_config(fs, locations, &mut discovery).await;
    add_kitty_config(fs, locations, &mut discovery).await;
    add_ghostty_themes(fs, locations, &mut discovery).await;
    add_warp_themes(fs, locations, &mut discovery).await;
    discovery
}

async fn add_current_config(fs: &dyn Fs, locations: &SchemeLocations, discovery: &mut Discovery) {
    let mut config = GhosttyConfig::default();
    let mut paths = existing_files(fs, &locations.ghostty_configs).await;
    if paths.is_empty() {
        paths = existing_files(fs, &locations.ghostty_fallback_configs).await;
    }
    for path in paths {
        match read_limited(fs, path).await {
            Ok(text) => {
                let read = parse_ghostty(&text);
                config.colors.merge_from(&read.colors);
                config.theme = read.theme.or(config.theme);
            }
            Err(error) => discovery.problems.push(Message::of(&error)),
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

async fn existing_files<'a>(fs: &dyn Fs, paths: &'a [PathBuf]) -> Vec<&'a PathBuf> {
    let mut existing = Vec::new();
    for path in paths {
        if fs.is_file(path).await {
            existing.push(path);
        }
    }
    existing
}

async fn add_kitty_config(fs: &dyn Fs, locations: &SchemeLocations, discovery: &mut Discovery) {
    let files = existing_files(fs, &locations.kitty_configs).await;
    let Some(path) = files.first() else {
        return;
    };
    match read_kitty_config(fs, path, &locations.home).await {
        Ok(config) => {
            discovery.problems.extend(config.problems);
            if config.colors != TerminalColorScheme::default() {
                discovery.entries.push(ImportEntry {
                    label: "Kitty: current config".to_string(),
                    source: SchemeSource::KittyConfig {
                        colors: config.colors,
                    },
                });
            }
        }
        Err(error) => discovery.problems.push(Message::of(&error)),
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
                discovery.problems.push(tr_message!(
                    "{folder}: only the first {limit} Ghostty themes are listed",
                    folder = folder.display(),
                    limit = MAX_GHOSTTY_THEMES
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
                    discovery.problems.push(tr_message!(
                        "{root}: only the first {limit} files and folders were looked at",
                        root = root.display(),
                        limit = MAX_WARP_ENTRIES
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
            discovery.problems.push(tr_message!(
                "{root}: links out of this folder are not followed ({links_out} found)",
                root = root.display(),
                links_out
            ));
        }
        themes.sort();
        if themes.len() > MAX_WARP_THEMES {
            themes.truncate(MAX_WARP_THEMES);
            discovery.problems.push(tr_message!(
                "{root}: only the first {limit} Warp themes are listed",
                root = root.display(),
                limit = MAX_WARP_THEMES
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
pub(crate) async fn read_limited(fs: &dyn Fs, path: &Path) -> Result<String> {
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
/// `light:A,dark:B` theme in a chosen config file. What had to be left out of a
/// scheme that could still be read is added to `problems`.
pub(crate) async fn load_scheme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    source: SchemeSource,
    light: bool,
    problems: &mut Vec<Message>,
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
            let origin = path.display().to_string();
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let says_nothing =
                config.theme.is_none() && config.colors == TerminalColorScheme::default();
            // Kitty writes its files without `=`, so to the reader of
            // Ghostty's they say nothing.
            if file_name == KITTY_CONFIG_NAME || says_nothing {
                let kitty = read_kitty_config(fs, &path, &locations.home).await?;
                problems.extend(kitty.problems);
                let name = if file_name == KITTY_CONFIG_NAME {
                    "Kitty config".to_string()
                } else {
                    let stem = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or_default();
                    scheme_name(stem).with_context(|| format!("{origin}: no name"))?
                };
                (name, origin, kitty.colors)
            } else {
                let theme = config.theme.map(|theme| match theme {
                    GhosttyTheme::Single(name) => name,
                    GhosttyTheme::LightDark { light: name, .. } if light => name,
                    GhosttyTheme::LightDark { dark, .. } => dark,
                });
                let colors = over_theme(
                    fs,
                    locations,
                    theme.as_deref(),
                    ThemeNamedBy::PickedFile,
                    config.colors,
                )
                .await
                .with_context(|| origin.clone())?;
                let name = if GHOSTTY_CONFIG_NAMES.contains(&file_name) {
                    "Ghostty config".to_string()
                } else {
                    scheme_name(file_name).with_context(|| format!("{origin}: no name"))?
                };
                (name, origin, colors)
            }
        }
        SchemeSource::GhosttyConfig {
            name,
            colors,
            theme,
        } => {
            let colors = over_theme(
                fs,
                locations,
                theme.as_deref(),
                ThemeNamedBy::OwnConfig,
                colors,
            )
            .await
            .context("Ghostty config")?;
            (name.to_string(), "Ghostty config".to_string(), colors)
        }
        SchemeSource::KittyConfig { colors } => (
            "Kitty config".to_string(),
            "Kitty config".to_string(),
            colors,
        ),
    };
    ensure!(
        colors != TerminalColorScheme::default(),
        "{origin}: no colour found"
    );
    Ok(ImportedScheme { name, colors })
}

/// Who names a theme. The user's own Ghostty config may point at a file
/// anywhere on this machine, as Ghostty lets it. A file that was picked can
/// come from anywhere, so it names a theme in a theme folder and nothing else:
/// it would otherwise choose which file, on which machine, is opened.
#[derive(Clone, Copy, PartialEq)]
enum ThemeNamedBy {
    OwnConfig,
    PickedFile,
}

async fn over_theme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    theme: Option<&str>,
    named_by: ThemeNamedBy,
    own: TerminalColorScheme,
) -> Result<TerminalColorScheme> {
    let Some(theme) = theme else {
        return Ok(own);
    };
    let path = find_ghostty_theme(fs, locations, theme, named_by).await?;
    let mut colors = parse_ghostty(&read_limited(fs, &path).await?).colors;
    colors.merge_from(&own);
    Ok(colors)
}

async fn find_ghostty_theme(
    fs: &dyn Fs,
    locations: &SchemeLocations,
    name: &str,
    named_by: ThemeNamedBy,
) -> Result<PathBuf> {
    let path = match name.strip_prefix("~/") {
        Some(in_home) => Some(locations.home.join(in_home)),
        None => Path::new(name).is_absolute().then(|| PathBuf::from(name)),
    };
    if let Some(path) = path {
        ensure!(
            named_by == ThemeNamedBy::OwnConfig,
            "`{name}` is a path, and an imported file may only name a theme in a theme folder"
        );
        // Windows asks the machine such a path names to sign the user in
        // before it reads a byte.
        ensure!(
            !starts_off_this_machine(&path),
            "`{name}` is not a file on this machine"
        );
        return Ok(path);
    }
    // A bare name is a file in a theme folder, never a path out of one.
    ensure!(
        is_bare_name(name),
        "`{name}` is not a theme name{}",
        match named_by {
            ThemeNamedBy::OwnConfig => "",
            ThemeNamedBy::PickedFile =>
                ", and an imported file may only name a theme in a theme folder",
        }
    );
    for folder in &locations.ghostty_themes {
        let path = folder.join(name);
        if fs.is_file(&path).await {
            return Ok(path);
        }
    }
    bail!("Ghostty theme `{name}` was not found")
}

/// Whether `path` begins with anything but a drive, which only a Windows path
/// can: the share of another machine, or a device.
fn starts_off_this_machine(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if !matches!(prefix.kind(), Prefix::Disk(_))
    )
}

/// One name and nothing else: `C:Night` is a path on Windows though it has no
/// separator, and joined to a folder it leaves that folder.
fn is_bare_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    !name.contains(['/', '\\'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
}
