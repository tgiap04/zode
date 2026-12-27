//! Keeps each simulator and emulator window with the projects that used it:
//! switching projects hides the windows of the project left (the device
//! keeps running) and brings back those of the project entered, where they
//! were. One per app, since a device belongs to the machine, not a window.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use devices::{
    Device, DeviceKey, DeviceKind, DeviceOwnership, DeviceState, DeviceWindows, HostSystem,
    OwnerId, ToolRunner, WindowAccess, WindowError, WindowFrame, WindowTarget,
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use i18n::{mark, t, tr};
use settings::{Settings as _, SettingsStore};
use util::ResultExt as _;
use workspace::{MultiWorkspace, MultiWorkspaceEvent, Workspace};

use crate::DevicesPanelSettings;
use crate::agent_access::AgentDeviceAccess;
use crate::device_window_work::{HideStep, Outcome, ShowStep, Work, run_work};

pub struct DeviceWindowCoordinator {
    windows: Arc<dyn DeviceWindows>,
    host: Arc<dyn HostSystem>,
    runner: Arc<dyn ToolRunner>,
    ownership: DeviceOwnership,
    devices: HashMap<DeviceKey, Tracked>,
    hidden: HashSet<DeviceKey>,
    paused: HashSet<DeviceKey>,
    saved_frames: HashMap<DeviceKey, WindowFrame>,
    errors: HashMap<DeviceKey, WindowError>,
    watched: HashMap<EntityId, Watched>,
    owners: HashMap<OwnerId, Owner>,
    /// Read off the main thread when the panel opens and at each switch, never
    /// while drawing: the system can take tens of milliseconds to answer.
    access: WindowAccess,
    follow_project: bool,
    /// Numbers each sync as it is asked for; work of an older number stops
    /// before its next device, since a newer sync redoes it from fresh state.
    generation: Arc<AtomicU64>,
    pending: Option<Task<()>>,
    _settings: Subscription,
}

struct Owner {
    workspace: WeakEntity<Workspace>,
    name: SharedString,
}

struct Watched {
    multi_workspace: WeakEntity<MultiWorkspace>,
    _subscriptions: [Subscription; 2],
}

struct Tracked {
    target: WindowTarget,
    /// An emulator's adb serial, which pausing goes through.
    serial: Option<String>,
}

struct GlobalCoordinator(Entity<DeviceWindowCoordinator>);

impl Global for GlobalCoordinator {}

impl DeviceWindowCoordinator {
    pub fn install(
        windows: Arc<dyn DeviceWindows>,
        host: Arc<dyn HostSystem>,
        runner: Arc<dyn ToolRunner>,
        cx: &mut App,
    ) -> Entity<Self> {
        let coordinator = cx.new(|cx| Self {
            windows,
            host,
            runner,
            ownership: DeviceOwnership::default(),
            devices: HashMap::new(),
            hidden: HashSet::new(),
            paused: HashSet::new(),
            saved_frames: HashMap::new(),
            errors: HashMap::new(),
            watched: HashMap::new(),
            owners: HashMap::new(),
            access: WindowAccess::Full,
            follow_project: DevicesPanelSettings::get_global(cx).follow_project,
            generation: Arc::new(AtomicU64::new(0)),
            pending: None,
            _settings: cx.observe_global::<SettingsStore>(|this: &mut Self, cx| {
                let follow_project = DevicesPanelSettings::get_global(cx).follow_project;
                if follow_project != this.follow_project {
                    this.follow_project = follow_project;
                    this.schedule_sync(cx);
                }
            }),
        });
        cx.set_global(GlobalCoordinator(coordinator.clone()));
        coordinator.update(cx, |coordinator, cx| coordinator.refresh_access(cx));
        coordinator
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalCoordinator>()
            .map(|global| global.0.clone())
    }

