//! Writes an extension's files into a folder of their own.

use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail};
use async_zip::base::read::mem::ZipFileReader;
use futures::AsyncReadExt as _;
use i18n::{mark, tr_message};
use tempfile::TempDir;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    files: usize,
    bytes: u64,
}

pub(super) const LIMITS: Limits = Limits {
    files: 20_000,
    bytes: 200 * 1024 * 1024,
};

const TOO_LARGE: &str = mark("The extension is too large to install.");
const DAMAGED: &str = mark("The extension package is damaged.");
const WRITE_FAILED: &str = mark("Could not write the extension's files.");

/// A folder beside the installed ones, removed unless it is swapped in.
pub(super) fn staging(into: &Path) -> Result<TempDir> {
    fs::create_dir_all(into).context(WRITE_FAILED)?;
    tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(into)
        .context(WRITE_FAILED)
}

/// Puts a complete folder where `destination` is, keeping the old one until then.
pub(super) fn swap_in(staging: TempDir, destination: &Path) -> Result<()> {
    let failed = mark("Could not replace the installed extension. Close its pages and try again.");
    let rename = |from: &Path, to: &Path| crate::retry_while_busy(|| fs::rename(from, to));
    if !destination.exists() {
        return rename(staging.path(), destination).context(failed);
    }
    let parent = destination.parent().context(failed)?;
    let _turn = super::lock_installed(parent).context(failed)?;
    let aside = tempfile::Builder::new()
        .prefix(".replaced-")
        .tempdir_in(parent)
        .context(failed)?;
    let old = aside.path().join("old");
    rename(destination, &old).context(failed)?;
    if let Err(error) = rename(staging.path(), destination) {
        if let Err(restore) = rename(&old, destination) {
            // Dropping `aside` would delete the only copy left.
            let kept = aside.keep();
            log::error!(
                "the previous extension is left in {}: {restore}",
                kept.display()
            );
        }
        return Err(error).context(failed);
    }
    if let Err(error) = aside.close() {
        log::warn!("could not delete the replaced extension: {error}");
    }
    Ok(())
}

/// Relative names only, and none that Windows would read as another file.
fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.starts_with('/')
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && name
            .strip_suffix('/')
            .unwrap_or(name)
            .split('/')
            .all(|segment| {
                !segment.is_empty() && !segment.ends_with(['.', ' ']) && !is_device(segment)
            })
}

/// Windows opens these as devices wherever they appear.
fn is_device(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
}

/// How many entries the archive's end record claims. The zip reader makes room
/// for that many before it reads one, and a zip64 record can claim billions;
/// the end record then says 65,535.
fn claimed_entries(archive: &[u8]) -> Option<u16> {
    // The reader takes the last signature for the record, so this does too.
    let record = archive
        .windows(4)
        .rposition(|bytes| bytes == b"PK\x05\x06")?;
    let count = archive.get(record + 10..)?.first_chunk()?;
    Some(u16::from_le_bytes(*count))
}

