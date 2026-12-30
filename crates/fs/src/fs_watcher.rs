use notify::EventKind;
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    ops::DerefMut,
    path::Path,
    sync::{Arc, LazyLock, OnceLock},
    time::{Duration, Instant},
};
use util::{ResultExt, paths::SanitizedPath};

use crate::{PathEvent, PathEventKind, Watcher};

pub struct FsWatcher {
    tx: smol::channel::Sender<()>,
    pending_path_events: Arc<Mutex<Vec<PathEvent>>>,
    registrations: Mutex<BTreeMap<Arc<std::path::Path>, WatcherRegistrationId>>,
}

impl FsWatcher {
    pub fn new(
        tx: smol::channel::Sender<()>,
        pending_path_events: Arc<Mutex<Vec<PathEvent>>>,
    ) -> Self {
        Self {
            tx,
            pending_path_events,
            registrations: Default::default(),
        }
    }
}

impl Drop for FsWatcher {
    fn drop(&mut self) {
        let mut registrations = BTreeMap::new();
        {
            let old = &mut self.registrations.lock();
            std::mem::swap(old.deref_mut(), &mut registrations);
        }

        let _ = global(|g| {
            for (_, registration) in registrations {
                g.remove(registration);
            }
        });
    }
}

impl Watcher for FsWatcher {
    fn add(&self, path: &std::path::Path) -> anyhow::Result<()> {
        log::trace!("watcher add: {path:?}");
        let tx = self.tx.clone();
        let pending_paths = self.pending_path_events.clone();

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            // Return early if an ancestor of this path was already being watched.
            // saves a huge amount of memory
            if let Some((watched_path, _)) = self
                .registrations
                .lock()
                .range::<std::path::Path, _>((
                    std::ops::Bound::Unbounded,
                    std::ops::Bound::Included(path),
                ))
                .next_back()
                && path.starts_with(watched_path.as_ref())
            {
                log::trace!(
                    "path to watch is covered by existing registration: {path:?}, {watched_path:?}"
                );
                return Ok(());
            }
        }
        #[cfg(target_os = "linux")]
        {
            if self.registrations.lock().contains_key(path) {
                log::trace!("path to watch is already watched: {path:?}");
                return Ok(());
            }
        }

        let root_path = SanitizedPath::new_arc(path);
        let path: Arc<std::path::Path> = path.into();

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let mode = notify::RecursiveMode::Recursive;
        #[cfg(target_os = "linux")]
        let mode = notify::RecursiveMode::NonRecursive;

        let registration_path = path.clone();
        let registration_id = global({
            let watch_path = path.clone();
            let callback_path = path;
            |g| {
                g.add(watch_path, mode, move |event: &notify::Event| {
                    log::trace!("watcher received event: {event:?}");
                    let kind = match event.kind {
                        EventKind::Create(_) => Some(PathEventKind::Created),
                        EventKind::Modify(_) => Some(PathEventKind::Changed),
                        EventKind::Remove(_) => Some(PathEventKind::Removed),
                        _ => None,
                    };
                    let mut path_events = event
                        .paths
                        .iter()
                        .filter_map(|event_path| {
                            let event_path = SanitizedPath::new(event_path);
                            event_path.starts_with(&root_path).then(|| PathEvent {
                                path: event_path.as_path().to_path_buf(),
                                kind,
                            })
                        })
                        .collect::<Vec<_>>();

                    let is_rescan_event = event.need_rescan();
                    if is_rescan_event {
                        // `handle_event` warns once per lost sync; every watched
                        // directory sees it, so a warning here filled the log.
                        log::trace!(
                            "filesystem watcher lost sync for {callback_path:?}; scheduling rescan"
                        );
                        // we only keep the first event per path below, this ensures it will be the rescan event
                        // we'll remove any existing pending events for the same reason once we have the lock below
                        path_events.retain(|p| &p.path != callback_path.as_ref());
                        path_events.push(PathEvent {
                            path: callback_path.to_path_buf(),
                            kind: Some(PathEventKind::Rescan),
                        });
                    }

                    if !path_events.is_empty() {
                        path_events.sort();
                        let mut pending_paths = pending_paths.lock();
                        if pending_paths.is_empty() {
                            tx.try_send(()).ok();
                        }
                        coalesce_pending_rescans(&mut pending_paths, &mut path_events);
                        util::extend_sorted(
                            &mut *pending_paths,
                            path_events,
                            usize::MAX,
                            |a, b| a.path.cmp(&b.path),
                        );
                    }
                })
            }
        })??;

