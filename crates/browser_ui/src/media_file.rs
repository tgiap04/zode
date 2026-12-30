//! PDF, audio and video files, which a browser tab of their own shows: the web
//! view reads and plays them, and nothing else in the editor can.

use crate::browser_settings::BrowserSettings;
use crate::page_view::{PageEvent, PageEvents};
use anyhow::{Context as _, Result, anyhow};
use futures::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, Task, WeakEntity,
    http_client::Url,
};
use i18n::{Message, mark, t, tr_message};
use project::{DownloadTooLarge, Project, ProjectEntryId, ProjectPath};
use settings::Settings as _;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;
use workspace::InIdeBrowser;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Pdf,
    Audio,
    Video,
}

/// The most of a remote file that is copied here to be shown.
pub(crate) const MAX_REMOTE_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// For one project. Each is held whole in memory until it is written, and all
/// share the connection the editor works over.
const MAX_COPIES_UNDER_WAY: usize = 3;

const ARRIVAL_CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// Half a minute of them, once the whole file has been sent.
const ARRIVAL_CHECKS: usize = 600;
/// How often a copy under way asks whether it can still arrive.
const CONNECTION_CHECK_INTERVAL: Duration = Duration::from_millis(250);

const COPY_PREFIX: &str = "zode-media-";
/// A copy goes with its tab, so one this old is what a crash left. Long, as
/// another Zode starting up cannot tell that from a tab still open.
const COPIES_KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(crate) fn media_kind(path: &Path) -> Option<MediaKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => Some(MediaKind::Pdf),
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "oga" | "flac" | "opus" => Some(MediaKind::Audio),
        "mp4" | "m4v" | "mov" | "webm" => Some(MediaKind::Video),
        _ => None,
    }
}

/// The file a `file://` address names, when it is one of the kinds above.
pub(crate) fn local_media(url: &str) -> Option<(PathBuf, MediaKind)> {
    let url = Url::parse(url).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let kind = media_kind(&path)?;
    Some((path, kind))
}

pub(crate) fn is_audio_or_video(url: &str) -> bool {
    matches!(
        local_media(url),
        Some((_, MediaKind::Audio | MediaKind::Video))
    )
}

pub(crate) fn file_url(path: &Path) -> Result<String> {
    let url = Url::from_file_path(path).map_err(|()| {
        anyhow!(tr_message!(
            "{path} cannot be written as a file address",
            path = format_args!("{:?}", path)
        ))
    })?;
    // The URL standard lets these stand in a path and Apple's addresses do not,
    // which would encode them and report another address than was given.
    Ok(String::from(url)
        .replace('[', "%5B")
        .replace(']', "%5D")
        .replace('^', "%5E")
        .replace('|', "%7C"))
}

pub(crate) fn check_remote_size(file_name: &str, size: u64) -> Result<()> {
    anyhow::ensure!(
        size <= MAX_REMOTE_FILE_BYTES,
        tr_message!(
            "{file_name} is {size} bytes; a remote file over 100 MiB is not copied here to be shown",
            file_name,
            size
        )
    );
    Ok(())
}

/// The other computer's name for the file is not used, as this one may not be
/// able to: only the kind is kept, by which a web view knows what it is.
pub(crate) fn copy_name(file_name: &str) -> String {
    match Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some(extension) => format!("copy.{}", extension.to_ascii_lowercase()),
        None => "copy".to_string(),
    }
}

/// Where the copies of remote files are kept, for `program` to read them.
pub(crate) fn copies_folder(program: Option<&Path>) -> PathBuf {
    let wanted = paths::temp_dir().join("remote-media");
    match program {
        Some(program) => headless_chromium::data_directory_for(program, &wanted),
        None => wanted,
    }
}

/// Where a test has remote files copied, so that none is in the user's cache.
#[cfg(test)]
pub(crate) struct CopiesFolderForTest(pub(crate) PathBuf);

#[cfg(test)]
impl Global for CopiesFolderForTest {}

/// Pages are drawn on Linux by a Chromium of the system, which may be a snap
/// that reads only its own part of the home folder.
fn folder_the_browser_reads(cx: &App) -> Task<PathBuf> {
    #[cfg(test)]
    if let Some(folder) = cx.try_global::<CopiesFolderForTest>() {
        return Task::ready(folder.0.clone());
    }
    if !cfg!(target_os = "linux") {
        return Task::ready(copies_folder(None));
    }
    let configured = BrowserSettings::get_global(cx).chromium_program();
    cx.background_spawn(async move {
        copies_folder(headless_chromium::find_browser(configured.as_deref()).as_deref())
    })
}