    /// `workspace` booted, ran or showed `device`, so the device now shows
    /// whenever that project, or another that used it, is on screen.
    pub fn record(
        &mut self,
        device: &Device,
        workspace: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = WindowTarget::for_device(device) else {
            return;
        };
        // Watching starts here rather than when the panel is built: by the time
        // anyone clicks a device, its workspace has joined its window.
        if let Some(multi_workspace) = workspace
            .read(cx)
            .multi_workspace()
            .and_then(WeakEntity::upgrade)
        {
            self.watch(&multi_workspace, cx);
        }
        let serial = (device.kind == DeviceKind::AndroidEmulator)
            .then(|| device.serial.clone())
            .flatten();
        let owner = owner_id(workspace.entity_id());
        self.owners.insert(
            owner,
            Owner {
                workspace: workspace.downgrade(),
                name: project_name(workspace, cx),
            },
        );
        self.devices
            .insert(device.key.clone(), Tracked { target, serial });
        self.ownership.record(device.key.clone(), owner);
        self.schedule_sync(cx);
    }

    /// The device is shut down; its window is gone with it.
    pub fn forget(&mut self, device: &DeviceKey, cx: &mut Context<Self>) {
        if self.devices.remove(device).is_none() {
            return;
        }
        self.ownership.forget(device);
        self.hidden.remove(device);
        self.paused.remove(device);
        self.saved_frames.remove(device);
        self.errors.remove(device);
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_hidden(&self, device: &DeviceKey) -> bool {
        self.hidden.contains(device)
    }

    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    #[cfg(test)]
    pub fn error(&self, device: &DeviceKey) -> Option<&WindowError> {
        self.errors.get(device)
    }

    /// The line under a device's row: why its window was left alone, or
    /// whose project it waits for. The flag marks a problem.
    pub fn status(&self, device: &DeviceKey) -> Option<(String, bool)> {
        if let Some(error) = self.errors.get(device) {
            return Some((error.message().shown().to_string(), true));
        }
        if !self.hidden.contains(device) {
            return None;
        }
        let owner = self
            .ownership
            .owner_of(device)
            .and_then(|owner| self.owners.get(&owner))
            .map(|owner| &owner.name);
        Some(match owner {
            Some(name) => (tr!("Hidden — belongs to {name}", name), false),
            None => (t("Hidden").to_string(), false),
        })
    }

    /// Only once a device follows a project: before that nobody needs it.
    pub fn needs_access(&self) -> bool {
        self.follow_project && self.access == WindowAccess::ProcessOnly && !self.devices.is_empty()
    }

    pub fn request_access(&self) {
        self.windows.request_access();
    }

    pub fn refresh_access(&mut self, cx: &mut Context<Self>) {
        let windows = self.windows.clone();
        cx.spawn(async move |this, cx| {
            let access = cx.background_spawn(async move { windows.access() }).await;
            this.update(cx, |this, cx| this.set_access(access, cx))
                .log_err();
        })
        .detach();
    }

    fn set_access(&mut self, access: WindowAccess, cx: &mut Context<Self>) {
        if access != self.access {
            self.access = access;
            cx.notify();
        }
    }

    fn watch(&mut self, multi_workspace: &Entity<MultiWorkspace>, cx: &mut Context<Self>) {
        let id = multi_workspace.entity_id();
        if self.watched.contains_key(&id) {
            return;
        }
        let subscription = cx.subscribe(multi_workspace, |this, _, event, cx| match event {
            MultiWorkspaceEvent::ActiveWorkspaceChanged { .. } => this.schedule_sync(cx),
            MultiWorkspaceEvent::WorkspaceRemoved(workspace_id) => {
                // A closed project's devices belong to nobody, and nobody
                // would bring them back, so they come back now.
                let owner = owner_id(*workspace_id);
                this.ownership.release_owner(owner);
                this.owners.remove(&owner);
                this.schedule_sync(cx);
            }
            MultiWorkspaceEvent::WorkspaceAdded(_) | MultiWorkspaceEvent::ProjectGroupsChanged => {}
        });
        // Closing a whole window drops its projects without a removal event;
        // the next sync finds their owners gone and lets their devices go.
        let released = cx.observe_release(multi_workspace, |this, _, cx| this.schedule_sync(cx));
        self.watched.insert(
            id,
            Watched {
                multi_workspace: multi_workspace.downgrade(),
                _subscriptions: [subscription, released],
            },
        );
    }

    /// Each sync waits for the one before it instead of cancelling it: a
    /// window hidden by cancelled work would never be recorded, and so never
    /// shown again.
    fn schedule_sync(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let previous = self.pending.take();
        let counter = self.generation.clone();
        let windows = self.windows.clone();
        let host = self.host.clone();
        let runner = self.runner.clone();
        self.pending = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let planned = this.update(cx, |this, cx| {
                (counter.load(Ordering::SeqCst) == generation).then(|| this.plan_work(cx))
            });
            let Ok(Some(work)) = planned else {
                return;
            };
            if work.is_empty() {
                return;
            }
            let outcomes = cx
                .background_spawn(async move {
                    run_work(work, &*windows, &*host, &*runner, &counter, generation).await
                })
                .await;
            this.update(cx, |this, cx| {
                let (access, outcomes) = outcomes;
                this.set_access(access, cx);
                this.apply(outcomes, cx);
            })
            .log_err();
        }));
    }

    fn plan_work(&mut self, cx: &App) -> Work {
        self.watched
            .retain(|_, watched| watched.multi_workspace.upgrade().is_some());
        self.release_gone_owners(cx);
        let visible: HashSet<OwnerId> = self
            .watched
            .values()
            .filter_map(|watched| watched.multi_workspace.upgrade())
            .map(|multi_workspace| owner_id(multi_workspace.read(cx).workspace().entity_id()))
            .collect();
        let pause = DevicesPanelSettings::get_global(cx).pause_hidden_emulators;
        let mut work = Work::default();
        if self.follow_project {
            for key in self.ownership.plan_switch(&visible).hide {
                let Some(tracked) = self.devices.get(&key) else {
                    continue;
                };
                if self.hidden.contains(&key) {
                    continue;
                }
                work.hide.push(HideStep {
                    pause: tracked.serial.clone().filter(|_| pause),
                    target: tracked.target.clone(),
                    key,
                });
            }
        }
        // Hidden devices whose project is on screen again, that nobody owns
        // any more, or all of them once the setting is off.
        let mut to_show: Vec<&DeviceKey> = self
            .hidden
            .iter()
            .filter(|key| {
                !self.follow_project
                    || self.ownership.owner_of(key).is_none()
                    || self.ownership.is_owned_by_any(key, &visible)
            })
            .collect();
        to_show.sort();
        for key in to_show {
            let Some(tracked) = self.devices.get(key) else {
                continue;
            };
            work.show.push(ShowStep {
                key: key.clone(),
                target: tracked.target.clone(),
                frame: self.saved_frames.get(key).copied(),
                resume: tracked.serial.clone().filter(|_| self.paused.contains(key)),
            });
        }
        work
    }

    /// A project whose workspace, or whole window, is gone will never be on
    /// screen again: its devices belong to nobody, so they are shown.
    fn release_gone_owners(&mut self, cx: &App) {
        let gone: Vec<OwnerId> = self
            .owners
            .iter()
            .filter(|(_, owner)| {
                owner
                    .workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).multi_workspace()?.upgrade())
                    .is_none()
            })
            .map(|(id, _)| *id)
            .collect();
        for owner in gone {
            self.ownership.release_owner(owner);
            self.owners.remove(&owner);
        }
    }

    fn apply(&mut self, outcomes: Vec<Outcome>, cx: &mut Context<Self>) {
        for outcome in outcomes {
            // Forgotten (shut down) while this work was running: its window is
            // gone, and recording it would leave a hidden device nobody has.
            if !self.devices.contains_key(outcome.key()) {
                continue;
            }
            let (key, error) = match outcome {
                Outcome::Hidden {
                    key,
                    result: Ok(frame),
                    paused,
                } => {
                    self.hidden.insert(key.clone());
                    if paused {
                        self.paused.insert(key.clone());
                    }
                    if let Some(frame) = frame {
                        self.saved_frames.insert(key.clone(), frame);
                    }
                    (key, None)
                }
                Outcome::Shown {
                    key,
                    result: Ok(()) | Err(WindowError::NotFound),
                    resumed,
                } => {
                    self.hidden.remove(&key);
                    self.saved_frames.remove(&key);
                    if resumed {
                        self.paused.remove(&key);
                        (key, None)
                    } else {
                        // Kept as paused, so the next show tries again.
                        (
                            key,
                            Some(WindowError::Failed(
                                mark("the emulator could not be resumed and is still paused")
                                    .into(),
                            )),
                        )
                    }
                }
                // Nothing on screen to hide: an emulator inside Android Studio,
                // or a window still opening.
                Outcome::Hidden {
                    key,
                    result: Err(WindowError::NotFound),
                    ..
                } => (key, None),
                Outcome::Hidden {
                    key,
                    result: Err(error),
                    ..
                }
                | Outcome::Shown {
                    key,
                    result: Err(error),
                    ..
                } => {
                    log::warn!("device window {key:?}: {error}");
                    (key, Some(error))
                }
            };
            match error {
                Some(error) => self.errors.insert(key, error),
                None => self.errors.remove(&key),
            };
        }
        cx.notify();
    }
}