        self.registrations
            .lock()
            .insert(registration_path, registration_id);

        Ok(())
    }

    fn remove(&self, path: &std::path::Path) -> anyhow::Result<()> {
        log::trace!("remove watched path: {path:?}");
        let Some(registration) = self.registrations.lock().remove(path) else {
            return Ok(());
        };

        global(|w| w.remove(registration))
    }
}

fn coalesce_pending_rescans(pending_paths: &mut Vec<PathEvent>, path_events: &mut Vec<PathEvent>) {
    if !path_events
        .iter()
        .any(|event| event.kind == Some(PathEventKind::Rescan))
    {
        return;
    }

    let mut new_rescan_paths: Vec<std::path::PathBuf> = path_events
        .iter()
        .filter(|e| e.kind == Some(PathEventKind::Rescan))
        .map(|e| e.path.clone())
        .collect();
    new_rescan_paths.sort_unstable();

    let mut deduped_rescans: Vec<std::path::PathBuf> = Vec::with_capacity(new_rescan_paths.len());
    for path in new_rescan_paths {
        if deduped_rescans
            .iter()
            .any(|ancestor| path != *ancestor && path.starts_with(ancestor))
        {
            continue;
        }
        deduped_rescans.push(path);
    }

    deduped_rescans.retain(|new_path| {
        !pending_paths
            .iter()
            .any(|pending| is_covered_rescan(pending.kind, new_path, &pending.path))
    });

    if !deduped_rescans.is_empty() {
        pending_paths.retain(|pending| {
            !deduped_rescans.iter().any(|rescan_path| {
                pending.path == *rescan_path
                    || is_covered_rescan(pending.kind, &pending.path, rescan_path)
            })
        });
    }

    path_events.retain(|event| {
        event.kind != Some(PathEventKind::Rescan) || deduped_rescans.contains(&event.path)
    });
}

