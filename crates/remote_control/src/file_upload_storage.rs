//! Where uploads are kept on disk: a folder only this user can open, one folder
//! in it per upload, and the sweep that removes old ones.

use std::{
    collections::HashSet,
    fs::{DirBuilder, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use remote_relay_protocol::random_nonce;

/// Upload folders older than this are removed by a sweep. The file is for an
/// agent to read now, not to keep.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The most the uploads folder may hold before it takes no more. Uploads are
/// kept a day, so without it a device could fill the disk the system runs on.
pub(crate) const MAX_ROOT_BYTES: u64 = 200 * 1024 * 1024;

/// The most upload folders the uploads folder may hold before it takes no
/// more, empty ones included: each costs the file system an entry, and each
/// is looked at when the folder is measured.
pub(crate) const MAX_UPLOAD_FOLDERS: usize = 500;

/// The least time between two sweeps. Each reads the whole folder.
pub(crate) const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Where uploads go on this machine. On unix the temp folder may be shared by
/// every user, so each user gets a folder of their own there.
pub(crate) fn default_root() -> PathBuf {
    let temp = std::env::temp_dir();
    #[cfg(unix)]
    let root = temp.join(format!("zode-uploads-{}", current_uid()));
    #[cfg(not(unix))]
    let root = temp.join("zode-uploads");
    root
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid takes nothing, cannot fail and touches no memory of ours.
    unsafe { libc::getuid() }
}

/// Makes `root` if it is missing, readable only by this user, and refuses one
/// that is not that: in a shared temp folder another user can have put a link
/// or an open folder there first, to read or swap what is written, or to have
/// a sweep empty a folder of this user's elsewhere.
pub(crate) fn prepare_root(root: &Path) -> io::Result<()> {
    match private_dir_builder().create(root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let metadata = root.symlink_metadata()?;
        let private = metadata.file_type().is_dir()
            && metadata.uid() == current_uid()
            && metadata.permissions().mode() & 0o077 == 0;
        if !private {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not a folder only this user can open", root.display()),
            ));
        }
    }
    Ok(())
}

/// The upload folders directly under `root`: real folders, never links.
fn upload_folders(root: &Path) -> impl Iterator<Item = (PathBuf, std::fs::Metadata)> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = path.symlink_metadata().ok()?;
            metadata.file_type().is_dir().then_some((path, metadata))
        })
}

/// The plain files in `folder`, never through a link.
fn files_in(folder: &Path) -> impl Iterator<Item = std::fs::Metadata> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.path().symlink_metadata().ok())
        .filter(|metadata| metadata.file_type().is_file())
}

/// What the upload folders under `root` hold: the bytes of their files, not
/// counting the `live` folders, whose uploads are counted by what they
/// declared instead, and how many folders there are, all of them.
pub(crate) fn root_usage(root: &Path, live: &HashSet<PathBuf>) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut folders = 0usize;
    for (folder, _) in upload_folders(root) {
        folders += 1;
        if !live.contains(&folder) {
            bytes = files_in(&folder).fold(bytes, |total, file| total.saturating_add(file.len()));
        }
    }
    (bytes, folders)
}

/// Removes the upload folders under `root` last changed more than
/// [`STALE_AFTER`] before `now`, except the `live` ones still being written.
/// Call it only on a root [`prepare_root`] accepted. Best effort: what cannot
/// be read or removed is left for the next sweep.
pub(crate) fn remove_stale(root: &Path, live: &HashSet<PathBuf>, now: SystemTime) {
    for (folder, metadata) in upload_folders(root) {
        // A folder's date is set when it is made; writing its file does not
        // move it, so an upload that took long is judged by its file too.
        let newest = files_in(&folder)
            .chain(std::iter::once(metadata))
            .filter_map(|metadata| metadata.modified().ok())
            .max();
        let old = newest
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        if old && !live.contains(&folder) {
            // Does not follow links inside the folder either.
            std::fs::remove_dir_all(folder).ok();
        }
    }
}

/// Lets a sweep run no more than once a [`SWEEP_INTERVAL`]. Sweeps run on the
/// thread that asks, so never two at once.
#[derive(Default)]
pub(crate) struct SweepGate {
    last_started: Option<Instant>,
}

impl SweepGate {
    pub(crate) fn try_start(&mut self, now: Instant) -> bool {
        let too_soon = self
            .last_started
            .is_some_and(|last| now.saturating_duration_since(last) < SWEEP_INTERVAL);
        if !too_soon {
            self.last_started = Some(now);
        }
        !too_soon
    }
}

/// A new upload's folder and file, the file open for writing.
pub(crate) struct CreatedUpload {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub file: File,
}

/// Why the store cannot take an upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreRefusal {
    /// The uploads folder holds as much as it may.
    Full,
    /// The uploads folder cannot be used, or the file could not be made.
    Unavailable,
}

/// The uploads folder of this host and the sweeps of it.
pub(crate) struct UploadStore {
    root: PathBuf,
    sweep: SweepGate,
}

impl UploadStore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            sweep: SweepGate::default(),
        }
    }

    /// Makes the folder and file for an upload of `size` bytes named `name`.
    /// `live` are the folders of the uploads this host has not answered yet,
    /// and `reserved` what they declared.
    ///
    /// Old folders are swept first, at most once a minute, so that what has
    /// aged out never keeps an upload out. Only a root [`prepare_root`]
    /// accepted is swept: one that is a link or someone else's folder could
    /// lead the sweep to this user's own files elsewhere.
    pub(crate) fn open(
        &mut self,
        now: Instant,
        name: &str,
        size: u64,
        live: &HashSet<PathBuf>,
        reserved: u64,
    ) -> Result<CreatedUpload, StoreRefusal> {
        if let Err(error) = prepare_root(&self.root) {
            log::warn!("the uploads folder cannot be used: {error}");
            return Err(StoreRefusal::Unavailable);
        }
        if self.sweep.try_start(now) {
            remove_stale(&self.root, live, SystemTime::now());
        }
        let (bytes, folders) = root_usage(&self.root, live);
        let wanted = bytes.saturating_add(reserved).saturating_add(size);
        if folders >= MAX_UPLOAD_FOLDERS || wanted > MAX_ROOT_BYTES {
            return Err(StoreRefusal::Full);
        }
        create_upload(&self.root, name).map_err(|error| {
            log::warn!("could not make a place for an upload: {error}");
            StoreRefusal::Unavailable
        })
    }
}

/// Makes `<root>/<16 random hex>/<name>` in a root [`prepare_root`] accepted:
/// the folder made new and readable only by this user, the file likewise.
fn create_upload(root: &Path, name: &str) -> io::Result<CreatedUpload> {
    let random = random_nonce().map_err(io::Error::other)?;
    let folder: String = random[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = root.join(folder);
    private_dir_builder().create(&dir)?;
    let path = dir.join(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(file) => Ok(CreatedUpload { dir, path, file }),
        Err(error) => {
            std::fs::remove_dir_all(&dir).ok();
            Err(error)
        }
    }
}

fn private_dir_builder() -> DirBuilder {
    #[allow(unused_mut, reason = "only unix sets a mode")]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
}
