//! Keeps a worktree's copy on the other machine the same as what is saved here.
//!
//! Only this side changes the copy, so there is nothing to merge: the other
//! side is overwritten. What it holds is learned once from its manifest, and
//! from then on remembered here by size and modification time, so a sync reads
//! only files that changed. A sync checks every tracked file rather than
//! waiting for the file watcher, which is what lets
//! [`MirrorSync::ensure_synced`] promise that a file saved in the editor just
//! before a build is in the copy the build sees, and that one deleted since is
//! gone from it. A file another program creates is tracked once the file
//! watcher has reported it.

use i18n::{Message, error_text, mark, tr_message, translate};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use fs::{Fs, MTime, Metadata};
use futures::{StreamExt as _, stream::FuturesUnordered};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Subscription, Task, WeakEntity};
use project::Worktree;
use rpc::AnyProtoClient;
use sha2::{Digest as _, Sha256};
use util::rel_path::RelPath;

/// A batch stays well inside a single message, and a few are in flight so the
/// link stays busy while the other side writes.
const MAX_BATCH_BYTES: u64 = 1024 * 1024;
const MAX_BATCH_FILES: usize = 256;
const BATCHES_IN_FLIGHT: usize = 4;
const DELETES_PER_REQUEST: usize = 1_000;
/// How many refusals an error spells out; the rest are only counted.
const MAX_NAMED_REFUSALS: usize = 5;
/// Larger files are left out of the copy rather than held in memory whole, and
/// stay far enough under the largest message that a batch holding one is sent.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Saving several files in a row starts one sync, not one per file.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    Idle,
    Syncing { sent: usize, to_send: usize },
    Failed(Message),
}

/// A file the last sync could not put in the copy, and why. The rest of the
/// sync went ahead without it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedFile {
    pub path: PathBuf,
    pub reason: String,
}

/// What this side saw of a file when it last looked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    mtime: MTime,
    len: u64,
    mode: Option<u32>,
}

#[derive(Clone, Debug)]
struct Known {
    sha256: Vec<u8>,
    /// Unknown for what only the other side's manifest told us about.
    stamp: Option<Stamp>,
}

struct Tracked {
    path: Arc<RelPath>,
    abs_path: PathBuf,
}

/// A tracked file that differs from what was last seen, not yet read.
struct Candidate {
    path: Arc<RelPath>,
    abs_path: PathBuf,
    stamp: Stamp,
}

struct Changed {
    path: Arc<RelPath>,
    stamp: Stamp,
    sha256: Vec<u8>,
    /// `None` when the copy already has the file as it is.
    content: Option<Vec<u8>>,
}

#[derive(Default)]
struct Scan {
    candidates: Vec<Candidate>,
    /// Tracked, but no longer a file that can go in the copy: gone from disk,
    /// or left out now, so what the copy holds of it is out of date.
    to_remove: Vec<Arc<RelPath>>,
    skipped: Vec<SkippedFile>,
}

#[derive(Default)]
struct Loaded {
    changed: Vec<Changed>,
    to_remove: Vec<Arc<RelPath>>,
    skipped: Vec<SkippedFile>,
}

/// Requests the other side answered with an error, kept so that one of them
/// does not stop the rest of the sync: the sync runs to its end and then
/// fails, naming what was refused.
#[derive(Default)]
struct Refusals {
    total: usize,
    named: Vec<Message>,
}

impl Refusals {
    /// Notes an error the other side answered with. Any other error, such as a
    /// lost connection, is handed back: nothing after it would go through.
    fn take(&mut self, what: &'static str, error: anyhow::Error) -> Result<()> {
        if error.downcast_ref::<proto::RpcError>().is_none() {
            return Err(error.context(what));
        }
        self.total += 1;
        if self.named.len() < MAX_NAMED_REFUSALS {
            self.named.push(Message::new(
                format!("{what}: {error:#}"),
                format!("{}: {}", translate(what), error_text(&error)),
            ));
        }
        Ok(())
    }