fn is_covered_rescan(kind: Option<PathEventKind>, path: &Path, ancestor: &Path) -> bool {
    kind == Some(PathEventKind::Rescan) && path != ancestor && path.starts_with(ancestor)
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct WatcherRegistrationId(u32);

struct WatcherRegistrationState {
    callback: Arc<dyn Fn(&notify::Event) + Send + Sync>,
    path: Arc<std::path::Path>,
}

#[derive(Default)]
struct WatcherState {
    watchers: HashMap<WatcherRegistrationId, WatcherRegistrationState>,
    path_registrations: HashMap<Arc<std::path::Path>, u32>,
    /// Registrations by their sanitized path, the form a registration's
    /// callback compares event paths against.
    registrations_by_path: HashMap<Arc<std::path::Path>, Vec<WatcherRegistrationId>>,
    aliases: WatchAliases,
    last_registration: WatcherRegistrationId,
}

/// The registered paths that share each kernel watch.
///
/// inotify gives every path to one directory the same watch descriptor, while
/// notify keys its watches by path and maps a descriptor back to the last path
/// it was given. Two paths to one directory -- a symlink and its target --
/// watched separately therefore report every event under one of them, and
/// unwatching either removes the kernel watch of both. So the kernel watch is
/// made once, on the path all aliases resolve to, kept while any alias is
/// registered, and each event is repeated under every alias.
#[derive(Default)]
struct WatchAliases {
    watch_paths: HashMap<Arc<std::path::Path>, Arc<std::path::Path>>,
    aliases_by_watch_path: HashMap<Arc<std::path::Path>, Vec<Arc<std::path::Path>>>,
}

impl WatchAliases {
    /// The kernel watch path `path` was registered under.
    fn watch_path(&self, path: &Path) -> Option<&Arc<std::path::Path>> {
        self.watch_paths.get(path)
    }

    fn is_watched(&self, watch_path: &Path) -> bool {
        self.aliases_by_watch_path.contains_key(watch_path)
    }

    fn insert(&mut self, path: Arc<std::path::Path>, watch_path: Arc<std::path::Path>) {
        if self.watch_paths.contains_key(&path) {
            return;
        }
        self.watch_paths.insert(path.clone(), watch_path.clone());
        self.aliases_by_watch_path
            .entry(watch_path)
            .or_default()
            .push(path);
    }

    /// Forgets `path`. Returns the kernel watch path when `path` was its last
    /// alias, so the caller removes the kernel watch.
    fn remove(&mut self, path: &Path) -> Option<Arc<std::path::Path>> {
        let watch_path = self.watch_paths.remove(path)?;
        let aliases = self.aliases_by_watch_path.get_mut(&watch_path)?;
        aliases.retain(|alias| alias.as_ref() != path);
        if !aliases.is_empty() {
            return None;
        }
        self.aliases_by_watch_path.remove(&watch_path);
        Some(watch_path)
    }

    /// `event` as each other alias of the watches it came from sees it.
    fn alias_events(&self, event: &notify::Event) -> Vec<notify::Event> {
        let mut alias_events = Vec::new();
        for event_path in &event.paths {
            // notify names an event by the watched directory, or by the
            // directory joined with the entry's name.
            let watch_paths = [Some(event_path.as_path()), event_path.parent()];
            for watch_path in watch_paths.into_iter().flatten() {
                let Some(aliases) = self.aliases_by_watch_path.get(watch_path) else {
                    continue;
                };
                for alias in aliases {
                    if alias.as_ref() == watch_path {
                        continue;
                    }
                    let mut alias_event = event.clone();
                    for path in &mut alias_event.paths {
                        if let Ok(relative_path) = path.strip_prefix(watch_path) {
                            *path = if relative_path.as_os_str().is_empty() {
                                alias.to_path_buf()
                            } else {
                                alias.join(relative_path)
                            };
                        }
                    }
                    if !alias_events.contains(&alias_event) {
                        alias_events.push(alias_event);
                    }
                }
            }
        }
        alias_events
    }
}

impl WatcherState {
    fn insert(
        &mut self,
        path: Arc<std::path::Path>,
        watch_path: Arc<std::path::Path>,
        callback: Arc<dyn Fn(&notify::Event) + Send + Sync>,
    ) -> WatcherRegistrationId {
        let id = self.last_registration;
        self.last_registration = WatcherRegistrationId(id.0 + 1);
        self.registrations_by_path
            .entry(SanitizedPath::new(path.as_ref()).as_path().into())
            .or_default()
            .push(id);
        self.watchers.insert(
            id,
            WatcherRegistrationState {
                callback,
                path: path.clone(),
            },
        );
        self.aliases.insert(path.clone(), watch_path);
        *self.path_registrations.entry(path).or_insert(0) += 1;
        id
    }

    /// Forgets a registration. Returns the kernel watch path to stop watching
    /// when that was the last registration on it.
    fn remove_registration(&mut self, id: WatcherRegistrationId) -> Option<Arc<std::path::Path>> {
        let registration_state = self.watchers.remove(&id)?;
        let sanitized: &std::path::Path =
            SanitizedPath::new(registration_state.path.as_ref()).as_path();
        if let Some(ids) = self.registrations_by_path.get_mut(sanitized) {
            ids.retain(|registered| *registered != id);
            if ids.is_empty() {
                self.registrations_by_path.remove(sanitized);
            }
        }

        let count = self.path_registrations.get_mut(&registration_state.path)?;
        *count -= 1;
        if *count > 0 {
            return None;
        }
        self.path_registrations.remove(&registration_state.path);
        self.aliases.remove(&registration_state.path)
    }

    /// The callbacks to run for an event, each with the event as it is seen
    /// under the path they registered: the event itself, then a copy for each
    /// other alias of the watch it came from.
    fn dispatches_for(
        &self,
        event: notify::Event,
    ) -> Vec<(
        notify::Event,
        Vec<Arc<dyn Fn(&notify::Event) + Send + Sync>>,
    )> {
        let alias_events = self.aliases.alias_events(&event);
        std::iter::once(event)
            .chain(alias_events)
            .map(|event| {
                let callbacks = self.callbacks_for(&event);
                (event, callbacks)
            })
            .collect()
    }

    /// The callbacks an event concerns: those registered on a path of the
    /// event or on one of its ancestors -- every other callback would discard
    /// it. Handing each event to every callback costs as much as there are
    /// watched directories, and with one per directory on Linux a large tree
    /// slowed the event thread until the kernel queue overflowed.
    fn callbacks_for(
        &self,
        event: &notify::Event,
    ) -> Vec<Arc<dyn Fn(&notify::Event) + Send + Sync>> {
        if event.need_rescan() {
            return self
                .watchers
                .values()
                .map(|registration| registration.callback.clone())
                .collect();
        }

        let mut ids = event
            .paths
            .iter()
            .flat_map(|path| SanitizedPath::new(path).as_path().ancestors())
            .filter_map(|ancestor| self.registrations_by_path.get(ancestor))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        ids.sort_unstable_by_key(|id| id.0);
        ids.dedup();
        ids.iter()
            .filter_map(|id| self.watchers.get(id))
            .map(|registration| registration.callback.clone())
            .collect()
    }
}

pub struct GlobalWatcher {
    state: Mutex<WatcherState>,

    // DANGER: never keep the state lock while holding the watcher lock
    // two mutexes because calling watcher.add triggers an watcher.event, which needs watchers.
    #[cfg(target_os = "linux")]
    watcher: Mutex<notify::INotifyWatcher>,
    #[cfg(target_os = "freebsd")]
    watcher: Mutex<notify::KqueueWatcher>,
    #[cfg(target_os = "windows")]
    watcher: Mutex<notify::ReadDirectoryChangesWatcher>,
    #[cfg(target_os = "macos")]
    watcher: Mutex<notify::FsEventWatcher>,
}

impl GlobalWatcher {
    #[must_use]
    fn add(
        &self,
        path: Arc<std::path::Path>,
        mode: notify::RecursiveMode,
        cb: impl Fn(&notify::Event) + Send + Sync + 'static,
    ) -> anyhow::Result<WatcherRegistrationId> {
        use notify::Watcher;

        let resolved_path = kernel_watch_path(&path);
        let mut state = self.state.lock();
        let watch_path = state
            .aliases
            .watch_path(&path)
            .cloned()
            .unwrap_or(resolved_path);

        // Check if this path is already covered by an existing watched ancestor path.
        // On macOS and Windows, watching is recursive, so we don't need to watch
        // child paths if an ancestor is already being watched.
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let path_already_covered = state.path_registrations.keys().any(|existing| {
            path.starts_with(existing.as_ref()) && path.as_ref() != existing.as_ref()
        });

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let path_already_covered = false;

        if !path_already_covered && !state.aliases.is_watched(&watch_path) {
            drop(state);
            self.watcher.lock().watch(&watch_path, mode)?;
            state = self.state.lock();
        }

        Ok(state.insert(path, watch_path, Arc::new(cb)))
    }

    pub fn remove(&self, id: WatcherRegistrationId) {
        use notify::Watcher;
        let mut state = self.state.lock();
        let Some(unwatched_path) = state.remove_registration(id) else {
            return;
        };
        drop(state);
        let unwatched = self.watcher.lock().unwatch(&unwatched_path);
        if let Err(error) = unwatched {
            if is_stale_watch_error(&error) {
                log::debug!("watch on {unwatched_path:?} was already gone: {error}");
            } else {
                log_watcher_error(&error);
            }
        }
    }
}

/// The path to make the kernel watch for `path` on. See [`WatchAliases`].
#[cfg(target_os = "linux")]
fn kernel_watch_path(path: &Arc<std::path::Path>) -> Arc<std::path::Path> {
    // A path that cannot be resolved cannot be watched either; the watch
    // itself reports why.
    std::fs::canonicalize(path).map_or_else(|_| path.clone(), Arc::from)
}

#[cfg(not(target_os = "linux"))]
fn kernel_watch_path(path: &Arc<std::path::Path>) -> Arc<std::path::Path> {
    path.clone()
}

static FS_WATCHER_INSTANCE: OnceLock<anyhow::Result<GlobalWatcher, notify::Error>> =
    OnceLock::new();

/// How often each kind of repeated watcher message may reach the log. A
/// watcher that keeps failing the same way otherwise grows the log by
/// gigabytes.
const WATCHER_LOG_INTERVAL: Duration = Duration::from_secs(60);

static LOST_SYNC_LOG: Mutex<LogThrottle> = Mutex::new(LogThrottle::new(WATCHER_LOG_INTERVAL));
static WATCHER_ERROR_LOG: LazyLock<Mutex<HashMap<WatcherErrorKind, LogThrottle>>> =
    LazyLock::new(Default::default);

/// Whether an `unwatch` failed only because the watch was already gone: the
/// kernel drops the watch of a directory that is removed, and a symlinked
/// alias of a directory shares its watch descriptor, so unwatching one alias
/// leaves the other's descriptor invalid (`EINVAL` from inotify).
fn is_stale_watch_error(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::WatchNotFound | notify::ErrorKind::PathNotFound => true,
        // On Windows the same number is ERROR_BAD_COMMAND.
        #[cfg(unix)]
        notify::ErrorKind::Io(io_error) => io_error.raw_os_error() == Some(libc::EINVAL),
        _ => false,
    }
}

