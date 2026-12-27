//! The extensions that draw panels and file views, and what each may keep.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use collections::HashMap;
use extension::{
    ExtensionEvents, ExtensionHostProxy, ExtensionManifest, ExtensionPanelProxy, PanelExtension,
    PanelSide,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};
use i18n::t;
use parking_lot::Mutex;
use ui::{IconName, SharedString};

use crate::clean_text::clean_name;
use crate::storage::{self, ProjectStorage};

pub(crate) const MAX_PANELS: usize = 8;
pub(crate) const MAX_FILE_VIEWS: usize = 16;
const MAX_NAME_CHARACTERS: usize = 64;

pub(crate) struct Registry {
    extensions: BTreeMap<Arc<str>, Registered>,
    /// Shared by the windows a project is open in, for as long as one uses it.
    storages: HashMap<(Arc<str>, String), Weak<ProjectStorage>>,
    _pass_on_redraws: Task<()>,
}

struct Registered {
    extension: Arc<dyn PanelExtension>,
    panels: Vec<PanelInfo>,
    file_views: Vec<FileViewInfo>,
}

#[derive(Clone)]
pub(crate) struct PanelInfo {
    pub extension_id: Arc<str>,
    pub extension_name: SharedString,
    pub id: Arc<str>,
    pub name: SharedString,
    pub icon: IconName,
    side: PanelSide,
}

#[derive(Clone)]
pub(crate) struct FileViewInfo {
    pub extension_id: Arc<str>,
    pub extension_name: SharedString,
    pub id: Arc<str>,
    pub name: SharedString,
    suffixes: Vec<String>,
}

pub(crate) enum RegistryEvent {
    /// The extension was loaded, replaced or unloaded.
    Changed(Arc<str>),
    RedrawRequested {
        extension_id: Arc<str>,
        id: Arc<str>,
        after: Duration,
    },
}

impl EventEmitter<RegistryEvent> for Registry {}

struct GlobalRegistry(Entity<Registry>);

impl Global for GlobalRegistry {}

pub(crate) fn init(cx: &mut App) {
    let redraws = Arc::new(Mutex::new(HashMap::default()));
    let (wake, woken) = mpsc::channel(1);
    let registry = cx.new(|cx| Registry::new(redraws.clone(), woken, cx));
    cx.set_global(GlobalRegistry(registry.clone()));
    ExtensionHostProxy::default_global(cx).register_panel_proxy(PanelProxy {
        redraws,
        wake: Mutex::new(wake),
    });
    if let Some(events) = ExtensionEvents::try_global(cx) {
        cx.subscribe(&events, move |_, event, cx| {
            if let extension::Event::ExtensionUninstalled(manifest) = event {
                registry.update(cx, |registry, cx| registry.forget(&manifest.id, cx));
            }
        })
        .detach();
    }
}

type RedrawRequests = Arc<Mutex<HashMap<(Arc<str>, Arc<str>), Duration>>>;

/// What the extension host calls. A redraw may be asked for from any thread and
/// any number of times, so the requests for one view are kept as one.
struct PanelProxy {
    redraws: RedrawRequests,
    wake: Mutex<mpsc::Sender<()>>,
}

impl ExtensionPanelProxy for PanelProxy {
    fn register_panels(&self, extension: Arc<dyn PanelExtension>, cx: &mut App) {
        Registry::global(cx).update(cx, |registry, cx| registry.register(extension, cx));
    }

    fn unregister_panels(&self, extension_id: Arc<str>, cx: &mut App) {
        Registry::global(cx).update(cx, |registry, cx| registry.unregister(extension_id, cx));
    }

    fn request_redraw(&self, extension_id: Arc<str>, id: Arc<str>, after: Duration) {
        self.redraws
            .lock()
            .entry((extension_id, id))
            .and_modify(|waiting| *waiting = after.min(*waiting))
            .or_insert(after);
        // Full means a wake is on its way already.
        self.wake.lock().try_send(()).ok();
    }
}

