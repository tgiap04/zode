use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::devtools::devtools_protocol::new_page_token;

/// Names handed out and not yet seen on disk. A webview creates the file some
/// time after the handler returns, so two downloads starting together would
/// otherwise be given the same name.
#[derive(Default)]
pub(crate) struct DownloadNames {
    reserved: Mutex<VecDeque<PathBuf>>,
}

/// Enough to cover downloads still starting; older reservations are long on
/// disk or were cancelled, and a cancelled one only costs a skipped name.
const MAX_RESERVED: usize = 64;
/// A page can have the same file downloaded in a loop, and every number is
/// looked for on disk.
const MAX_NUMBERED: usize = 100;

impl DownloadNames {
    pub(crate) fn reserve(
        &self,
        downloads_dir: &Path,
        suggested: &Path,
        url: &str,
        exists_on_disk: impl Fn(&Path) -> bool,
    ) -> PathBuf {
        let mut reserved = self.reserved.lock().unwrap_or_else(PoisonError::into_inner);
        reserved.retain(|path| !exists_on_disk(path));
        let destination = download_destination(downloads_dir, suggested, url, |path| {
            exists_on_disk(path) || reserved.iter().any(|taken| taken == path)
        });
        if reserved.len() >= MAX_RESERVED {
            reserved.pop_front();
        }
        reserved.push_back(destination.clone());
        destination
    }
}

/// Where a download is saved: the downloads folder, under the name the server
/// suggested (or the URL's last segment), never overwriting a file already
/// there. `exists` is injected so the naming can be tested without a disk.
pub(crate) fn download_destination(
    downloads_dir: &Path,
    suggested: &Path,
    url: &str,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let name = suggested
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| name_from_url(url))
        .unwrap_or_else(|| "download".to_string());
    let name = sanitize(&name);

    let candidate = downloads_dir.join(&name);
    if !exists(&candidate) {
        return candidate;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (name.clone(), String::new()),
    };
    (1..=MAX_NUMBERED)
        .map(|index| downloads_dir.join(format!("{stem} ({index}){extension}")))
        .find(|candidate| !exists(candidate))
        .unwrap_or_else(|| downloads_dir.join(format!("{stem} ({}){extension}", new_page_token())))
}

/// Moves a finished download to `destination`, or to the next free name beside
/// it: something may have been saved there since the name was chosen.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn keep_download(file: &Path, destination: &Path) -> std::io::Result<PathBuf> {
    let folder = destination.parent().unwrap_or(Path::new(""));
    std::fs::create_dir_all(folder)?;
    let mut kept = destination.to_path_buf();
    while let Err(error) = std::fs::File::create_new(&kept) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        kept = download_destination(folder, destination, "", |path| {
            path.symlink_metadata().is_ok()
        });
    }
    // The name is this download's now, held by an empty file it replaces. It
    // can come from another disk, where only a copy gets it across.
    let moved = std::fs::rename(file, &kept)
        .or_else(|_| std::fs::copy(file, &kept).and_then(|_| std::fs::remove_file(file)));
    if let Err(error) = moved {
        std::fs::remove_file(&kept)?;
        return Err(error);
    }
    Ok(kept)
}

fn name_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let last = path.rsplit('/').next()?;
    (!last.is_empty() && !last.contains(':')).then(|| last.to_string())
}

/// The longest file name kept, in bytes; filesystems stop at 255 and the
/// ` (n)` suffix still has to fit.
const MAX_NAME_BYTES: usize = 200;

/// Names Windows treats as devices, with or without an extension.
const WINDOWS_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A server picks the suggested name, so it must not climb out of the folder,
/// and a name another system cannot hold is changed here rather than failing
/// the download there.
fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.').trim_end_matches(['.', ' ']);
    let trimmed = truncate_name(trimmed);
    if trimmed.is_empty() {
        return "download".to_string();
    }
    let stem = trimmed.split('.').next().unwrap_or_default().trim_end();
    if WINDOWS_DEVICE_NAMES
        .iter()
        .any(|device| device.eq_ignore_ascii_case(stem))
    {
        format!("_{trimmed}")
    } else {
        trimmed
    }
}