/// The kind of a watcher error, without the paths or text that would make
/// every occurrence distinct, so repeats share one throttle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WatcherErrorKind {
    Generic,
    Io(std::io::ErrorKind),
    PathNotFound,
    WatchNotFound,
    InvalidConfig,
    MaxFilesWatch,
}

impl From<&notify::ErrorKind> for WatcherErrorKind {
    fn from(kind: &notify::ErrorKind) -> Self {
        match kind {
            notify::ErrorKind::Generic(_) => Self::Generic,
            notify::ErrorKind::Io(io_error) => Self::Io(io_error.kind()),
            notify::ErrorKind::PathNotFound => Self::PathNotFound,
            notify::ErrorKind::WatchNotFound => Self::WatchNotFound,
            notify::ErrorKind::InvalidConfig(_) => Self::InvalidConfig,
            notify::ErrorKind::MaxFilesWatch => Self::MaxFilesWatch,
        }
    }
}

fn log_watcher_error(error: &notify::Error) {
    let held_back = WATCHER_ERROR_LOG
        .lock()
        .entry(WatcherErrorKind::from(&error.kind))
        .or_insert_with(|| LogThrottle::new(WATCHER_LOG_INTERVAL))
        .admit(Instant::now());
    match held_back {
        Some(0) => log::error!("filesystem watcher: {error}"),
        Some(held_back) => log::error!(
            "filesystem watcher: {error} ({held_back} more like it since the last one were not logged)"
        ),
        None => {}
    }
}