pub(crate) fn delete_old_copies() {
    let folder = copies_folder(None);
    let of_snaps = headless_chromium::data_directories_of_snaps(&folder);
    delete_old_copies_of(&folder, of_snaps, COPIES_KEPT_FOR);
}

/// The main folder is swept first, and what fails for one folder is logged, so
/// that it keeps no other from being swept.
pub(crate) fn delete_old_copies_of(
    folder: &Path,
    of_snaps: std::io::Result<Vec<PathBuf>>,
    kept_for: Duration,
) {
    let of_snaps = of_snaps
        .context("looking for the copies folders of snaps")
        .log_err()
        .unwrap_or_default();
    for folder in [folder]
        .into_iter()
        .chain(of_snaps.iter().map(PathBuf::as_path))
    {
        delete_old_copies_in(folder, kept_for)
            .with_context(|| format!("sweeping the copies in {}", folder.display()))
            .log_err();
    }
}

pub(crate) fn delete_old_copies_in(folder: &Path, kept_for: Duration) -> std::io::Result<()> {
    let copies = match std::fs::read_dir(folder) {
        Ok(copies) => copies,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for copy in copies {
        let copy = copy?;
        if !copy.file_name().to_string_lossy().starts_with(COPY_PREFIX) {
            continue;
        }
        let deleted = copy.metadata().and_then(|metadata| {
            let age = metadata.modified()?.elapsed();
            if age.is_ok_and(|age| age > kept_for) {
                std::fs::remove_dir_all(copy.path())?;
            }
            Ok(())
        });
        // Another Zode may be deleting them too.
        deleted
            .with_context(|| format!("deleting {}", copy.path().display()))
            .log_err();
    }
    Ok(())
}

/// What a tab says when its web view cannot show its file.
pub(crate) const CANNOT_SHOW_FILE: &str =
    mark("This system's browser cannot show this kind of file.");

/// The file a page was `asked` to load, while it has not `shown` it.
fn file_to_show<'a>(asked: Option<&'a Path>, shown: Option<&Path>) -> Option<&'a Path> {
    asked.filter(|asked| shown != Some(*asked))
}

/// Whether the download of `source` may go ahead. A web view saves what it
/// cannot show, so a download of the file the page was `asked` to load is it
/// giving up, unless it has `shown` that file: a PDF viewer's own button saves
/// it when asked to. Where the tab says it is plays no part, as a web view may
/// report a blank page before it asks.
pub(crate) fn may_download(asked: Option<&Path>, shown: Option<&Path>, source: &str) -> bool {
    file_to_show(asked, shown)
        .is_none_or(|asked| local_media(source).is_none_or(|(source, _)| source != asked))
}

/// The same, for a browser that says only what it would call the saved file.
pub(crate) fn may_download_named(asked: Option<&Path>, shown: Option<&Path>, name: &str) -> bool {
    file_to_show(asked, shown)
        .is_none_or(|asked| asked.file_name().is_none_or(|file_name| file_name != name))
}

/// Whether the page of a tab at `tab_address` may go to `target`. A tab at a
/// PDF, audio or video file would go on naming it while another local file was
/// shown, so its page is taken to none: not by a file dropped on it, nor by a
/// link. `tab_file` is the file the tab was opened for, which going back leads
/// to.
pub(crate) fn may_navigate(tab_address: &str, tab_file: Option<&str>, target: &str) -> bool {
    if local_media(tab_address).is_none() {
        return true;
    }
    let Ok(target) = Url::parse(target) else {
        return true;
    };
    if target.scheme() != "file" {
        return true;
    }
    let Ok(target) = target.to_file_path() else {
        return false;
    };
    [Some(tab_address), tab_file]
        .into_iter()
        .flatten()
        .any(|own| local_media(own).is_some_and(|(own, _)| own == target))
}

/// What the web view of one page asks about local files.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) struct PageFiles {
    events: PageEvents,
    /// The last PDF, audio or video file the page showed.
    shown: RefCell<Option<PathBuf>>,
    /// Downloads refused, whose end a web view may still report.
    refused: RefCell<HashSet<String>>,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