    fn into_result(self) -> Result<()> {
        if self.total == 0 {
            return Ok(());
        }
        let mut lines = vec![tr_message!(
            "the other machine refused {count} of the requests that keep its copy up to date:",
            count = self.total
        )];
        let unnamed = self.total - self.named.len();
        lines.extend(self.named);
        if unnamed > 0 {
            lines.push(tr_message!("and {count} more", count = unnamed));
        }
        Err(anyhow::anyhow!(Message::separated(lines, "\n  ")))
    }
}

pub struct MirrorSync {
    mirror_id: String,
    local_worktree: Entity<Worktree>,
    fs: Arc<dyn Fs>,
    client: AnyProtoClient,
    /// Replaced, never copied, by a pass: a pass that changes nothing costs
    /// nothing, and one that does copies the table only if something else
    /// still holds the old one.
    known: Option<Arc<HashMap<Arc<RelPath>, Known>>>,
    one_at_a_time: Arc<futures::lock::Mutex<()>>,
    status: SyncStatus,
    skipped: Vec<SkippedFile>,
    /// Set by every change the file watcher reports to a file the copy holds or
    /// would hold; a pass started by the watcher clears it before it looks, so
    /// a change made while the pass runs earns one more.
    dirty: bool,
    watch_pass_running: bool,
    _watch: Subscription,
}

impl MirrorSync {
    pub fn new(
        mirror_id: String,
        local_worktree: Entity<Worktree>,
        fs: Arc<dyn Fs>,
        client: AnyProtoClient,
        cx: &mut Context<Self>,
    ) -> Self {
        let watch = cx.subscribe(&local_worktree, |this, _, event, cx| {
            if let worktree::Event::UpdatedEntries(changes) = event
                && this.matters_to_the_copy(changes, cx)
            {
                this.worktree_changed(cx);
            }
        });
        Self {
            mirror_id,
            local_worktree,
            fs,
            client,
            known: None,
            one_at_a_time: Arc::default(),
            status: SyncStatus::Idle,
            skipped: Vec::new(),
            dirty: false,
            watch_pass_running: false,
            _watch: watch,
        }
    }

    pub fn status(&self) -> &SyncStatus {
        &self.status
    }

    /// The files the last sync left out, such as ones that could not be read.
    pub fn skipped_files(&self) -> &[SkippedFile] {
        &self.skipped
    }

    #[cfg(test)]
    pub(crate) fn turn(&self) -> Arc<futures::lock::Mutex<()>> {
        self.one_at_a_time.clone()
    }

    /// Completes once every file saved before the call is in the copy.
    pub fn ensure_synced(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let one_at_a_time = self.one_at_a_time.clone();
        cx.spawn(async move |this, cx| {
            let _turn = one_at_a_time.lock().await;
            let result = sync(this.clone(), cx).await;
            this.update(cx, |this, cx| {
                this.status = match &result {
                    Ok(()) => SyncStatus::Idle,
                    Err(error) => SyncStatus::Failed(Message::of(&error)),
                };
                cx.notify();
            })
            .ok();
            result
        })
    }

    /// Whether a change the watcher reports touches a file in the copy or one
    /// that belongs in it. A build writing into `target/` reports thousands of
    /// changes, none of which is worth looking at every tracked file for.
    fn matters_to_the_copy(&self, changes: &worktree::UpdatedEntriesSet, cx: &App) -> bool {
        let worktree = self.local_worktree.read(cx);
        changes
            .iter()
            .any(|(path, _, _)| match worktree.entry_for_path(path) {
                Some(entry) if belongs_in_copy(entry) => true,
                // Gone, ignored or private now, or something else: that
                // matters only when the copy still holds an older file there.
                _ => self
                    .known
                    .as_ref()
                    .is_none_or(|known| known.contains_key(path)),
            })
    }