fn log_lost_sync(registrations: usize) {
    let held_back = LOST_SYNC_LOG.lock().admit(Instant::now());
    match held_back {
        Some(0) => {
            log::warn!("filesystem watcher lost sync; rescanning {registrations} registrations")
        }
        Some(held_back) => log::warn!(
            "filesystem watcher lost sync; rescanning {registrations} registrations \
            (lost sync {held_back} more times since the last report)"
        ),
        None => {}
    }
}

/// Lets a repeated message through at most once per `interval`, counting the
/// ones held back so the next one let through can say how many there were.
struct LogThrottle {
    interval: Duration,
    last_logged: Option<Instant>,
    held_back: usize,
}

impl LogThrottle {
    const fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_logged: None,
            held_back: 0,
        }
    }

    /// Returns how many were held back since the last one let through when
    /// this one may be logged.
    fn admit(&mut self, now: Instant) -> Option<usize> {
        if let Some(last_logged) = self.last_logged
            && now.saturating_duration_since(last_logged) < self.interval
        {
            self.held_back += 1;
            return None;
        }
        self.last_logged = Some(now);
        Some(std::mem::take(&mut self.held_back))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn rescan(path: &str) -> PathEvent {
        PathEvent {
            path: PathBuf::from(path),
            kind: Some(PathEventKind::Rescan),
        }
    }

    fn changed(path: &str) -> PathEvent {
        PathEvent {
            path: PathBuf::from(path),
            kind: Some(PathEventKind::Changed),
        }
    }

    struct TestCase {
        name: &'static str,
        pending_paths: Vec<PathEvent>,
        path_events: Vec<PathEvent>,
        expected_pending_paths: Vec<PathEvent>,
        expected_path_events: Vec<PathEvent>,
    }

    fn recording_state(paths: &[&str]) -> (WatcherState, Arc<Mutex<Vec<String>>>) {
        let aliases = paths.iter().map(|path| (*path, *path)).collect::<Vec<_>>();
        recording_aliases(&aliases)
    }

    /// Registers each `(path, kernel watch path)`; every callback records its
    /// path and the event paths it received.
    fn recording_aliases(aliases: &[(&str, &str)]) -> (WatcherState, Arc<Mutex<Vec<String>>>) {
        let called = Arc::new(Mutex::new(Vec::new()));
        let mut state = WatcherState::default();
        for (path, watch_path) in aliases {
            let called = called.clone();
            let name = path.to_string();
            state.insert(
                Arc::from(Path::new(path)),
                Arc::from(Path::new(watch_path)),
                Arc::new(move |_: &notify::Event| called.lock().push(name.clone())),
            );
        }
        (state, called)
    }

    /// What each registration received for `event`, as `registered path:
    /// event paths`.
    fn received(
        state: &WatcherState,
        called: &Mutex<Vec<String>>,
        event: notify::Event,
    ) -> Vec<String> {
        let mut received = Vec::new();
        for (event, callbacks) in state.dispatches_for(event) {
            // The paths here are written with `/` on every system, and what is
            // joined to one takes the system's separator.
            let event_paths = event
                .paths
                .iter()
                .map(|path| path.display().to_string().replace('\\', "/"))
                .collect::<Vec<_>>()
                .join(" ");
            for callback in callbacks {
                called.lock().clear();
                callback(&event);
                for name in called.lock().iter() {
                    received.push(format!("{name}: {event_paths}"));
                }
            }
        }
        received.sort();
        received
    }

    fn registration_on(state: &WatcherState, path: &str) -> WatcherRegistrationId {
        state.registrations_by_path[Path::new(path)][0]
    }

    #[test]
    fn two_paths_to_one_directory_share_one_kernel_watch() {
        let (mut state, _) = recording_aliases(&[
            ("/store/pkg", "/store/pkg"),
            ("/root/node_modules/pkg", "/store/pkg"),
        ]);
        assert!(state.aliases.is_watched(Path::new("/store/pkg")));
        assert!(
            !state
                .aliases
                .is_watched(Path::new("/root/node_modules/pkg")),
            "the symlink gets no kernel watch of its own"
        );

        let target = registration_on(&state, "/store/pkg");
        assert_eq!(
            state.remove_registration(target),
            None,
            "the symlink still needs the kernel watch"
        );
        assert!(state.aliases.is_watched(Path::new("/store/pkg")));

        let symlink = registration_on(&state, "/root/node_modules/pkg");
        assert_eq!(
            state.remove_registration(symlink).as_deref(),
            Some(Path::new("/store/pkg")),
            "the last alias to go removes the kernel watch"
        );
        assert!(!state.aliases.is_watched(Path::new("/store/pkg")));
    }

    #[test]
    fn a_path_registered_twice_keeps_its_watch_until_both_are_removed() {
        let (mut state, _) =
            recording_aliases(&[("/root/link", "/root/real"), ("/root/link", "/root/real")]);
        let ids = state.registrations_by_path[Path::new("/root/link")].clone();
        assert_eq!(state.remove_registration(ids[0]), None);
        assert_eq!(
            state.remove_registration(ids[1]).as_deref(),
            Some(Path::new("/root/real"))
        );
    }

    #[test]
    fn an_event_reaches_every_alias_under_its_own_path() {
        let (state, called) = recording_aliases(&[
            ("/store/pkg", "/store/pkg"),
            ("/root/node_modules/pkg", "/store/pkg"),
            ("/root", "/root"),
            ("/other", "/other"),
        ]);

        let edit = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(PathBuf::from("/store/pkg/index.js"));
        assert_eq!(
            received(&state, &called, edit),
            [
                "/root/node_modules/pkg: /root/node_modules/pkg/index.js",
                "/root: /root/node_modules/pkg/index.js",
                "/store/pkg: /store/pkg/index.js",
            ]
        );

        let removed = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::Folder))
            .add_path(PathBuf::from("/store/pkg"));
        assert_eq!(
            received(&state, &called, removed),
            [
                "/root/node_modules/pkg: /root/node_modules/pkg",
                "/root: /root/node_modules/pkg",
                "/store/pkg: /store/pkg",
            ],
            "the watched directory's own event is renamed to each alias"
        );
    }

    #[test]
    fn an_event_keeps_reaching_the_alias_that_stays() {
        let (mut state, called) = recording_aliases(&[
            ("/root/project", "/root/project"),
            ("/store/projects/hash", "/root/project"),
        ]);
        let alias = registration_on(&state, "/store/projects/hash");
        assert_eq!(state.remove_registration(alias), None);

        let edit = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(PathBuf::from("/root/project/main.rs"));
        assert_eq!(
            received(&state, &called, edit),
            ["/root/project: /root/project/main.rs"]
        );
    }

    #[test]
    fn a_rename_between_watches_is_renamed_under_each_alias_once() {
        let (state, called) =
            recording_aliases(&[("/store/pkg", "/store/pkg"), ("/root/link", "/store/pkg")]);
        let rename = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(PathBuf::from("/store/pkg/a.js"))
        .add_path(PathBuf::from("/store/pkg/b.js"));
        assert_eq!(
            received(&state, &called, rename),
            [
                "/root/link: /root/link/a.js /root/link/b.js",
                "/store/pkg: /store/pkg/a.js /store/pkg/b.js",
            ]
        );
    }

    fn dispatched(
        state: &WatcherState,
        called: &Mutex<Vec<String>>,
        event: &notify::Event,
    ) -> Vec<String> {
        called.lock().clear();
        for callback in state.callbacks_for(event) {
            callback(event);
        }
        let mut names = called.lock().clone();
        names.sort();
        names
    }

    #[test]
    fn an_event_reaches_only_the_registrations_above_it() {
        let (state, called) = recording_state(&["/root", "/root/src", "/root/src/deep", "/other"]);

        let edit = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(PathBuf::from("/root/src/main.rs"));
        assert_eq!(dispatched(&state, &called, &edit), ["/root", "/root/src"]);

        let rename = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(PathBuf::from("/root/src/deep/a.rs"))
            .add_path(PathBuf::from("/other/b.rs"));
        assert_eq!(
            dispatched(&state, &called, &rename),
            ["/other", "/root", "/root/src", "/root/src/deep"],
            "each path of the event reaches its own ancestors, once each"
        );

        let elsewhere = notify::Event::new(EventKind::Create(notify::event::CreateKind::Any))
            .add_path(PathBuf::from("/unwatched/file"));
        assert!(dispatched(&state, &called, &elsewhere).is_empty());
    }

    #[test]
    fn a_lost_sync_event_reaches_every_registration() {
        let (state, called) = recording_state(&["/root", "/root/src", "/other"]);
        // An overflowed queue names no path: every watcher has to rescan.
        let overflow = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert_eq!(
            dispatched(&state, &called, &overflow),
            ["/other", "/root", "/root/src"]
        );
    }

    #[test]
    fn a_removed_registration_no_longer_receives_events() {
        let (mut state, called) = recording_state(&["/root", "/root/src"]);
        let id = state.registrations_by_path[Path::new("/root/src")][0];
        state.remove_registration(id);

        let edit = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(PathBuf::from("/root/src/main.rs"));
        assert_eq!(dispatched(&state, &called, &edit), ["/root"]);
        assert!(
            !state
                .registrations_by_path
                .contains_key(Path::new("/root/src"))
        );
        assert!(
            !state
                .path_registrations
                .contains_key(Path::new("/root/src"))
        );
    }

    #[test]
    fn an_unwatch_of_a_watch_already_gone_is_not_an_error() {
        let watch_not_found =
            notify::Error::watch_not_found().add_path(PathBuf::from("/root/removed"));
        assert!(is_stale_watch_error(&watch_not_found));

        let path_not_found = notify::Error::path_not_found();
        assert!(is_stale_watch_error(&path_not_found));

        // inotify answers EINVAL for a watch descriptor the kernel already
        // dropped: the directory was deleted, or a symlinked alias of it shared
        // the descriptor and was unwatched first.
        #[cfg(unix)]
        {
            let invalid_descriptor =
                notify::Error::io(std::io::Error::from_raw_os_error(libc::EINVAL))
                    .add_path(PathBuf::from("/store/projects/hash"));
            assert!(is_stale_watch_error(&invalid_descriptor));
        }
        #[cfg(windows)]
        {
            const ERROR_BAD_COMMAND: i32 = 22;
            let bad_command =
                notify::Error::io(std::io::Error::from_raw_os_error(ERROR_BAD_COMMAND));
            assert!(!is_stale_watch_error(&bad_command));
        }

        let permission_denied = notify::Error::io(std::io::Error::from_raw_os_error(libc::EACCES));
        assert!(!is_stale_watch_error(&permission_denied));
        assert!(!is_stale_watch_error(&notify::Error::new(
            notify::ErrorKind::MaxFilesWatch
        )));
        assert!(!is_stale_watch_error(&notify::Error::generic("boom")));
    }

    #[test]
    fn a_repeated_message_is_let_through_once_per_interval() {
        let start = Instant::now();
        let mut throttle = LogThrottle::new(Duration::from_secs(60));

        assert_eq!(throttle.admit(start), Some(0), "the first one is logged");
        for second in 1..=5 {
            assert_eq!(
                throttle.admit(start + Duration::from_secs(second)),
                None,
                "repeats within the interval are held back"
            );
        }
        assert_eq!(
            throttle.admit(start + Duration::from_secs(60)),
            Some(5),
            "the next one let through counts the five held back"
        );
        assert_eq!(throttle.admit(start + Duration::from_secs(61)), None);
        assert_eq!(
            throttle.admit(start + Duration::from_secs(200)),
            Some(1),
            "the count starts over after each one let through"
        );
    }

    #[test]
    fn test_coalesce_pending_rescans() {
        let test_cases = [
            TestCase {
                name: "coalesces descendant rescans under pending ancestor",
                pending_paths: vec![rescan("/root")],
                path_events: vec![rescan("/root/child"), rescan("/root/child/grandchild")],
                expected_pending_paths: vec![rescan("/root")],
                expected_path_events: vec![],
            },
            TestCase {
                name: "new ancestor rescan replaces pending descendant rescans",
                pending_paths: vec![
                    changed("/other"),
                    rescan("/root/child"),
                    rescan("/root/child/grandchild"),
                ],
                path_events: vec![rescan("/root")],
                expected_pending_paths: vec![changed("/other")],
                expected_path_events: vec![rescan("/root")],
            },
            TestCase {
                name: "same path rescan replaces pending non-rescan event",
                pending_paths: vec![changed("/root")],
                path_events: vec![rescan("/root")],
                expected_pending_paths: vec![],
                expected_path_events: vec![rescan("/root")],
            },
            TestCase {
                name: "unrelated rescans are preserved",
                pending_paths: vec![rescan("/root-a")],
                path_events: vec![rescan("/root-b")],
                expected_pending_paths: vec![rescan("/root-a")],
                expected_path_events: vec![rescan("/root-b")],
            },
            TestCase {
                name: "batch ancestor rescan replaces descendant rescan",
                pending_paths: vec![],
                path_events: vec![rescan("/root/child"), rescan("/root")],
                expected_pending_paths: vec![],
                expected_path_events: vec![rescan("/root")],
            },
        ];

        for test_case in test_cases {
            let mut pending_paths = test_case.pending_paths;
            let mut path_events = test_case.path_events;

            coalesce_pending_rescans(&mut pending_paths, &mut path_events);

            assert_eq!(
                pending_paths, test_case.expected_pending_paths,
                "pending_paths mismatch for case: {}",
                test_case.name
            );
            assert_eq!(
                path_events, test_case.expected_path_events,
                "path_events mismatch for case: {}",
                test_case.name
            );
        }
    }
}