fn owner_id(workspace_id: EntityId) -> OwnerId {
    OwnerId(workspace_id.as_u64())
}

fn project_name(workspace: &Entity<Workspace>, cx: &App) -> SharedString {
    workspace
        .read(cx)
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| SharedString::from(worktree.read(cx).root_name_str().to_string()))
        .unwrap_or_else(|| SharedString::from(t("another project")))
}

impl crate::DevicesPanel {
    /// This panel's project used the device: its window now follows the project.
    pub(crate) fn claim_device(&self, key: &DeviceKey, cx: &mut App) {
        let (Some(coordinator), Some(workspace), Some(device)) = (
            DeviceWindowCoordinator::global(cx),
            self.workspace.upgrade(),
            self.find_device(key).cloned(),
        ) else {
            return;
        };
        coordinator.update(cx, |coordinator, cx| {
            coordinator.record(&device, &workspace, cx)
        });
    }

    pub(crate) fn window_status(&self, key: &DeviceKey, cx: &App) -> Option<(String, bool)> {
        DeviceWindowCoordinator::global(cx)?.read(cx).status(key)
    }

    pub(crate) fn hidden_device_count(&self, cx: &App) -> usize {
        DeviceWindowCoordinator::global(cx)
            .map(|coordinator| coordinator.read(cx).hidden_count())
            .unwrap_or(0)
    }