/// Unpacks a zip archive, counting what actually comes out of it rather than
/// trusting the sizes it declares.
pub(super) fn unpack(archive: &[u8], into: &Path, limits: Limits) -> Result<()> {
    if claimed_entries(archive).is_some_and(|count| usize::from(count) > limits.files) {
        bail!(TOO_LARGE);
    }
    futures::executor::block_on(async {
        let reader = ZipFileReader::new(archive.to_vec())
            .await
            .context(DAMAGED)?;
        let entries = reader.file().entries();
        let declared = entries.iter().fold(0u64, |total, entry| {
            total.saturating_add(entry.uncompressed_size())
        });
        if entries.len() > limits.files || declared > limits.bytes {
            bail!(TOO_LARGE);
        }
        let mut written = 0u64;
        let mut files = 0;
        // The empty name is `into` itself.
        let mut folders = HashSet::from([PathBuf::new()]);
        let mut chunk = vec![0; 64 * 1024];
        for (index, entry) in entries.iter().enumerate() {
            let name = entry.filename().as_str().context(DAMAGED)?;
            if !is_safe_name(name) {
                bail!(tr_message!(
                    "The extension package has an unsafe file name: {name}",
                    name = format_args!("{:?}", name)
                ));
            }
            let target = into.join(name);
            let folder = if name.ends_with('/') {
                Some(Path::new(name))
            } else {
                Path::new(name).parent()
            };
            // A long name stands for a folder at each of its levels.
            for folder in folder.into_iter().flat_map(Path::ancestors) {
                if !folders.insert(folder.to_path_buf()) {
                    break;
                }
            }
            files += usize::from(!name.ends_with('/'));
            if files + folders.len() - 1 > limits.files {
                bail!(TOO_LARGE);
            }
            fs::create_dir_all(folder.map_or(into.to_path_buf(), |folder| into.join(folder)))
                .context(WRITE_FAILED)?;
            if name.ends_with('/') {
                continue;
            }
            // Refuses a second entry of the same name.
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .context(WRITE_FAILED)?;
            let mut content = reader.reader_with_entry(index).await.context(DAMAGED)?;
            loop {
                let length = content.read(&mut chunk).await.context(DAMAGED)?;
                if length == 0 {
                    break;
                }
                written = written.saturating_add(length as u64);
                if written > limits.bytes {
                    bail!(TOO_LARGE);
                }
                let part = chunk.get(..length).context(DAMAGED)?;
                file.write_all(part).context(WRITE_FAILED)?;
            }
        }
        Ok(())
    })
}