fn handle_event(event: Result<notify::Event, notify::Error>) {
    log::trace!("global handle event: {event:?}");
    // Filter out access events, which could lead to a weird bug on Linux after upgrading notify
    // https://github.com/zed-industries/zed/actions/runs/14085230504/job/39449448832
    let event = match event {
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
        Ok(event) => event,
        Err(error) => {
            log_watcher_error(&error);
            return;
        }
    };
    global::<()>(move |watcher| {
        let is_rescan = event.need_rescan();
        let dispatches = watcher.state.lock().dispatches_for(event);
        if is_rescan {
            log_lost_sync(
                dispatches
                    .first()
                    .map_or(0, |(_, callbacks)| callbacks.len()),
            );
        }
        for (event, callbacks) in dispatches {
            for callback in callbacks {
                callback(&event);
            }
        }
    })
    .log_err();
}

pub fn global<T>(f: impl FnOnce(&GlobalWatcher) -> T) -> anyhow::Result<T> {
    let result = FS_WATCHER_INSTANCE.get_or_init(|| {
        notify::recommended_watcher(handle_event).map(|file_watcher| GlobalWatcher {
            state: Mutex::new(WatcherState::default()),
            watcher: Mutex::new(file_watcher),
        })
    });
    match result {
        Ok(g) => Ok(f(g)),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}