    pub(crate) fn needs_window_access(&self, cx: &App) -> bool {
        DeviceWindowCoordinator::global(cx)
            .is_some_and(|coordinator| coordinator.read(cx).needs_access())
    }

    pub(crate) fn request_window_access(&self, cx: &mut App) {
        if let Some(coordinator) = DeviceWindowCoordinator::global(cx) {
            coordinator.read(cx).request_access();
        }
    }

    pub(crate) fn refresh_window_access(&self, cx: &mut App) {
        if let Some(coordinator) = DeviceWindowCoordinator::global(cx) {
            coordinator.update(cx, |coordinator, cx| coordinator.refresh_access(cx));
        }
    }

    pub(crate) fn forget_stopped_devices(&self, cx: &mut App) {
        let stopped: Vec<DeviceKey> = self
            .all_devices()
            .filter(|device| device.state == DeviceState::Shutdown)
            .map(|device| device.key.clone())
            .collect();
        if let Some(access) = AgentDeviceAccess::global(cx) {
            access.update(cx, |access, _| access.forget_boots(&stopped));
        }
        let Some(coordinator) = DeviceWindowCoordinator::global(cx) else {
            return;
        };
        coordinator.update(cx, |coordinator, cx| {
            for key in &stopped {
                coordinator.forget(key, cx);
            }
        });
    }
}