impl Registry {
    pub(crate) fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalRegistry>().0.clone()
    }

    fn new(redraws: RedrawRequests, mut woken: mpsc::Receiver<()>, cx: &mut Context<Self>) -> Self {
        let pass_on_redraws = cx.spawn(async move |this, cx| {
            while woken.next().await.is_some() {
                let requests = std::mem::take(&mut *redraws.lock());
                let passed_on = this.update(cx, |_, cx| {
                    for ((extension_id, id), after) in requests {
                        cx.emit(RegistryEvent::RedrawRequested {
                            extension_id,
                            id,
                            after,
                        });
                    }
                });
                if passed_on.is_err() {
                    return;
                }
            }
        });
        Self {
            extensions: BTreeMap::default(),
            storages: HashMap::default(),
            _pass_on_redraws: pass_on_redraws,
        }
    }

    fn register(&mut self, extension: Arc<dyn PanelExtension>, cx: &mut Context<Self>) {
        let manifest = extension.manifest();
        let id = manifest.id.clone();
        self.extensions
            .insert(id.clone(), Registered::new(extension, &manifest));
        cx.emit(RegistryEvent::Changed(id));
        cx.notify();
    }

    fn unregister(&mut self, extension_id: Arc<str>, cx: &mut Context<Self>) {
        if self.extensions.remove(&extension_id).is_some() {
            cx.emit(RegistryEvent::Changed(extension_id));
            cx.notify();
        }
    }

    /// Deletes what an extension that was removed had kept. It is asked for
    /// nothing from here on, or it would start to keep things again.
    fn forget(&mut self, extension_id: &Arc<str>, cx: &mut Context<Self>) {
        self.unregister(extension_id.clone(), cx);
        self.storages.retain(|(owner, _), storage| {
            if owner != extension_id {
                return true;
            }
            if let Some(storage) = storage.upgrade() {
                storage.close();
            }
            false
        });
        storage::delete_all(extension_id, cx);
    }

    pub(crate) fn extension(&self, extension_id: &str) -> Option<Arc<dyn PanelExtension>> {
        Some(self.extensions.get(extension_id)?.extension.clone())
    }

    pub(crate) fn storage(
        &mut self,
        extension_id: &Arc<str>,
        project_keys: Vec<String>,
        cx: &App,
    ) -> Arc<ProjectStorage> {
        self.storages
            .retain(|_, storage| storage.strong_count() > 0);
        // The first is what a project is known by; another one may have been
        // the first before a folder was added in front of it.
        let kept = project_keys
            .iter()
            .position(|project_key| {
                let key = (extension_id.clone(), project_key.clone());
                self.storages
                    .get(&key)
                    .and_then(Weak::upgrade)
                    .is_some_and(|storage| !storage.is_empty())
                    || storage::is_kept(extension_id, project_key, cx)
            })
            .unwrap_or_default();
        let project_key = project_keys.into_iter().nth(kept).unwrap_or_default();
        let key = (extension_id.clone(), project_key);
        if let Some(storage) = self
            .storages
            .get(&key)
            .and_then(Weak::upgrade)
            .filter(|storage| !storage.is_unreadable())
        {
            return storage;
        }
        let storage = Arc::new(ProjectStorage::load(key.0.clone(), key.1.clone(), cx));
        self.storages.insert(key, Arc::downgrade(&storage));
        storage
    }

    pub(crate) fn panels(&self, side: PanelSide) -> Vec<PanelInfo> {
        self.extensions
            .values()
            .flat_map(|registered| &registered.panels)
            .filter(|panel| panel.side == side)
            .cloned()
            .collect()
    }

    /// The view for a file of this name: the one with the longest suffix that
    /// fits, as `d.ts` says more than `ts`.
    pub(crate) fn file_view(&self, file_name: &str) -> Option<FileViewInfo> {
        let file_name = file_name.to_lowercase();
        let fits = |suffix: &str| {
            file_name
                .strip_suffix(suffix)
                .is_some_and(|stem| stem.is_empty() || stem.ends_with('.'))
        };
        let mut best: Option<(usize, &FileViewInfo)> = None;
        for view in self
            .extensions
            .values()
            .flat_map(|registered| &registered.file_views)
        {
            let length = view
                .suffixes
                .iter()
                .filter(|suffix| fits(suffix))
                .map(String::len)
                .max();
            if let Some(length) = length
                && best.is_none_or(|(longest, _)| length > longest)
            {
                best = Some((length, view));
            }
        }
        best.map(|(_, view)| view.clone())
    }
}

impl Registered {
    fn new(extension: Arc<dyn PanelExtension>, manifest: &ExtensionManifest) -> Self {
        let name_or = |name: &str, fallback: &str| {
            clean_name(name, MAX_NAME_CHARACTERS)
                .or_else(|| clean_name(fallback, MAX_NAME_CHARACTERS))
                .unwrap_or_else(|| t("Extension").into())
        };
        let extension_name = name_or(&manifest.name, &manifest.id);
        if manifest.panels.len() > MAX_PANELS || manifest.file_views.len() > MAX_FILE_VIEWS {
            log::warn!(
                "extension {} lists more than {MAX_PANELS} panels or {MAX_FILE_VIEWS} file views; the rest are left out",
                manifest.id
            );
        }
        let panels = manifest
            .panels
            .iter()
            .take(MAX_PANELS)
            .map(|(id, entry)| PanelInfo {
                extension_id: manifest.id.clone(),
                extension_name: extension_name.clone(),
                id: id.clone(),
                name: name_or(&entry.name, id),
                icon: entry
                    .icon
                    .as_deref()
                    .and_then(|icon| icon.parse().ok())
                    .unwrap_or(IconName::Blocks),
                side: entry.side,
            })
            .collect();
        let file_views = manifest
            .file_views
            .iter()
            .take(MAX_FILE_VIEWS)
            .map(|(id, entry)| FileViewInfo {
                extension_id: manifest.id.clone(),
                extension_name: extension_name.clone(),
                id: id.clone(),
                name: name_or(&entry.name, id),
                suffixes: entry
                    .suffixes
                    .iter()
                    .map(|suffix| suffix.trim_start_matches('.').to_lowercase())
                    .filter(|suffix| !suffix.is_empty())
                    .collect(),
            })
            .collect();
        Self {
            extension,
            panels,
            file_views,
        }
    }
}
