//! Small JSON files, read whole and replaced whole.

use std::{
    fs::{File, TryLockError},
    io::Write as _,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use serde::{Serialize, de::DeserializeOwned};

/// The file's contents, or the default when there is no file yet. A file that
/// cannot be read is an error rather than a default: saving over it would lose
/// what the user put there.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match std::fs::read(path) {
        Ok(contents) => serde_json::from_slice(&contents)
            .with_context(|| format!("{} is not readable", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Replaces the file in one step, so a crash leaves the old one or the new
/// one. Readable by its owner only: some of these hold keys.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let directory = path.parent().context("the file has no directory")?;
    std::fs::create_dir_all(directory)?;
    // `NamedTempFile` is created with mode 0600 on Unix.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    replace(file, path)
}

/// How long a file another program has open is waited for.
const HELD_FOR: Duration = Duration::from_secs(2);

/// Tries again for a while what Windows refuses because something has a file
/// open: a virus scanner or the search index opens one just because it was
/// written.
pub(crate) fn when_free(mut attempt: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        match attempt() {
            Err(error)
                if cfg!(windows)
                    && error.kind() == std::io::ErrorKind::PermissionDenied
                    && started.elapsed() <= HELD_FOR =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            done => return done,
        }
    }
}

/// Puts `file` in the place of the one at `path`.
pub(crate) fn replace(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    let mut waiting = Some(file);
    when_free(|| {
        let Some(file) = waiting.take() else {
            return Ok(());
        };
        file.persist(path).map(drop).map_err(|refused| {
            waiting = Some(refused.file);
            refused.error
        })
    })
    .with_context(|| format!("writing {}", path.display()))
}

fn open_lock(path: &Path) -> Result<File> {
    let directory = path.parent().context("the lock has no directory")?;
    std::fs::create_dir_all(directory)?;
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Waits until no other process has the file at `path` locked, and locks it
/// until what this gives is dropped or the process ends. Blocking.
pub fn lock(path: &Path) -> Result<File> {
    let file = open_lock(path)?;
    file.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(file)
}

/// [`lock`], or `None` when another has it.
pub fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = open_lock(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Held from reading a file to replacing it, so that two changes made at once
/// both last. One for every file: changes are rare and quick.
pub fn exclusive() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads the file, has it changed and writes it back, unless `change` fails.
/// Gives the contents as they now are. Other processes are held off by a lock
/// on the file's sibling `.lock`, which `change` must therefore not take.
/// Blocking.
pub fn update<T: Serialize + DeserializeOwned + Default>(
    path: &Path,
    change: impl FnOnce(&mut T) -> Result<()>,
) -> Result<T> {
    // The other processes first: waiting for one must not hold up the other
    // files of this one, and both locks are always taken in this order.
    let _locked = lock(&path.with_extension("lock"))?;
    let _exclusive = exclusive();
    let mut value = load(path)?;
    change(&mut value)?;
    save(path, &value)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_made_at_once_all_last_and_a_failed_one_leaves_no_trace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list.json");
        std::thread::scope(|scope| {
            for number in 0..8 {
                let path = &path;
                scope.spawn(move || {
                    update(path, |list: &mut Vec<u32>| {
                        list.push(number);
                        Ok(())
                    })
                    .unwrap()
                });
            }
        });
        let failed = update(&path, |list: &mut Vec<u32>| {
            list.clear();
            anyhow::bail!("no")
        });
        assert!(failed.is_err());
        let mut list = load::<Vec<u32>>(&path).unwrap();
        list.sort_unstable();
        assert_eq!(list, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn a_file_being_changed_is_locked_against_other_processes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list.json");
        let lock_file = path.with_extension("lock");
        let is_free = || try_lock(&lock_file).unwrap().is_some();
        let mut was_free = true;
        update(&path, |list: &mut Vec<u32>| {
            was_free = is_free();
            list.push(1);
            Ok(())
        })
        .unwrap();
        assert!(!was_free, "another process could have changed it");
        assert!(is_free());

        let failed = update(&path, |_: &mut Vec<u32>| anyhow::bail!("no"));
        assert!(failed.is_err());
        assert!(is_free());
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), [1]);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_another_program_holds_for_a_moment_is_still_replaced() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list.json");
        save(&path, &vec![1]).unwrap();
        // Shared for reading only, as a scanner does.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        std::thread::scope(|scope| {
            let saving = scope.spawn(|| save(&path, &vec![2]));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!saving.is_finished());
            drop(held);
            saving.join().unwrap().unwrap();
        });
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), [2]);
    }

    #[test]
    fn a_missing_file_is_empty_and_a_broken_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("list.json");
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), Vec::<u32>::new());
        save(&path, &vec![1, 2]).unwrap();
        save(&path, &vec![3]).unwrap();
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), [3]);
        std::fs::write(&path, "[1,").unwrap();
        assert!(load::<Vec<u32>>(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[1,");
    }
}
