//! Where the sign-in and the pairing key are kept on a machine whose keychain
//! may not be there.
//!
//! A server usually runs no secret service, and macOS keeps its keychain locked
//! for a login over SSH. Then they can be kept in a file only this user may
//! read, but only after the person at the terminal has said so: the file's
//! being there is what says it later.

use anyhow::{Context as _, Result, bail};
use credentials_provider::CredentialsProvider;
use futures::{FutureExt as _, StreamExt as _, channel::mpsc};
use gpui::{App, AsyncApp};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    future::Future,
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use zode_credentials_provider::ZodeCredentialsProvider;

use super::say;

/// A secret service that has to be unlocked waits for somebody to do it.
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// Ends the name of a file that is still being written.
const UNFINISHED: &str = ".new";
/// Tells apart the files this process writes.
static SAVES: AtomicU64 = AtomicU64::new(0);
const PROBE_NAME: &str = "zode-serve-keychain-check";

const QUESTION: &str = "\
The system keychain cannot be used here, so there is nowhere safe to keep your sign-in, the key \
paired devices trust and the other tokens Zode saves.
Zode can keep them in a file that only your user may read:
    {file}
Anyone who can read your files, or a backup of them, could then act as you. Keep them there? [yes/no]";

fn credentials_file() -> PathBuf {
    paths::data_dir().join("serve").join("credentials.json")
}

/// Uses the file from an earlier `--serve`, if there is one. `false` if not.
pub(crate) fn use_saved_file(cx: &mut App) -> bool {
    let file = credentials_file();
    let exists = file.exists();
    if exists {
        use_file(file, cx);
    }
    exists
}

fn use_file(file: PathBuf, cx: &mut App) {
    cx.set_global(ZodeCredentialsProvider(Arc::new(FileCredentials::new(
        file,
    ))));
}

/// Settles where credentials are kept before anything reads them, asking in the
/// terminal when the keychain is of no use. `lines` is what is typed there,
/// `None` when nobody is.
pub(crate) fn choose(
    lines: Option<&mut mpsc::UnboundedReceiver<String>>,
    cx: &mut App,
) -> Result<()> {
    if zode_credentials_provider::keeps_credentials_in_plain_file(cx) || use_saved_file(cx) {
        return Ok(());
    }
    let Err(error) = check_keychain(cx) else {
        return Ok(());
    };
    log::warn!("the system keychain cannot be used: {error:#}");
    let file = credentials_file();
    let Some(lines) = lines else {
        bail!(
            "the system keychain cannot be used ({error:#}). Start Zode with `--serve` once in a \
             terminal, where Zode can ask whether to keep your sign-in in a file instead"
        );
    };
    say(&QUESTION.replace("{file}", &file.display().to_string()));
    let answer = cx.foreground_executor().block_on(lines.next());
    if !answer.is_some_and(|answer| answer.trim().eq_ignore_ascii_case("yes")) {
        bail!("there is nowhere to keep your sign-in, so Zode did not start");
    }
    FileCredentials::new(file.clone())
        .change(|_| {})
        .with_context(|| format!("could not create {}", file.display()))?;
    use_file(file, cx);
    Ok(())
}

/// Only saving something shows that it can be saved: a locked keychain still
/// says of an entry that it is not there.
fn check_keychain(cx: &mut App) -> Result<()> {
    let write = cx.write_credentials(PROBE_NAME, PROBE_NAME, b"check");
    let written = finish_in_time(write, cx)?;
    written?;
    let delete = cx.delete_credentials(PROBE_NAME);
    finish_in_time(delete, cx)?
}

fn finish_in_time<T>(work: impl Future<Output = T>, cx: &App) -> Result<T> {
    let timeout = cx.background_executor().timer(KEYCHAIN_TIMEOUT).fuse();
    let work = work.fuse();
    cx.foreground_executor().block_on(async move {
        futures::pin_mut!(timeout, work);
        futures::select_biased! {
            output = work => Ok(output),
            _ = timeout => bail!("it did not answer"),
        }
    })
}

type Saved = BTreeMap<String, (String, Vec<u8>)>;

struct FileCredentials {
    file: PathBuf,
}

impl FileCredentials {
    fn new(file: PathBuf) -> Self {
        Self { file }
    }

    fn change(&self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        let _changing = lock(&self.file)?;
        let mut saved = load(&self.file)?;
        change(&mut saved);
        save(&self.file, &saved)
    }
}

/// Waits until nobody else changes `file`, and keeps them from it until this is
/// dropped: `zode --run-mcp` saves there too while `zode --serve` runs. The
/// lock is on a file beside it, since `file` itself is replaced by each change.
fn lock(file: &Path) -> Result<File> {
    let directory = file.parent().context("the file has no folder")?;
    let mut directories = std::fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut directories, 0o700);
    directories.create(directory)?;

    let path = file.with_extension("lock");
    let lock = private_file()
        .create(true)
        .open(&path)
        .with_context(|| format!("could not open {}", path.display()))?;
    lock.lock()
        .with_context(|| format!("could not lock {}", path.display()))?;
    Ok(lock)
}