    /// Syncs soon after the watcher reports a change. Changes never cancel a
    /// sync that is running: they only ask for another pass once it is done.
    fn worktree_changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        if self.watch_pass_running {
            return;
        }
        self.watch_pass_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_DEBOUNCE).await;
                let Ok(sync) = this.update(cx, |this, cx| {
                    this.dirty = false;
                    this.ensure_synced(cx)
                }) else {
                    return;
                };
                if let Err(error) = sync.await {
                    log::warn!("syncing a worktree copy failed: {error:#}");
                }
                let Ok(again) = this.update(cx, |this, _| {
                    this.watch_pass_running = this.dirty;
                    this.dirty
                }) else {
                    return;
                };
                if !again {
                    return;
                }
            }
        })
        .detach();
    }

    fn set_status(&mut self, status: SyncStatus, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }
}

async fn sync(this: WeakEntity<MirrorSync>, cx: &mut AsyncApp) -> Result<()> {
    let (mirror_id, client, fs) = this.read_with(cx, |this, _| {
        (this.mirror_id.clone(), this.client.clone(), this.fs.clone())
    })?;
    if this.read_with(cx, |this, _| this.known.is_none())? {
        let manifest = client
            .request(proto::GetMirrorManifest {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: mirror_id.clone(),
            })
            .await
            .context(mark("reading what the copy holds"))?;
        let known = manifest
            .entries
            .into_iter()
            .filter_map(|entry| {
                let path = RelPath::unix(&entry.path).ok()?.into_arc();
                Some((
                    path,
                    Known {
                        sha256: entry.sha256,
                        stamp: None,
                    },
                ))
            })
            .collect();
        this.update(cx, |this, _| this.known = Some(Arc::new(known)))?;
    }

    // A worktree still being scanned would look like most of it was deleted.
    let scan_complete = this.read_with(cx, |this, cx| {
        this.local_worktree
            .read(cx)
            .as_local()
            .map(|worktree| worktree.scan_complete())
    })?;
    if let Some(scan_complete) = scan_complete {
        scan_complete.await;
    }

    // Held only until the scan is done, so that what the pass then records
    // does not have to copy the table.
    let (scan, mut deleted) = {
        let (tracked, known) = this.read_with(cx, |this, cx| {
            (
                tracked_files(&this.local_worktree.read(cx).snapshot()),
                this.known.clone().unwrap_or_default(),
            )
        })?;
        let tracked_paths = tracked
            .iter()
            .map(|file| file.path.clone())
            .collect::<HashSet<_>>();
        let deleted = known
            .keys()
            .filter(|path| !tracked_paths.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        let scan = cx
            .background_spawn({
                let fs = fs.clone();
                async move { scan_files(fs.as_ref(), tracked, &known, MAX_FILE_BYTES).await }
            })
            .await;
        (scan, deleted)
    };
    deleted.extend(scan.to_remove);
    let mut skipped = scan.skipped;
    let mut refusals = Refusals::default();

    this.update(cx, |this, cx| {
        this.set_status(
            SyncStatus::Syncing {
                sent: 0,
                to_send: scan.candidates.len(),
            },
            cx,
        );
    })?;

    // Deletions go first: a file renamed only in case, or replaced by a
    // directory of the same name, cannot be written while the old one is there.
    delete_files(&this, &client, &mirror_id, deleted, &mut refusals, cx).await?;
    let copied = copy_files(
        &this,
        &client,
        &fs,
        &mirror_id,
        scan.candidates,
        &mut refusals,
        cx,
    )
    .await?;
    skipped.extend(copied.skipped);
    // Gone between the scan and the read: the same as deleted before it.
    delete_files(
        &this,
        &client,
        &mirror_id,
        copied.to_remove,
        &mut refusals,
        cx,
    )
    .await?;
    this.update(cx, |this, cx| {
        this.skipped = skipped;
        cx.notify();
    })?;
    refusals.into_result()
}

/// Whether a worktree entry belongs in its copy: a file git does not ignore,
/// nothing the person marked private, and no links, since a link can point
/// outside the worktree.
fn belongs_in_copy(entry: &worktree::Entry) -> bool {
    entry.is_file()
        && (!entry.is_ignored || entry.is_always_included)
        && !entry.is_external
        && !entry.is_private
        && entry.canonical_path.is_none()
}

fn tracked_files(snapshot: &worktree::Snapshot) -> Vec<Tracked> {
    snapshot
        .files(false, 0)
        .filter(|entry| belongs_in_copy(entry))
        .map(|entry| Tracked {
            path: entry.path.clone(),
            abs_path: snapshot.absolutize(&entry.path),
        })
        .collect()
}

/// The permission bits the copy's file should get. Only the executable bit is
/// carried: it is what a build or script needs, and it is all `Fs` reports.
/// A Windows machine has no such bit to carry.
fn file_mode(metadata: &Metadata) -> Option<u32> {
    (cfg!(unix) && metadata.is_executable).then_some(0o755)
}

fn skip(path: &std::path::Path, reason: impl std::fmt::Display) -> SkippedFile {
    log::warn!("{} is left out of the copy: {reason}", path.display());
    SkippedFile {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

/// Looks at every tracked file's metadata, cheap next to reading it, and says
/// which differ from what was last seen. One that cannot be looked at is left
/// out, not a reason to give up on the rest.
async fn scan_files(
    fs: &dyn Fs,
    tracked: Vec<Tracked>,
    known: &HashMap<Arc<RelPath>, Known>,
    max_file_bytes: u64,
) -> Scan {
    let mut scan = Scan::default();
    for file in tracked {
        // What the other machine refuses to write, so it is not sent: one such
        // file would otherwise fail every sync.
        if !util::paths::is_portable_relative_path(file.path.as_unix_str()) {
            scan.skipped.push(skip(
                &file.abs_path,
                "its name is one Windows cannot keep, and a copy is the same on every machine",
            ));
            continue;
        }
        let metadata = match fs.metadata(&file.abs_path).await {
            Ok(Some(metadata)) if metadata.is_regular_file => metadata,
            Ok(_) => {
                scan.to_remove.push(file.path);
                continue;
            }
            Err(error) => {
                scan.leave_out(&file, known, format!("{error:#}"));
                continue;
            }
        };
        if metadata.len > max_file_bytes {
            scan.leave_out(
                &file,
                known,
                format!("it is larger than {} MiB", max_file_bytes / 1024 / 1024),
            );
            continue;
        }
        let stamp = Stamp {
            mtime: metadata.mtime,
            len: metadata.len,
            mode: file_mode(&metadata),
        };
        if known
            .get(&file.path)
            .is_some_and(|previous| previous.stamp == Some(stamp))
        {
            continue;
        }
        scan.candidates.push(Candidate {
            path: file.path,
            abs_path: file.abs_path,
            stamp,
        });
    }
    scan
}

impl Scan {
    /// Leaves a file out of the copy. One the copy already holds goes too: its
    /// old content would otherwise be what a build there still reads.
    fn leave_out(
        &mut self,
        file: &Tracked,
        known: &HashMap<Arc<RelPath>, Known>,
        reason: impl std::fmt::Display,
    ) {
        self.skipped.push(skip(&file.abs_path, reason));
        if known.contains_key(&file.path) {
            self.to_remove.push(file.path.clone());
        }
    }
}

/// Groups files so that a group's contents stay under the batch size, going by
/// what the scan saw rather than by reading them first. A file larger than a
/// batch goes in a group of its own.
fn plan_batches(candidates: Vec<Candidate>) -> Vec<Vec<Candidate>> {
    let mut batches = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0;
    for candidate in candidates {
        let bytes = candidate.stamp.len;
        if !current.is_empty()
            && (current_bytes + bytes > MAX_BATCH_BYTES || current.len() == MAX_BATCH_FILES)
        {
            batches.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes += bytes;
        current.push(candidate);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Reads one batch and works out what the copy is missing of it.
async fn load_batch(
    fs: &dyn Fs,
    batch: Vec<Candidate>,
    known: &HashMap<Arc<RelPath>, Known>,
) -> Loaded {
    let mut loaded = Loaded::default();
    for candidate in batch {
        let content = match fs.load_bytes(&candidate.abs_path).await {
            Ok(content) => content,
            Err(error) => {
                if matches!(fs.metadata(&candidate.abs_path).await, Ok(None)) {
                    loaded.to_remove.push(candidate.path);
                } else {
                    loaded
                        .skipped
                        .push(skip(&candidate.abs_path, format!("{error:#}")));
                    if known.contains_key(&candidate.path) {
                        loaded.to_remove.push(candidate.path);
                    }
                }
                continue;
            }
        };
        let sha256 = Sha256::digest(&content).to_vec();
        let previous = known.get(&candidate.path);
        let same_content = previous.is_some_and(|previous| previous.sha256 == sha256);
        // A mode is only known for files this side has seen before; the
        // manifest says nothing about it, and resending all of them on every
        // reconnect would defeat remembering what the copy holds.
        let mode_changed = previous
            .and_then(|previous| previous.stamp)
            .is_some_and(|previous| previous.mode != candidate.stamp.mode);
        loaded.changed.push(Changed {
            path: candidate.path,
            stamp: candidate.stamp,
            sha256,
            content: (!same_content || mode_changed).then_some(content),
        });
    }
    loaded
}

fn remember(known: &mut HashMap<Arc<RelPath>, Known>, files: impl IntoIterator<Item = Changed>) {
    for file in files {
        known.insert(
            file.path,
            Known {
                sha256: file.sha256,
                stamp: Some(file.stamp),
            },
        );
    }
}

#[derive(Default)]
struct Copied {
    to_remove: Vec<Arc<RelPath>>,
    skipped: Vec<SkippedFile>,
}

/// Reads the candidates a batch at a time and sends each batch as it is read,
/// so that the files held in memory are a few batches' worth, not the whole
/// worktree's. A batch the other side refuses is noted and the rest still go.
async fn copy_files(
    this: &WeakEntity<MirrorSync>,
    client: &AnyProtoClient,
    fs: &Arc<dyn Fs>,
    mirror_id: &str,
    candidates: Vec<Candidate>,
    refusals: &mut Refusals,
    cx: &mut AsyncApp,
) -> Result<Copied> {
    let to_send = candidates.len();
    let mut batches = plan_batches(candidates).into_iter();
    let mut in_flight = FuturesUnordered::new();
    let mut copied = Copied::default();
    let mut done = 0;
    loop {
        while in_flight.len() < BATCHES_IN_FLIGHT
            && let Some(batch) = batches.next()
        {
            let batch_length = batch.len();
            let known = this.read_with(cx, |this, _| this.known.clone().unwrap_or_default())?;
            let loaded = cx
                .background_spawn({
                    let fs = fs.clone();
                    async move { load_batch(fs.as_ref(), batch, &known).await }
                })
                .await;
            copied.to_remove.extend(loaded.to_remove);
            copied.skipped.extend(loaded.skipped);
            let (unchanged, mut to_write): (Vec<_>, Vec<_>) = loaded
                .changed
                .into_iter()
                .partition(|file| file.content.is_none());
            // Unreadable or vanished files count as dealt with.
            done += batch_length - to_write.len();
            this.update(cx, |this, cx| {
                if let Some(known) = &mut this.known {
                    remember(Arc::make_mut(known), unchanged);
                }
                this.set_status(
                    SyncStatus::Syncing {
                        sent: done,
                        to_send,
                    },
                    cx,
                );
            })?;
            if to_write.is_empty() {
                continue;
            }
            let request = client.request(proto::WriteMirrorFiles {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: mirror_id.to_string(),
                files: to_write
                    .iter_mut()
                    .map(|file| proto::MirrorFile {
                        path: file.path.as_unix_str().to_string(),
                        content: file.content.take().unwrap_or_default(),
                        sha256: file.sha256.clone(),
                        mode: file.stamp.mode,
                    })
                    .collect(),
            });
            in_flight.push(async move { (request.await, to_write) });
        }
        let Some((response, written)) = in_flight.next().await else {
            return Ok(copied);
        };
        done += written.len();
        // Which of a refused batch's files did land is not known, so none is
        // remembered: they are looked at again by the next sync.
        let written = match response {
            Ok(_) => written,
            Err(error) => {
                refusals.take(mark("writing files into the copy"), error)?;
                Vec::new()
            }
        };
        this.update(cx, |this, cx| {
            if let Some(known) = &mut this.known {
                remember(Arc::make_mut(known), written);
            }
            this.set_status(
                SyncStatus::Syncing {
                    sent: done,
                    to_send,
                },
                cx,
            );
        })?;
    }
}

/// Removes from the copy the files of `deleted` it holds.
async fn delete_files(
    this: &WeakEntity<MirrorSync>,
    client: &AnyProtoClient,
    mirror_id: &str,
    deleted: Vec<Arc<RelPath>>,
    refusals: &mut Refusals,
    cx: &mut AsyncApp,
) -> Result<()> {
    let held = this.read_with(cx, |this, _| {
        deleted
            .into_iter()
            .filter(|path| {
                this.known
                    .as_ref()
                    .is_some_and(|known| known.contains_key(path))
            })
            .collect::<Vec<_>>()
    })?;
    for chunk in held.chunks(DELETES_PER_REQUEST) {
        let response = client
            .request(proto::DeleteMirrorPaths {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: mirror_id.to_string(),
                paths: chunk
                    .iter()
                    .map(|path| path.as_unix_str().to_string())
                    .collect(),
            })
            .await;
        // Which of a refused request's files did go is not known: they all
        // stay on the list, and the other side skips what it no longer holds.
        if let Err(error) = response {
            refusals.take(mark("removing deleted files from the copy"), error)?;
            continue;
        }
        this.update(cx, |this, _| {
            if let Some(known) = &mut this.known {
                let known = Arc::make_mut(known);
                for path in chunk {
                    known.remove(path);
                }
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::TestAppContext;
    use util::path;

    use super::*;

    fn candidate(name: &str, bytes: u64) -> Candidate {
        Candidate {
            path: RelPath::unix(name).unwrap().into_arc(),
            abs_path: PathBuf::from(name),
            stamp: Stamp {
                mtime: MTime::from_seconds_and_nanos(0, 0),
                len: bytes,
                mode: None,
            },
        }
    }

    fn tracked(root: &std::path::Path, names: &[&str]) -> Vec<Tracked> {
        names
            .iter()
            .map(|name| Tracked {
                path: RelPath::unix(name).unwrap().into_arc(),
                abs_path: root.join(name),
            })
            .collect()
    }

    #[test]
    fn batches_are_planned_from_sizes_and_stay_under_their_size_and_count() {
        let sizes = |batches: &[Vec<Candidate>]| batches.iter().map(Vec::len).collect::<Vec<_>>();
        let big = vec![
            candidate("a", 600 * 1024),
            candidate("b", 600 * 1024),
            candidate("c", 10),
        ];
        assert_eq!(sizes(&plan_batches(big)), vec![1, 2]);

        let many = (0..MAX_BATCH_FILES + 1)
            .map(|index| candidate(&format!("f{index}"), 1))
            .collect();
        assert_eq!(sizes(&plan_batches(many)), vec![MAX_BATCH_FILES, 1]);

        // One file over the limit still goes, alone.
        assert_eq!(
            sizes(&plan_batches(vec![candidate("huge", 5 * MAX_BATCH_BYTES)])),
            vec![1]
        );
        assert!(plan_batches(Vec::new()).is_empty());
    }

    #[test]
    fn the_largest_file_leaves_room_in_a_message() {
        assert!(MAX_FILE_BYTES + MAX_BATCH_BYTES < 256 * 1024 * 1024);
    }

    #[gpui::test]
    async fn the_scan_leaves_out_big_files_notes_missing_ones_and_skips_unchanged(
        cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/w"),
            serde_json::json!({ "small.txt": "12345", "big.txt": "x".repeat(20), "same.txt": "abc" }),
        )
        .await;
        let known_stamp = fs
            .metadata(std::path::Path::new(path!("/w/same.txt")))
            .await
            .unwrap()
            .unwrap();
        let known = HashMap::from([(
            RelPath::unix("same.txt").unwrap().into_arc(),
            Known {
                sha256: Vec::new(),
                stamp: Some(Stamp {
                    mtime: known_stamp.mtime,
                    len: known_stamp.len,
                    mode: None,
                }),
            },
        )]);

        let scan = scan_files(
            fs.as_ref(),
            tracked(
                std::path::Path::new(path!("/w")),
                &["small.txt", "big.txt", "same.txt", "gone.txt"],
            ),
            &known,
            10,
        )
        .await;

        let names = |paths: Vec<&Arc<RelPath>>| {
            paths
                .into_iter()
                .map(|path| path.as_unix_str().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(scan.candidates.iter().map(|file| &file.path).collect()),
            vec!["small.txt"]
        );
        assert_eq!(names(scan.to_remove.iter().collect()), vec!["gone.txt"]);
        assert_eq!(scan.skipped.len(), 1);
        assert!(scan.skipped[0].path.ends_with("big.txt"));
    }

    #[gpui::test]
    async fn a_name_the_other_machine_would_refuse_is_left_out_with_a_reason(
        cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/w"),
            serde_json::json!({
                "con.txt": "a",
                "src": { "aux.rs": "b", "main.rs": "c" },
                "notes.": "d",
                "ok.txt": "e",
            }),
        )
        .await;

        let scan = scan_files(
            fs.as_ref(),
            tracked(
                std::path::Path::new(path!("/w")),
                &["con.txt", "src/aux.rs", "src/main.rs", "notes.", "ok.txt"],
            ),
            &HashMap::new(),
            MAX_FILE_BYTES,
        )
        .await;

        let candidates = scan
            .candidates
            .iter()
            .map(|file| file.path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        assert_eq!(candidates, vec!["src/main.rs", "ok.txt"]);
        let skipped = scan
            .skipped
            .iter()
            .map(|file| {
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(skipped, vec!["con.txt", "aux.rs", "notes."]);
        assert!(
            scan.skipped
                .iter()
                .all(|file| file.reason.contains("Windows")),
            "{:?}",
            scan.skipped
        );
    }

    #[gpui::test]
    async fn a_file_already_in_the_copy_that_can_no_longer_be_sent_leaves_it(
        cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/w"),
            serde_json::json!({ "grew.txt": "x".repeat(20), "never-sent.txt": "x".repeat(20) }),
        )
        .await;
        let known = HashMap::from([(
            RelPath::unix("grew.txt").unwrap().into_arc(),
            Known {
                sha256: Vec::new(),
                stamp: None,
            },
        )]);

        let scan = scan_files(
            fs.as_ref(),
            tracked(
                std::path::Path::new(path!("/w")),
                &["grew.txt", "never-sent.txt"],
            ),
            &known,
            10,
        )
        .await;

        assert_eq!(scan.skipped.len(), 2, "both stay listed as left out");
        assert_eq!(
            scan.to_remove
                .iter()
                .map(|path| path.as_unix_str().to_string())
                .collect::<Vec<_>>(),
            vec!["grew.txt"],
            "only the one the copy holds has stale content to remove"
        );
    }

    #[test]
    fn only_an_answer_of_the_other_side_is_a_refusal_the_sync_goes_on_after() {
        use proto::ErrorCodeExt as _;
        let refused = |text: &str| {
            proto::ErrorCode::Internal
                .message(text.to_string())
                .anyhow()
        };
        let mut refusals = Refusals::default();
        for index in 0..MAX_NAMED_REFUSALS + 2 {
            refusals
                .take("writing", refused(&format!("refused {index}")))
                .unwrap();
        }
        assert!(
            refusals
                .take("writing", anyhow::anyhow!("connection lost"))
                .is_err(),
            "a lost connection is not a refusal; nothing after it would go through"
        );

        let message = format!("{:#}", refusals.into_result().unwrap_err());
        assert!(message.contains("refused 0"), "{message}");
        assert!(message.contains("and 2 more"), "{message}");
        assert!(!message.contains("refused 6"), "{message}");
        assert!(Refusals::default().into_result().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_executable_bit_is_carried() {
        let metadata = |is_executable| Metadata {
            inode: 0,
            mtime: MTime::from_seconds_and_nanos(0, 0),
            is_symlink: false,
            is_dir: false,
            len: 0,
            is_fifo: false,
            is_regular_file: true,
            is_executable,
        };
        assert_eq!(file_mode(&metadata(true)), Some(0o755));
        assert_eq!(file_mode(&metadata(false)), None);
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn a_file_that_cannot_be_read_does_not_stop_the_others(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let locked = directory.path().join("locked.txt");
        std::fs::write(&locked, "private").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_ok() {
            // Running as a user that ignores permissions.
            return;
        }
        std::fs::write(directory.path().join("fine.txt"), "fine").unwrap();
        let fs = fs::RealFs::new(None, cx.executor());
        let known = HashMap::new();

        let scan = scan_files(
            &fs,
            tracked(directory.path(), &["locked.txt", "fine.txt"]),
            &known,
            MAX_FILE_BYTES,
        )
        .await;
        let loaded = load_batch(&fs, scan.candidates, &known).await;

        let names = loaded
            .changed
            .iter()
            .map(|file| file.path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["fine.txt".to_string()]);
        assert_eq!(loaded.skipped.len(), 1);
        assert!(loaded.skipped[0].path.ends_with("locked.txt"));
        assert!(
            loaded.to_remove.is_empty(),
            "the copy never held it, so there is nothing to remove"
        );

        let known = HashMap::from([(
            RelPath::unix("locked.txt").unwrap().into_arc(),
            Known {
                sha256: Vec::new(),
                stamp: None,
            },
        )]);
        let scan = scan_files(
            &fs,
            tracked(directory.path(), &["locked.txt"]),
            &known,
            MAX_FILE_BYTES,
        )
        .await;
        let loaded = load_batch(&fs, scan.candidates, &known).await;
        assert_eq!(loaded.skipped.len(), 1);
        assert_eq!(
            loaded
                .to_remove
                .iter()
                .map(|path| path.as_unix_str().to_string())
                .collect::<Vec<_>>(),
            vec!["locked.txt"],
            "a file the copy holds that can no longer be read must not keep its old content there"
        );
    }

    #[gpui::test]
    async fn a_file_gone_between_the_scan_and_the_read_counts_as_deleted(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/w"), serde_json::json!({ "a.txt": "a" }))
            .await;
        let scan = scan_files(
            fs.as_ref(),
            tracked(std::path::Path::new(path!("/w")), &["a.txt"]),
            &HashMap::new(),
            MAX_FILE_BYTES,
        )
        .await;
        fs.remove_file(std::path::Path::new(path!("/w/a.txt")), Default::default())
            .await
            .unwrap();

        let loaded = load_batch(fs.as_ref(), scan.candidates, &HashMap::new()).await;

        assert!(loaded.changed.is_empty());
        assert_eq!(loaded.to_remove.len(), 1);
        assert!(loaded.skipped.is_empty());
    }

    #[gpui::test]
    async fn a_changed_mode_is_sent_only_for_files_whose_mode_was_seen(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/w"), serde_json::json!({ "run.sh": "echo" }))
            .await;
        let content_hash = Sha256::digest(b"echo").to_vec();
        let load_with = |previous_stamp: Option<Stamp>| {
            let fs = fs.clone();
            let content_hash = content_hash.clone();
            async move {
                let mut candidate = candidate("run.sh", 4);
                candidate.abs_path = PathBuf::from(path!("/w/run.sh"));
                candidate.stamp.mode = Some(0o755);
                let known = HashMap::from([(
                    candidate.path.clone(),
                    Known {
                        sha256: content_hash,
                        stamp: previous_stamp,
                    },
                )]);
                load_batch(fs.as_ref(), vec![candidate], &known).await
            }
        };

        let seen_before = Stamp {
            mtime: MTime::from_seconds_and_nanos(0, 0),
            len: 4,
            mode: None,
        };
        let loaded = load_with(Some(seen_before)).await;
        assert!(
            loaded.changed[0].content.is_some(),
            "made executable since it was sent"
        );
        let loaded = load_with(None).await;
        assert!(
            loaded.changed[0].content.is_none(),
            "known only from the manifest: not resent on every reconnect"
        );
    }
}