/// Copies an unpacked extension, without following any link out of it.
pub(super) fn copy(source: &Path, into: &Path, limits: Limits) -> Result<()> {
    let read_failed = mark("Could not read the extension's folder.");
    let mut folders = vec![(source.to_path_buf(), into.to_path_buf())];
    let mut files = 0;
    let mut bytes = 0;
    while let Some((source, into)) = folders.pop() {
        for entry in fs::read_dir(&source).context(read_failed)? {
            let entry = entry.context(read_failed)?;
            let kind = entry.file_type().context(read_failed)?;
            let target = into.join(entry.file_name());
            files += 1;
            if files > limits.files {
                bail!(TOO_LARGE);
            }
            if kind.is_dir() {
                fs::create_dir(&target).context(WRITE_FAILED)?;
                folders.push((entry.path(), target));
                continue;
            }
            if !kind.is_file() {
                return Err(anyhow!(tr_message!(
                    "The extension folder contains a link or special file: {path}",
                    path = entry.path().display()
                )));
            }
            let original = fs::File::open(entry.path()).context(read_failed)?;
            let mut file = fs::File::create(&target).context(WRITE_FAILED)?;
            let room = limits.bytes - bytes;
            let copied = std::io::copy(&mut original.take(room.saturating_add(1)), &mut file)
                .context(WRITE_FAILED)?;
            if copied > room {
                bail!(TOO_LARGE);
            }
            bytes += copied;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::crx::tests::zip_of;
    use std::fs;

    fn refused(archive: &[u8], into: &Path, limits: Limits) -> Option<String> {
        unpack(archive, into, limits)
            .err()
            .map(|error| error.to_string())
    }

    fn assert_refused(archive: &[u8], into: &Path, limits: Limits, expected: &str) {
        let error = refused(archive, into, limits).unwrap_or_default();
        assert!(error.contains(expected), "{expected:?}: {error:?}");
    }

    #[test]
    fn the_limits_are_two_hundred_megabytes_and_twenty_thousand_files() {
        assert_eq!((LIMITS.files, LIMITS.bytes), (20_000, 200 * 1024 * 1024));
    }

    #[test]
    fn files_and_folders_are_unpacked() -> Result<()> {
        let into = tempfile::tempdir()?;
        let archive = zip_of(&[
            ("manifest.json", b"{}"),
            ("icons/", b""),
            ("deep/er/file.js", b"code"),
            ("_locales/en/messages.json", b"{}"),
        ])?;
        unpack(&archive, into.path(), LIMITS)?;
        assert_eq!(fs::read(into.path().join("deep/er/file.js"))?, b"code");
        assert!(into.path().join("icons").is_dir());
        assert!(into.path().join("_locales/en/messages.json").is_file());
        Ok(())
    }

    #[test]
    fn no_entry_may_leave_the_folder_or_alias_another() -> Result<()> {
        let base = tempfile::tempdir()?;
        for name in [
            "../escape",
            "a/../../escape",
            "/absolute",
            "C:/drive",
            "a\\..\\..\\escape",
            "file:stream",
            "a//b",
            "./a",
            "a/.",
            "a/..",
            "trailing.",
            "trailing /x",
            "nul\0byte",
            "NUL",
            "sub/com1.js",
            "Aux/file.js",
        ] {
            let into = base.path().join("into");
            fs::create_dir_all(&into)?;
            let archive = zip_of(&[(name, b"x")])?;
            let error = refused(&archive, &into, LIMITS).unwrap_or_default();
            assert!(error.contains("unsafe file name"), "{name:?}: {error:?}");
            assert_eq!(fs::read_dir(&into)?.count(), 0, "{name:?}");
            assert_eq!(fs::read_dir(base.path())?.count(), 1, "{name:?}");
            fs::remove_dir_all(&into)?;
        }
        let into = tempfile::tempdir()?;
        let twice = zip_of(&[("same", b"one"), ("same", b"two")])?;
        assert_refused(&twice, into.path(), LIMITS, WRITE_FAILED);
        assert_eq!(fs::read(into.path().join("same"))?, b"one");
        let into = tempfile::tempdir()?;
        assert_refused(b"not a zip", into.path(), LIMITS, DAMAGED);
        assert_eq!(fs::read_dir(into.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn the_folders_a_name_stands_for_count_as_well() -> Result<()> {
        let archive = zip_of(&[("a/b/c/d", b"x"), ("a/b/e", b"y")])?;
        for (files, fits) in [(5, true), (4, false)] {
            let into = tempfile::tempdir()?;
            let limits = Limits { files, bytes: 100 };
            let error = refused(&archive, into.path(), limits);
            assert_eq!(error.as_deref(), (!fits).then_some(TOO_LARGE));
            assert_eq!(into.path().join("a/b/e").is_file(), fits);
        }
        Ok(())
    }

    #[test]
    fn an_archive_over_a_limit_is_refused() -> Result<()> {
        let archive = zip_of(&[("a", &[0; 600]), ("b", &[0; 600])])?;
        for (limits, fits) in [
            (
                Limits {
                    files: 2,
                    bytes: 1200,
                },
                true,
            ),
            (
                Limits {
                    files: 1,
                    bytes: 1200,
                },
                false,
            ),
            (
                Limits {
                    files: 2,
                    bytes: 1199,
                },
                false,
            ),
        ] {
            let into = tempfile::tempdir()?;
            let error = refused(&archive, into.path(), limits);
            assert_eq!(error.as_deref(), (!fits).then_some(TOO_LARGE));
            // Refused for what it declares, before anything is written.
            assert_eq!(fs::read_dir(into.path())?.count(), if fits { 2 } else { 0 });
        }
        Ok(())
    }

    /// `archive` with its end record saying it holds `count` entries.
    fn claiming(mut archive: Vec<u8>, count: u16) -> Result<Vec<u8>> {
        let record = archive.len().checked_sub(22).context("no end record")?;
        let counts = archive
            .get_mut(record + 8..record + 12)
            .context("no end record")?;
        counts.copy_from_slice(&[count.to_le_bytes(), count.to_le_bytes()].concat());
        Ok(archive)
    }

    /// `archive` with a zip64 record saying it holds `count` entries.
    fn claiming_in_zip64(archive: Vec<u8>, count: u64) -> Result<Vec<u8>> {
        let mut end = claiming(archive, u16::MAX)?;
        let mut archive: Vec<u8> = end.drain(..end.len() - 22).collect();
        let record_at = archive.len() as u64;
        archive.extend(b"PK\x06\x06");
        archive.extend(44u64.to_le_bytes());
        // Versions made by and needed, then this disk and the directory's.
        archive.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Entries on this disk and in all, then the directory's size and place.
        for value in [count, count, 0, 0] {
            archive.extend(value.to_le_bytes());
        }
        archive.extend(b"PK\x06\x07");
        archive.extend(0u32.to_le_bytes());
        archive.extend(record_at.to_le_bytes());
        archive.extend(1u32.to_le_bytes());
        archive.extend(end);
        Ok(archive)
    }

    #[test]
    fn more_entries_than_allowed_are_refused_before_the_archive_is_read() -> Result<()> {
        // The directory holds one entry, so only the claim can be what is refused.
        let archive = zip_of(&[("a", b"x")])?;
        let into = tempfile::tempdir()?;
        let plain = claiming(archive.clone(), 20_001)?;
        assert_refused(&plain, into.path(), LIMITS, TOO_LARGE);
        for count in [20_001, u64::MAX] {
            let zip64 = claiming_in_zip64(archive.clone(), count)?;
            assert_refused(&zip64, into.path(), LIMITS, TOO_LARGE);
        }
        assert_eq!(fs::read_dir(into.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn a_size_that_understates_the_content_does_not_get_past_the_limit() -> Result<()> {
        let mut archive = zip_of(&[("bomb", &[0; 100_000])])?;
        // Both headers claim one byte; the data still inflates to 100 000.
        let honest = 100_000u32.to_le_bytes();
        let mut patched = 0;
        for start in 0..archive.len().saturating_sub(3) {
            if archive.get(start..start + 4) == Some(&honest[..]) {
                if let Some(size) = archive.get_mut(start..start + 4) {
                    size.copy_from_slice(&1u32.to_le_bytes());
                    patched += 1;
                }
            }
        }
        assert!(patched >= 1);
        let into = tempfile::tempdir()?;
        let limits = Limits {
            files: 10,
            bytes: 1000,
        };
        assert_refused(&archive, into.path(), limits, TOO_LARGE);
        let written = fs::metadata(into.path().join("bomb")).map_or(0, |file| file.len());
        assert!(written <= 1001, "{written}");
        Ok(())
    }

    #[test]
    fn a_folder_is_copied_within_the_same_limits() -> Result<()> {
        let source = tempfile::tempdir()?;
        fs::create_dir_all(source.path().join("a"))?;
        fs::write(source.path().join("a/b"), [0; 100])?;
        fs::write(source.path().join("c"), [0; 100])?;
        let into = tempfile::tempdir()?;
        copy(source.path(), into.path(), LIMITS)?;
        assert_eq!(fs::read(into.path().join("a/b"))?.len(), 100);
        for limits in [
            Limits {
                files: 1,
                bytes: 200,
            },
            Limits {
                files: 9,
                bytes: 199,
            },
        ] {
            let into = tempfile::tempdir()?;
            let error = copy(source.path(), into.path(), limits)
                .err()
                .map(|error| error.to_string());
            assert_eq!(error.as_deref(), Some(TOO_LARGE));
            let copied: u64 = [into.path().join("a/b"), into.path().join("c")]
                .iter()
                .filter_map(|file| fs::metadata(file).ok())
                .map(|metadata| metadata.len())
                .sum();
            assert!(copied <= limits.bytes + 1, "{copied}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_a_link_is_refused() -> Result<()> {
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("secret"), "s")?;
        let source = tempfile::tempdir()?;
        std::os::unix::fs::symlink(outside.path(), source.path().join("link"))?;
        let into = tempfile::tempdir()?;
        let error = copy(source.path(), into.path(), LIMITS)
            .err()
            .map(|error| error.to_string());
        assert!(error.is_some_and(|error| error.contains("link")));
        assert!(!into.path().join("link").exists());
        Ok(())
    }
}
