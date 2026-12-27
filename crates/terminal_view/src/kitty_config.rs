//! Reads a `kitty.conf` and the files it includes. Only colours are taken, and
//! nothing a config says to run is run.

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use fs::Fs;
use i18n::{Message, tr_message};
use settings::TerminalColorScheme;
use terminal::{KittyLine, kitty_lines, set_kitty_color};
use util::normalize_path;

use crate::color_scheme_discovery::read_limited;

const MAX_INCLUDE_DEPTH: usize = 5;
/// Includes past this many are not looked at, whether or not they can be read.
const MAX_INCLUDES: usize = 64;

#[derive(Debug, Default)]
pub(crate) struct KittyConfig {
    pub colors: TerminalColorScheme,
    /// The includes that had to be left out.
    pub problems: Vec<Message>,
}

/// Fails only when `path` itself cannot be read.
pub(crate) async fn read_kitty_config(
    fs: &dyn Fs,
    path: &Path,
    home: &Path,
) -> Result<KittyConfig> {
    let main = normalize_path(path);
    let root = main.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut config = KittyConfig::default();
    let mut includes = 0;
    // The files being read, each included by the one before it, and the folder
    // a relative include of each may not lead out of.
    let lines = kitty_lines(&read_limited(fs, &main).await?).into_iter();
    let mut open = vec![(main, root, lines)];
    while let Some((file, root, lines)) = open.last_mut() {
        let Some(line) = lines.next() else {
            open.pop();
            continue;
        };
        let name = match line {
            KittyLine::Setting { key, value } => {
                set_kitty_color(&mut config.colors, &key, &value);
                continue;
            }
            KittyLine::Include(name) => name,
        };
        includes += 1;
        if includes > MAX_INCLUDES {
            if includes == MAX_INCLUDES + 1 {
                config.problems.push(tr_message!(
                    "{file}: only the first {limit} includes are read",
                    file = file.display(),
                    limit = MAX_INCLUDES
                ));
            }
            continue;
        }
        let (file, root) = (file.clone(), root.clone());
        let read = async {
            let (included, root) = included_path(&name, &file, &root, home)?;
            ensure!(
                open.iter().all(|(open_file, ..)| *open_file != included),
                "it includes itself"
            );
            ensure!(open.len() <= MAX_INCLUDE_DEPTH, "included too deeply");
            let lines = kitty_lines(&read_limited(fs, &included).await?).into_iter();
            anyhow::Ok((included, root, lines))
        }
        .await;
        match read {
            Ok(included) => open.push(included),
            Err(error) => config.problems.push(tr_message!(
                "{file}: `include {name}` was left out: {error}",
                file = file.display(),
                name,
                error = format_args!("{:#}", error)
            )),
        }
    }
    Ok(config)
}

/// The file `name` stands for in `including`, and the folder that file's own
/// relative includes may not lead out of. A relative name stays inside `root`;
/// an absolute or `~/` one is taken as it is, and what lies beside it is its own.
fn included_path(
    name: &str,
    including: &Path,
    root: &Path,
    home: &Path,
) -> Result<(PathBuf, PathBuf)> {
    ensure!(!name.contains('$'), "variables are not expanded");
    let in_home = name.strip_prefix("~/");
    ensure!(
        !names_another_machine(name) && !in_home.is_some_and(names_another_machine),
        "it names a network path or a URL"
    );
    let named = match in_home {
        Some(in_home) => home.join(in_home),
        None => PathBuf::from(name),
    };
    let folder = including.parent().unwrap_or(root);
    if in_home.is_none() && !named.is_absolute() {
        let path = normalize_path(&folder.join(named));
        ensure!(path.starts_with(root), "it leads out of the config folder");
        return Ok((path, root.to_path_buf()));
    }
    let path = normalize_path(&named);
    let own_folder = match path.parent() {
        Some(parent) if !path.starts_with(root) => parent.to_path_buf(),
        _ => root.to_path_buf(),
    };
    Ok((path, own_folder))
}

/// Whether `name` is a network path or a URL. Merely looking at a
/// `\\host\share` path has Windows send the user's credentials to the host.
fn names_another_machine(name: &str) -> bool {
    let mut characters = name.chars();
    let mut is_separator = || matches!(characters.next(), Some('/' | '\\'));
    if is_separator() && is_separator() {
        return true;
    }
    name.split_once(':').is_some_and(|(scheme, rest)| {
        let is_scheme = scheme.len() > 1
            && scheme
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character));
        scheme.eq_ignore_ascii_case("file") || (is_scheme && rest.starts_with("//"))
    })
}

#[cfg(test)]
mod tests;
