//! What the in-IDE browser keeps on disk, and what it reads from other browsers.

pub mod cookies;
pub mod extensions;
pub mod passwords;
pub mod profiles;

use std::{
    io::Write as _,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use i18n::mark;
use ring::rand::{SecureRandom as _, SystemRandom};

pub use cookies::{
    BrowserProfile, Cookie, Imported, InstalledBrowser, SameSite, SiteFilter, Skipped,
    delete_old_copies, installed_browsers, read_browser, read_file,
};
pub use extensions::{Extension, download_url, install_crx, install_folder, store_id};
pub use passwords::{CsvImport, Login, Vault, origin_of};
pub use profiles::{Profile, ProfileId, Profiles, data_directory};
pub use zeroize::Zeroizing;

/// Windows refuses to replace or rename a file while a virus scanner or indexer
/// has it open, which lasts a moment after it is written.
const BUSY_ATTEMPTS: usize = 10;

/// Readers see either the old file or the whole new one.
fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    let mut pending = Some(file);
    retry_while_busy(|| {
        let file = pending.take().ok_or(std::io::ErrorKind::NotFound)?;
        file.persist(path).map(drop).map_err(|error| {
            pending = Some(error.file);
            error.error
        })
    })?;
    Ok(())
}

/// Held while the file at `path` is read, changed and written: several copies of
/// Zode, one per release channel, share what is here. Waits its turn.
pub fn lock(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(name)?;
    file.lock()?;
    Ok(file)
}

fn random_bytes<const LENGTH: usize>() -> Result<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!(mark("The system could not provide random numbers.")))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Whether another program, most often a virus scanner, has the file open.
fn is_busy(error: &std::io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    error.kind() == std::io::ErrorKind::PermissionDenied
        || cfg!(windows) && error.raw_os_error() == Some(SHARING_VIOLATION)
}

fn retry_while_busy<T>(mut operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut attempts = 1;
    loop {
        match operation() {
            Err(error) if is_busy(&error) && attempts < BUSY_ATTEMPTS => {
                std::thread::sleep(Duration::from_millis(10) * attempts as u32);
                attempts += 1;
            }
            outcome => return outcome,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    fn after_failures(failures: usize, kind: ErrorKind) -> (std::io::Result<()>, usize) {
        let mut calls = 0;
        let outcome = retry_while_busy(|| {
            calls += 1;
            if calls > failures {
                Ok(())
            } else {
                Err(Error::from(kind))
            }
        });
        (outcome, calls)
    }

    #[test]
    fn a_file_another_program_holds_for_a_moment_is_tried_again() {
        let (outcome, calls) = after_failures(3, ErrorKind::PermissionDenied);
        assert!(outcome.is_ok());
        assert_eq!(calls, 4);
        let (outcome, calls) = after_failures(usize::MAX, ErrorKind::PermissionDenied);
        assert!(outcome.is_err());
        assert_eq!(calls, BUSY_ATTEMPTS);
        let (outcome, calls) = after_failures(usize::MAX, ErrorKind::NotFound);
        assert!(outcome.is_err());
        assert_eq!(calls, 1);
    }
}