/// Options for writing a file that is this user's alone from the start.
fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// What is in `file`. One that cannot be read is an error and never "nothing
/// saved": the pairing key would then be replaced, and every paired device with
/// it lost.
fn load(file: &Path) -> Result<Saved> {
    let contents = match std::fs::read(file) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Saved::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", file.display()));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(file)?.permissions().mode();
        if mode & 0o077 != 0 {
            bail!(
                "{} can be read by other users of this machine. Make it yours alone with \
                 `chmod 600`, and sign in again if they are not people you trust",
                file.display()
            );
        }
    }
    // Not the parser's own words, which can quote the file.
    serde_json::from_slice(&contents)
        .ok()
        .with_context(|| format!("{} is damaged", file.display()))
}

/// Replaces `file` in one step, so that a crash leaves the old one or the new.
/// Only for who holds its [`lock`].
fn save(file: &Path, saved: &Saved) -> Result<()> {
    remove_unfinished(file)?;
    let unfinished = file.with_extension(format!(
        "json.{}-{}{UNFINISHED}",
        std::process::id(),
        SAVES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = private_file().create_new(true).open(&unfinished)?;
    output.write_all(&serde_json::to_vec(saved)?)?;
    output.sync_all()?;
    std::fs::rename(&unfinished, file)?;
    Ok(())
}

/// Deletes what a writer that crashed left beside `file`: a copy of the
/// secrets that nobody would ever delete otherwise.
fn remove_unfinished(file: &Path) -> Result<()> {
    let directory = file.parent().context("the file has no folder")?;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(UNFINISHED) {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

impl CredentialsProvider for FileCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move { Ok(load(&self.file)?.remove(url)) }.boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            self.change(|saved| {
                saved.insert(url.to_string(), (username.to_string(), password.to_vec()));
            })
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            self.change(|saved| {
                saved.remove(url);
            })
        }
        .boxed_local()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::os::unix::fs::PermissionsExt as _;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("it is there")
            .permissions()
            .mode()
            & 0o777
    }

    #[gpui::test]
    async fn what_is_saved_is_read_back_and_nobody_else_may_read_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("a folder");
        let file = directory.path().join("serve").join("credentials.json");
        let credentials = FileCredentials::new(file.clone());
        let cx = &cx.to_async();
        assert_eq!(
            credentials.read_credentials("a", cx).await.expect("reads"),
            None
        );
        for (url, password) in [("a", b"one"), ("b", b"two"), ("a", b"six")] {
            credentials
                .write_credentials(url, "ada", password, cx)
                .await
                .expect("writes");
        }
        assert_eq!(
            credentials.read_credentials("a", cx).await.expect("reads"),
            Some(("ada".to_string(), b"six".to_vec()))
        );
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().expect("a folder")), 0o700);

        credentials
            .delete_credentials("a", cx)
            .await
            .expect("deletes");
        assert_eq!(
            credentials.read_credentials("a", cx).await.expect("reads"),
            None
        );
        assert!(
            credentials
                .read_credentials("b", cx)
                .await
                .expect("reads")
                .is_some()
        );
    }

    #[gpui::test]
    async fn a_file_that_cannot_be_trusted_is_an_error_and_not_an_empty_one(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("a folder");
        let file = directory.path().join("credentials.json");
        let credentials = FileCredentials::new(file.clone());
        let cx = &cx.to_async();
        credentials
            .write_credentials("a", "ada", b"hush-hush", cx)
            .await
            .expect("writes");

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).expect("changes");
        let error = credentials
            .read_credentials("a", cx)
            .await
            .expect_err("others can read it");
        assert!(error.to_string().contains("chmod 600"), "{error}");

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("changes");
        std::fs::write(&file, r#"{"a": "hush-hush""#).expect("damages it");
        let error = credentials
            .read_credentials("a", cx)
            .await
            .expect_err("it is damaged");
        assert!(!format!("{error:#}").contains("hush-hush"), "{error:#}");
        credentials
            .write_credentials("b", "ada", b"new", cx)
            .await
            .expect_err("a damaged file is not written over");
        assert_eq!(
            std::fs::read_to_string(&file).expect("reads"),
            r#"{"a": "hush-hush""#
        );
    }

    /// As `zode --serve` and `zode --run-mcp` are: two processes that share
    /// nothing but the folder.
    #[test]
    fn what_two_processes_save_at_once_is_all_kept() {
        let directory = tempfile::tempdir().expect("a folder");
        let file = directory.path().join("serve").join("credentials.json");
        let writers = ["serve", "mcp", "third"].map(|writer| {
            let credentials = FileCredentials::new(file.clone());
            std::thread::spawn(move || {
                for index in 0..40 {
                    credentials
                        .change(|saved| {
                            saved.insert(
                                format!("{writer} {index}"),
                                ("ada".to_string(), b"key".to_vec()),
                            );
                        })
                        .expect("saves");
                }
            })
        });
        for writer in writers {
            writer.join().expect("no writer failed");
        }
        assert_eq!(load(&file).expect("reads").len(), 120);
        assert_eq!(mode(&file), 0o600);
        let mut left: Vec<_> = std::fs::read_dir(file.parent().expect("a folder"))
            .expect("reads")
            .map(|entry| entry.expect("reads").file_name())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["credentials.json", "credentials.lock"],
            "no copy of the secrets is left behind"
        );
    }
}