impl PageFiles {
    pub(crate) fn new(events: PageEvents) -> Self {
        Self {
            events,
            shown: RefCell::default(),
            refused: RefCell::default(),
        }
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn may_navigate(&self, target: &str) -> bool {
        let allowed = may_navigate(&self.events.tab_address(), self.events.tab_file(), target);
        if !allowed {
            log::warn!("kept the page of a file's tab from going to another file: {target}");
            let name = Url::parse(target)
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
                .unwrap_or_else(|| t("The other file").to_string());
            self.events.send(PageEvent::FileNotOpened(name));
        }
        allowed
    }

    pub(crate) fn page_shows(&self, address: &str) {
        // An error page is reported under the address that failed, and no
        // engine says which it is: that of a file comes of not reading it.
        if let Some((path, _)) = local_media(address)
            && std::fs::File::open(&path).is_ok()
        {
            self.shown.replace(Some(path));
        }
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn may_download(&self, source: &str) -> bool {
        let asked = self.events.asked_file();
        let allowed = may_download(asked.as_deref(), self.shown.borrow().as_deref(), source);
        if allowed {
            self.refused.borrow_mut().remove(source);
        } else {
            self.refused.borrow_mut().insert(source.to_string());
            self.tell_not_shown(asked);
        }
        allowed
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn may_download_named(&self, name: &str) -> bool {
        let asked = self.events.asked_file();
        let allowed = may_download_named(asked.as_deref(), self.shown.borrow().as_deref(), name);
        if !allowed {
            self.tell_not_shown(asked);
        }
        allowed
    }

    fn tell_not_shown(&self, file: Option<PathBuf>) {
        if let Some(file) = file {
            self.events.send(PageEvent::FileNotShown(file));
        }
    }

    /// Whether what ends is a download that was refused.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(crate) fn ends_refused_download(&self, source: &str) -> bool {
        self.refused.borrow_mut().remove(source)
    }
}

/// A PDF, audio or video file of a project, as a browser tab shows it.
pub struct MediaFile {
    project: WeakEntity<Project>,
    project_path: ProjectPath,
    /// Where the file is on the computer that has it.
    source_path: PathBuf,
    file_name: String,
    /// What the web view loads: the file itself, or the copy of a remote one.
    url: String,
    /// The folder of that copy, which goes when this does.
    temporary_copy: Option<tempfile::TempDir>,
    /// Still so once the copy is deleted, as quitting does before the tabs are
    /// saved for the last time.
    is_copy: bool,
}

impl MediaFile {
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn file_name(&self) -> &str {
        &self.file_name
    }

    pub(crate) fn source_path(&self) -> &Path {
        &self.source_path
    }

    pub(crate) fn is_temporary_copy(&self) -> bool {
        self.is_copy
    }

    /// Whether `url` names what this shows. A web view may encode an address in
    /// its own way, so the paths are compared.
    pub(crate) fn is_at(&self, url: &str) -> bool {
        url == self.url
            || local_media(url)
                .is_some_and(|(path, _)| local_media(&self.url).is_some_and(|(own, _)| own == path))
    }

    pub(crate) fn new(
        opened: Opened,
        url: String,
        temporary_copy: Option<tempfile::TempDir>,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_copy = temporary_copy.is_some();
        if is_copy {
            cx.on_release(|this, cx| this.delete_copy(cx).detach())
                .detach();
            // Quitting drops nothing, so the copy is deleted here too.
            cx.on_app_quit(|this, cx| this.delete_copy(cx)).detach();
        }
        Self {
            project: opened.project,
            project_path: opened.project_path,
            source_path: opened.source_path,
            file_name: opened.file_name,
            url,
            temporary_copy,
            is_copy,
        }
    }

    pub(crate) fn delete_copy(&mut self, cx: &mut App) -> Task<()> {
        match self.temporary_copy.take() {
            Some(folder) => delete_folder(folder, cx),
            None => Task::ready(()),
        }
    }
}

/// Dropping the folder would delete it too, but where it is dropped, and
/// without a word when that fails.
fn delete_folder(folder: tempfile::TempDir, cx: &App) -> Task<()> {
    cx.background_spawn(async move {
        folder
            .close()
            .context("deleting the copy of a remote file")
            .log_err();
    })
}

/// The file that was asked for.
pub(crate) struct Opened {
    pub(crate) project: WeakEntity<Project>,
    pub(crate) project_path: ProjectPath,
    pub(crate) source_path: PathBuf,
    pub(crate) file_name: String,
}

impl project::ProjectItem for MediaFile {
    fn try_open(
        project: &Entity<Project>,
        path: &ProjectPath,
        cx: &mut App,
    ) -> Option<Task<Result<Entity<Self>>>> {
        if !cx
            .try_global::<InIdeBrowser>()
            .is_some_and(|browser| browser.available)
        {
            return None;
        }
        let worktree = project.read(cx).worktree_for_id(path.worktree_id, cx)?;
        let worktree = worktree.read(cx);
        // A folder opened as one file has an empty path within itself.
        let file_name = match path.path.file_name() {
            Some(name) => name.to_string(),
            None => worktree.abs_path().file_name()?.to_str()?.to_string(),
        };
        media_kind(Path::new(&file_name))?;
        let entry = worktree.entry_for_path(&path.path);
        if entry.is_some_and(|entry| !entry.is_file() || entry.is_fifo) {
            return None;
        }
        let size = entry.map(|entry| entry.size);
        let is_local = worktree.is_local();
        let opened = Opened {
            project: project.downgrade(),
            project_path: path.clone(),
            source_path: worktree.absolutize(&path.path),
            file_name,
        };
        if is_local {
            let fs = project.read(cx).fs().clone();
            Some(open_local(opened, size.is_some(), fs, cx))
        } else if project.read(cx).is_via_remote_server() {
            Some(open_remote(opened, size, cx))
        } else {
            None
        }
    }

    fn entry_id(&self, cx: &App) -> Option<ProjectEntryId> {
        let project = self.project.upgrade()?;
        let entry = project.read(cx).entry_for_path(&self.project_path, cx)?;
        Some(entry.id)
    }

    fn project_path(&self, _cx: &App) -> Option<ProjectPath> {
        Some(self.project_path.clone())
    }

    fn is_dirty(&self) -> bool {
        false
    }
}

/// `scanned` is whether the worktree has the file. One in an ignored folder
/// that was never expanded it has not, so the disk is asked.
fn open_local(
    opened: Opened,
    scanned: bool,
    fs: Arc<dyn fs::Fs>,
    cx: &mut App,
) -> Task<Result<Entity<MediaFile>>> {
    cx.spawn(async move |cx| {
        if !scanned {
            let metadata = fs.metadata(&opened.source_path).await?;
            anyhow::ensure!(
                metadata.is_some_and(|metadata| !metadata.is_dir && !metadata.is_fifo),
                tr_message!("there is no file at {source_path}", source_path = opened.source_path.display()));
        }
        // A web view downloads a link to a file rather than show it, and goes
        // by the name of the file it reaches to tell what it can show.
        let target = fs.canonicalize(&opened.source_path).await?;
        anyhow::ensure!(
            media_kind(&target).is_some(),
            tr_message!("{source_path} is a link to {target}, which is not named as a PDF, audio or video file", source_path = opened.source_path.display(), target = target.display()));
        let url = file_url(&target)?;
        Ok(cx.new(|cx| MediaFile::new(opened, url, None, cx)))
    })
}

pub(crate) type Arriving = Shared<Task<Result<Entity<MediaFile>, Arc<anyhow::Error>>>>;

/// The remote files on their way here or shown, so that one asked for again is
/// not copied again: `Project` keeps one download of a file at a time.
#[derive(Default)]
pub(crate) struct RemoteCopies(pub(crate) HashMap<(EntityId, ProjectPath), RemoteCopy>);

impl Global for RemoteCopies {}

pub(crate) enum RemoteCopy {
    Arriving(Arriving),
    Arrived(WeakEntity<MediaFile>),
}

pub(crate) fn open_remote(
    opened: Opened,
    size: Option<u64>,
    cx: &mut App,
) -> Task<Result<Entity<MediaFile>>> {
    let key = (opened.project.entity_id(), opened.project_path.clone());
    let shown = match cx.default_global::<RemoteCopies>().0.get(&key) {
        Some(RemoteCopy::Arrived(file)) => file.upgrade(),
        _ => None,
    };
    if let Some(file) = shown {
        return Task::ready(Ok(file));
    }
    // Before a copy under way is joined: over a lost connection nothing is ever
    // answered.
    let is_disconnected = opened
        .project
        .upgrade()
        .is_some_and(|project| project.read(cx).is_disconnected(cx));
    if is_disconnected {
        return Task::ready(Err(anyhow!(tr_message!(
            "the connection to the remote computer is lost, so {file_name} cannot be copied here \
             to be shown",
            file_name = opened.file_name
        ))));
    }
    if let Some(RemoteCopy::Arriving(arriving)) = cx.default_global::<RemoteCopies>().0.get(&key) {
        return wait_for(arriving.clone(), cx);
    }
    let Some(size) = size else {
        return Task::ready(Err(anyhow!(tr_message!(
            "the size of {file_name} is not known, so it cannot be copied here to be shown. Expand its \
             folder in the project panel and open it again; a file not listed there, as one \
             the file_scan_exclusions setting leaves out, cannot be shown from a remote project",
            file_name = opened.file_name
        ))));
    };
    if let Err(error) = check_remote_size(&opened.file_name, size) {
        return Task::ready(Err(error));
    }
    // Per project: one whose computer answers nothing holds up no other.
    let under_way = cx
        .default_global::<RemoteCopies>()
        .0
        .iter()
        .filter(|((project, _), copy)| *project == key.0 && matches!(copy, RemoteCopy::Arriving(_)))
        .count();
    if under_way >= MAX_COPIES_UNDER_WAY {
        return Task::ready(Err(anyhow!(tr_message!(
            "{file_name} is not copied yet: {under_way} files are still being copied from the remote \
             computer; open it again when one of them has arrived",
            file_name = opened.file_name,
            under_way
        ))));
    }
    let arriving = copy_remote_file(opened, size, key.clone(), cx).shared();
    cx.default_global::<RemoteCopies>()
        .0
        .insert(key, RemoteCopy::Arriving(arriving.clone()));
    wait_for(arriving, cx)
}

fn wait_for(arriving: Arriving, cx: &App) -> Task<Result<Entity<MediaFile>>> {
    cx.spawn(async move |_| arriving.await.map_err(|error| anyhow!(Message::of(&error))))
}

fn copy_remote_file(
    opened: Opened,
    size: u64,
    key: (EntityId, ProjectPath),
    cx: &mut App,
) -> Task<Result<Entity<MediaFile>, Arc<anyhow::Error>>> {
    let parent = folder_the_browser_reads(cx);
    cx.spawn(async move |cx| {
        let copied = copy_from_project(&opened, size, parent.await, cx).await;
        let file =
            copied.map(|(folder, url)| cx.new(|cx| MediaFile::new(opened, url, Some(folder), cx)));
        cx.update(|cx| {
            let copies = &mut cx.default_global::<RemoteCopies>().0;
            match &file {
                Ok(file) => copies.insert(key, RemoteCopy::Arrived(file.downgrade())),
                Err(_) => copies.remove(&key),
            };
            copies.retain(|_, copy| match copy {
                RemoteCopy::Arriving(_) => true,
                RemoteCopy::Arrived(file) => file.upgrade().is_some(),
            });
        });
        file.map_err(Arc::new)
    })
}

/// The folder of the new copy, and the address of the file in it.
async fn copy_from_project(
    opened: &Opened,
    size: u64,
    parent: PathBuf,
    cx: &mut AsyncApp,
) -> Result<(tempfile::TempDir, String)> {
    // A project closed since has nothing to copy from, and needs no folder.
    anyhow::ensure!(
        opened.project.upgrade().is_some(),
        tr_message!(
            "the project of {file_name} was closed",
            file_name = opened.file_name
        )
    );
    let ProjectPath { worktree_id, path } = opened.project_path.clone();
    let (folder, file) = copy_to_temporary_folder(
        parent,
        &opened.file_name,
        size,
        // Weakly, so that closing the project does not wait for the copy.
        |destination, cx| {
            opened
                .project
                .update(cx, |project, cx| {
                    project.download_file_up_to(
                        worktree_id,
                        path,
                        destination,
                        MAX_REMOTE_FILE_BYTES,
                        cx,
                    )
                })
                .unwrap_or_else(|error| Task::ready(Err(error)))
        },
        copy_cut_off(opened.project.clone(), opened.file_name.clone(), cx.clone()),
        cx,
    )
    .await?;
    match file_url(&file) {
        Ok(url) => Ok((folder, url)),
        Err(error) => {
            cx.update(|cx| delete_folder(folder, cx)).await;
            Err(error)
        }
    }
}

/// Resolves once a copy from `project` can no longer arrive, with why. Nothing
/// answers a request over a lost connection, and the request keeps that
/// connection after its project has gone, so neither ends it.
async fn copy_cut_off(
    project: WeakEntity<Project>,
    file_name: String,
    cx: AsyncApp,
) -> anyhow::Error {
    loop {
        cx.background_executor()
            .timer(CONNECTION_CHECK_INTERVAL)
            .await;
        match project.read_with(&cx, |project, cx| project.is_disconnected(cx)) {
            Ok(false) => {}
            Ok(true) => {
                return anyhow!(tr_message!(
                    "the connection to the remote computer was lost while {file_name} \
                     was being copied",
                    file_name
                ));
            }
            Err(_) => {
                return anyhow!(tr_message!(
                    "the project of {file_name} was closed",
                    file_name
                ));
            }
        }
    }
}

/// Has `download` write the file into a new folder in `parent` that only this
/// user can read, and waits until all of it is there, or until `cut_off` says
/// it cannot be.
pub(crate) async fn copy_to_temporary_folder(
    parent: PathBuf,
    file_name: &str,
    size: u64,
    download: impl FnOnce(PathBuf, &mut AsyncApp) -> Task<Result<()>>,
    cut_off: impl Future<Output = anyhow::Error>,
    cx: &mut AsyncApp,
) -> Result<(tempfile::TempDir, PathBuf)> {
    let folder = cx
        .background_spawn(async move {
            std::fs::create_dir_all(&parent)?;
            let mut builder = tempfile::Builder::new();
            builder.prefix(COPY_PREFIX);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            builder.tempdir_in(parent)
        })
        .await
        .context(mark("making a folder for the copy of a remote file"))?;
    // Quitting drops nothing, so it deletes a copy that is still on its way.
    let _deleted_on_quit = cx.update(|cx| {
        let unfinished = folder.path().to_path_buf();
        cx.on_app_quit(move |cx| {
            let unfinished = unfinished.clone();
            cx.background_spawn(async move {
                std::fs::remove_dir_all(&unfinished)
                    .with_context(|| {
                        tr_message!("deleting {unfinished}", unfinished = unfinished.display())
                    })
                    .log_err();
            })
        })
    });
    let destination = folder.path().join(copy_name(file_name));
    let copied = {
        let copying = wait_for_copy(&destination, file_name, size, download, cx).fuse();
        let cut_off = cut_off.fuse();
        futures::pin_mut!(copying, cut_off);
        futures::select_biased! {
            copied = copying => copied,
            error = cut_off => Err(error),
        }
    };
    match copied {
        Ok(()) => Ok((folder, destination)),
        Err(error) => {
            cx.update(|cx| delete_folder(folder, cx)).await;
            Err(error)
        }
    }
}

async fn wait_for_copy(
    destination: &Path,
    file_name: &str,
    size: u64,
    download: impl FnOnce(PathBuf, &mut AsyncApp) -> Task<Result<()>>,
    cx: &mut AsyncApp,
) -> Result<()> {
    download(destination.to_path_buf(), cx)
        .await
        .map_err(|error| {
            // It grew past the cap since it was scanned.
            match error
                .downcast_ref::<DownloadTooLarge>()
                .map(|too_large| check_remote_size(file_name, too_large.size))
            {
                Some(Err(over_the_cap)) => over_the_cap,
                _ => error.context(tr_message!(
                    "copying {file_name} from the remote computer",
                    file_name
                )),
            }
        })?;
    // The request is answered once the file has been sent, which is before it
    // has been written.
    for _ in 0..ARRIVAL_CHECKS {
        let written = destination.to_path_buf();
        let length = cx
            .background_spawn(async move { std::fs::metadata(written).map(|file| file.len()) })
            .await;
        if length.is_ok_and(|length| length == size) {
            return Ok(());
        }
        cx.background_executor().timer(ARRIVAL_CHECK_INTERVAL).await;
    }
    // A failed write is only logged, by the project.
    anyhow::bail!(tr_message!(
        "the copy of {file_name} did not arrive whole: it could not be written on this computer \
         (the log says why), or the file is still changing",
        file_name
    ))
}