/// Shortens the stem, keeping a short extension, on a character boundary.
fn truncate_name(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 && name.len() - index <= 20 => name.split_at(index),
        _ => (name, ""),
    };
    let mut end = MAX_NAME_BYTES
        .saturating_sub(extension.len())
        .min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", stem[..end].trim_end_matches(['.', ' ']))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn dl(name: &str) -> PathBuf {
        Path::new("/dl").join(name)
    }

    fn destination(suggested: &str, url: &str, taken: &[&str]) -> PathBuf {
        let taken: HashSet<PathBuf> = taken
            .iter()
            .map(|name| Path::new("/dl").join(name))
            .collect();
        download_destination(Path::new("/dl"), Path::new(suggested), url, |path| {
            taken.contains(path)
        })
    }

    #[test]
    fn uses_the_suggested_name() {
        assert_eq!(
            destination("/tmp/report.pdf", "https://x.test/a", &[]),
            dl("report.pdf")
        );
    }

    #[test]
    fn falls_back_to_the_url_then_a_default() {
        assert_eq!(
            destination("", "https://x.test/files/data.csv?token=1", &[]),
            dl("data.csv")
        );
        assert_eq!(destination("", "https://x.test/", &[]), dl("download"));
    }

    #[test]
    fn never_overwrites_an_existing_file() {
        assert_eq!(
            destination("/tmp/report.pdf", "", &["report.pdf", "report (1).pdf"]),
            dl("report (2).pdf")
        );
        assert_eq!(
            destination("/tmp/README", "", &["README"]),
            dl("README (1)")
        );
    }

    #[test]
    fn a_hostile_name_stays_inside_the_folder() {
        assert_eq!(destination("", "https://x.test/..", &[]), dl("download"));
        assert_eq!(destination(".bashrc", "", &[]), dl("bashrc"));
    }

    /// Only where a backslash is not a path separator can it reach the name.
    #[cfg(not(windows))]
    #[test]
    fn backslashes_in_a_name_are_neutralized() {
        assert_eq!(destination("..\\..\\evil.sh", "", &[]), dl("_.._evil.sh"));
    }

    #[test]
    fn windows_device_names_are_made_ordinary() {
        assert_eq!(destination("CON", "", &[]), dl("_CON"));
        assert_eq!(destination("aux.txt", "", &[]), dl("_aux.txt"));
        assert_eq!(destination("Com1.tar.gz", "", &[]), dl("_Com1.tar.gz"));
        assert_eq!(destination("console.log", "", &[]), dl("console.log"));
    }

    #[test]
    fn names_a_filesystem_may_refuse_are_cleaned() {
        assert_eq!(destination("report.", "", &[]), dl("report"));
        assert_eq!(destination("report .pdf ", "", &[]), dl("report .pdf"));
        assert_eq!(
            destination("a<b>c|d?e*f\"g.txt", "", &[]),
            dl("a_b_c_d_e_f_g.txt")
        );
        assert_eq!(destination("tab\there.txt", "", &[]), dl("tab_here.txt"));
        assert_eq!(destination("...", "", &[]), dl("download"));
    }

    #[test]
    fn a_very_long_name_is_cut_but_keeps_its_extension() {
        let long = format!("{}.pdf", "é".repeat(300));
        let name = destination(&long, "", &[]);
        let name = name
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a name");
        assert!(name.len() <= 200, "{} bytes", name.len());
        assert!(name.ends_with(".pdf"));
    }

    #[test]
    fn two_downloads_started_together_get_different_names() {
        let names = DownloadNames::default();
        let nothing_on_disk = |_: &Path| false;
        let first = names.reserve(Path::new("/dl"), Path::new("a.zip"), "", nothing_on_disk);
        let second = names.reserve(Path::new("/dl"), Path::new("a.zip"), "", nothing_on_disk);
        assert_eq!(first, dl("a.zip"));
        assert_eq!(second, dl("a (1).zip"));
    }

    #[test]
    fn a_name_is_free_again_once_its_file_is_on_disk_and_gone() {
        let names = DownloadNames::default();
        let first = names.reserve(Path::new("/dl"), Path::new("a.zip"), "", |_| false);
        // The file appeared, so the reservation is no longer needed...
        let second = names.reserve(Path::new("/dl"), Path::new("a.zip"), "", |path| {
            path == first
        });
        assert_eq!(second, dl("a (1).zip"));
        // ...and when it is deleted, the name can be used again.
        let third = names.reserve(Path::new("/dl"), Path::new("a.zip"), "", |path| {
            path == second
        });
        assert_eq!(third, dl("a.zip"));
    }

    #[test]
    fn a_finished_download_never_replaces_a_file() {
        let folder = tempfile::tempdir().expect("a folder");
        let destination = folder.path().join("made/report.pdf");
        let finish = |contents: &str| {
            let file = folder.path().join("partial");
            std::fs::write(&file, contents).expect("written");
            let kept = keep_download(&file, &destination).expect("kept");
            assert!(!file.exists());
            assert_eq!(std::fs::read_to_string(&kept).expect("read"), contents);
            kept
        };
        assert_eq!(finish("first"), destination);
        assert_eq!(finish("second"), folder.path().join("made/report (1).pdf"));
        assert_eq!(
            std::fs::read_to_string(&destination).expect("read"),
            "first"
        );

        let missing = folder.path().join("missing");
        assert!(keep_download(&missing, &destination).is_err());
        assert!(!folder.path().join("made/report (2).pdf").exists());
    }

    #[test]
    fn a_name_taken_over_and_over_is_not_counted_for_ever() {
        let looked_at = std::cell::Cell::new(0);
        let name = download_destination(Path::new("/dl"), Path::new("a.zip"), "", |_| {
            looked_at.set(looked_at.get() + 1);
            true
        });
        assert!(looked_at.get() <= MAX_NUMBERED + 1);
        assert_ne!(name, dl("a.zip"));
        assert!(name.extension().is_some_and(|extension| extension == "zip"));
    }

    #[test]
    fn reservations_are_bounded() {
        let names = DownloadNames::default();
        for _ in 0..1000 {
            names.reserve(Path::new("/dl"), Path::new("a.zip"), "", |_| false);
        }
        assert!(names.reserved.lock().expect("lock").len() <= 64);
    }
}
