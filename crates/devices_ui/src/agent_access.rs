//! Which simulator or emulator each agent tab may use: those its project booted
//! from the Devices panel, and those the user allowed it when asked, until the
//! user takes one away. The panel reads here who is using what.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use devices::{DeviceKey, HostSystem, ToolRunner, VirtualDevice};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::Shared;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, Global, PromptButton,
    PromptLevel, SharedString, Subscription, Task, WeakEntity,
};
use i18n::{t, tr};
use util::ResultExt as _;
use workspace::{AgentDeviceTab, Workspace};

/// Resolves once the tab may no longer use the device.
pub(crate) type Revoked = Shared<oneshot::Receiver<()>>;

/// The first answer is what Return gives, and the last has the keyboard's
/// focus, which Space presses: neither may be the one that allows, since the
/// question can appear while the user is typing.
fn answers() -> [PromptButton; 3] {
    [
        PromptButton::new(t("Don't Allow")),
        PromptButton::new(t("Allow")),
        PromptButton::new(t("Not Now")),
    ]
}

const DONT_ALLOW: usize = 0;
const ALLOW: usize = 1;
const NOT_NOW: usize = 2;

/// How long "Not Now" holds, so that an agent cannot answer it by asking again.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

/// Held by a tab's server: once it is dropped, the tab's devices are let go.
pub(crate) struct TabLease;

pub(crate) struct DeviceUse {
    pub tab: u64,
    pub key: DeviceKey,
    pub agent: SharedString,
    pub device: SharedString,
    pub project: EntityId,
    pub project_name: SharedString,
}

pub(crate) enum Decision {
    Allowed(Revoked),
    /// The user is being asked; [`AgentDeviceAccess::answered_for`] says how it
    /// ended.
    Ask(Shared<Task<()>>),
}

enum Grant {
    Allowed {
        agent: SharedString,
        device: SharedString,
        /// Dropped to take the device away.
        _revoke: oneshot::Sender<()>,
        revoked: Revoked,
    },
    Refused {
        taken_away: bool,
    },
}

struct Tab {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    name: Rc<dyn Fn(&App) -> SharedString>,
    project: EntityId,
    project_name: SharedString,
    grants: HashMap<DeviceKey, Grant>,
    questions: HashMap<DeviceKey, Shared<Task<()>>>,
    /// Until when each device answered with "Not Now" is not asked about.
    declined: HashMap<DeviceKey, Instant>,
    /// Where each element of the last description of a device's screen is.
    references: HashMap<DeviceKey, HashMap<String, (u32, u32)>>,
    _lease: Subscription,
}

pub(crate) struct AgentDeviceAccess {
    pub host: Arc<dyn HostSystem>,
    pub runner: Arc<dyn ToolRunner>,
    /// The projects that booted each device from their Devices panel.
    booted: HashMap<DeviceKey, HashSet<EntityId>>,
    tabs: BTreeMap<u64, Tab>,
    tabs_opened: u64,
}

struct GlobalAccess(Entity<AgentDeviceAccess>);

impl Global for GlobalAccess {}

fn closed() -> anyhow::Error {
    anyhow!("This agent tab is closed, so its devices are let go.")
}

impl AgentDeviceAccess {
    pub(crate) fn install(
        host: Arc<dyn HostSystem>,
        runner: Arc<dyn ToolRunner>,
        cx: &mut App,
    ) -> Entity<Self> {
        let access = cx.new(|_| Self {
            host,
            runner,
            booted: HashMap::new(),
            tabs: BTreeMap::new(),
            tabs_opened: 0,
        });
        cx.set_global(GlobalAccess(access.clone()));
        access
    }

    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalAccess>()
            .map(|global| global.0.clone())
    }

    /// Reads the tab's workspace, so it must not be called while that is being
    /// updated.
    pub(crate) fn open_tab(
        &mut self,
        tab: AgentDeviceTab,
        lease: &Entity<TabLease>,
        cx: &mut Context<Self>,
    ) -> Result<u64> {
        let workspace = tab.workspace.upgrade().context("The project is closed")?;
        let project = workspace.read(cx).project();
        let (project, project_name) = {
            let id = project.entity_id();
            let project = project.read(cx);
            if !project.is_local() {
                bail!("Devices works with projects on this computer only.");
            }
            let name = project
                .visible_worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).root_name_str().to_string());
            (id, name.unwrap_or_else(|| t("another project").to_string()))
        };
        self.tabs_opened += 1;
        let id = self.tabs_opened;
        let released = cx.observe_release(lease, move |this, _, cx| {
            this.tabs.remove(&id);
            cx.notify();
        });
        self.tabs.insert(
            id,
            Tab {
                window: tab.window,
                workspace: tab.workspace,
                name: tab.name,
                project,
                project_name: project_name.into(),
                grants: HashMap::new(),
                questions: HashMap::new(),
                declined: HashMap::new(),
                references: HashMap::new(),
                _lease: released,
            },
        );
        Ok(id)
    }

    pub(crate) fn workspace_of(&self, tab: u64) -> Result<WeakEntity<Workspace>> {
        Ok(self.tabs.get(&tab).ok_or_else(closed)?.workspace.clone())
    }

    /// Whether `tab` may use `device` now, or what has to happen first. A
    /// device is asked about once per tab, however many calls wait for it.
    pub(crate) fn decide(
        &mut self,
        tab: u64,
        device: &VirtualDevice,
        cx: &mut Context<Self>,
    ) -> Result<Decision> {
        let state = self.tabs.get(&tab).ok_or_else(closed)?;
        let name: SharedString = device.name.clone().into();
        if let Some(grant) = state.grants.get(&device.key) {
            return allowed(grant, &name).map(Decision::Allowed);
        }
        if self.booted_by(&device.key, state.project) {
            let agent = (state.name)(cx);
            return self
                .allow(tab, device.key.clone(), agent, name, cx)
                .map(Decision::Allowed);
        }
        if state.declines(&device.key, cx.background_executor().now()) {
            return Err(declined(&name));
        }
        if let Some(question) = state.questions.get(&device.key) {
            return Ok(Decision::Ask(question.clone()));
        }
        let question = self.ask(tab, device.key.clone(), name, cx)?;
        Ok(Decision::Ask(question))
    }

    fn ask(
        &mut self,
        tab: u64,
        key: DeviceKey,
        device: SharedString,
        cx: &mut Context<Self>,
    ) -> Result<Shared<Task<()>>> {
        let state = self.tabs.get_mut(&tab).ok_or_else(closed)?;
        let window = state.window;
        let agent = (state.name)(cx);
        let title = tr!("Let {agent} use {device}?", agent, device);
        let question = cx
            .spawn({
                let key = key.clone();
                async move |this, cx| {
                    let asked = window.update(cx, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Info,
                            &title,
                            Some(t(
                                "It will be able to see the screen, tap and type on it, install \
                                 this project's apps and read their logs, until you take it away \
                                 in the Devices panel. It cannot erase or shut down the device.",
                            )),
                            &answers(),
                            cx,
                        )
                    });
                    let answer = match asked {
                        Ok(answer) => answer.await.ok(),
                        Err(error) => {
                            log::warn!("could not ask about a device: {error:#}");
                            None
                        }
                    };
                    this.update(cx, |this, cx| {
                        this.answered(tab, key, agent, device, answer, cx)
                    })
                    .log_err();
                }
            })
            .shared();
        state.questions.insert(key, question.clone());
        Ok(question)
    }

    fn answered(
        &mut self,
        tab: u64,
        key: DeviceKey,
        agent: SharedString,
        device: SharedString,
        answer: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.tabs.get_mut(&tab) else {
            return;
        };
        state.questions.remove(&key);
        match answer {
            Some(ALLOW) => {
                self.allow(tab, key, agent, device, cx).log_err();
            }
            Some(DONT_ALLOW) => {
                state
                    .grants
                    .insert(key, Grant::Refused { taken_away: false });
            }
            Some(NOT_NOW) => {
                let until = cx.background_executor().now() + ASK_AGAIN_AFTER;
                state.declined.insert(key, until);
            }
            // No answer: asked again at the next call.
            _ => {}
        }
    }

    /// What came of the question about `device`, for a call that waited on it.
    pub(crate) fn answered_for(
        &self,
        tab: u64,
        device: &VirtualDevice,
        now: Instant,
    ) -> Result<Revoked> {
        let state = self.tabs.get(&tab).ok_or_else(closed)?;
        match state.grants.get(&device.key) {
            Some(grant) => allowed(grant, &device.name),
            None if state.declines(&device.key, now) => Err(declined(&device.name)),
            None => bail!(
                "The user did not allow this agent to use {} for now.",
                device.name
            ),
        }
    }

    fn allow(
        &mut self,
        tab: u64,
        key: DeviceKey,
        agent: SharedString,
        device: SharedString,
        cx: &mut Context<Self>,
    ) -> Result<Revoked> {
        let state = self.tabs.get_mut(&tab).ok_or_else(closed)?;
        let (revoke, revoked) = oneshot::channel();
        let revoked = revoked.shared();
        state.grants.insert(
            key,
            Grant::Allowed {
                agent,
                device,
                _revoke: revoke,
                revoked: revoked.clone(),
            },
        );
        cx.notify();
        Ok(revoked)
    }

    /// The user's one press in the panel: the tab loses the device at once,
    /// with any command of its own that is running, and is not asked again.
    pub(crate) fn take_away(&mut self, tab: u64, key: &DeviceKey, cx: &mut Context<Self>) {
        if let Some(state) = self.tabs.get_mut(&tab) {
            state
                .grants
                .insert(key.clone(), Grant::Refused { taken_away: true });
            state.references.remove(key);
            cx.notify();
        }
    }

    pub(crate) fn uses(&self) -> Vec<DeviceUse> {
        let mut uses = Vec::new();
        for (id, tab) in &self.tabs {
            let mut own: Vec<DeviceUse> = tab
                .grants
                .iter()
                .filter_map(|(key, grant)| match grant {
                    Grant::Allowed { agent, device, .. } => Some(DeviceUse {
                        tab: *id,
                        key: key.clone(),
                        agent: agent.clone(),
                        device: device.clone(),
                        project: tab.project,
                        project_name: tab.project_name.clone(),
                    }),
                    Grant::Refused { .. } => None,
                })
                .collect();
            own.sort_by(|a, b| a.key.cmp(&b.key));
            uses.extend(own);
        }
        uses
    }

    /// How `tab` stands with the device called `key`, for the list of them.
    pub(crate) fn standing(&self, tab: u64, key: &DeviceKey, now: Instant) -> &'static str {
        let Some(state) = self.tabs.get(&tab) else {
            return "not allowed";
        };
        match state.grants.get(key) {
            Some(Grant::Allowed { .. }) => "allowed",
            Some(Grant::Refused { taken_away: true }) => "taken away by the user",
            Some(Grant::Refused { taken_away: false }) => "not allowed by the user",
            None if self.booted_by(key, state.project) => "allowed",
            None if state.declines(key, now) => "not allowed by the user",
            None => "the user is asked at first use",
        }
    }

    fn booted_by(&self, key: &DeviceKey, project: EntityId) -> bool {
        self.booted
            .get(key)
            .is_some_and(|projects| projects.contains(&project))
    }

    pub(crate) fn record_boot(&mut self, key: DeviceKey, project: EntityId) {
        self.booted.entry(key).or_default().insert(project);
    }

    /// A device seen shut down: whoever boots it next decides about it.
    pub(crate) fn forget_boots(&mut self, stopped: &[DeviceKey]) {
        for key in stopped {
            self.booted.remove(key);
        }
    }

    pub(crate) fn set_references(
        &mut self,
        tab: u64,
        key: DeviceKey,
        references: HashMap<String, (u32, u32)>,
    ) {
        if let Some(state) = self.tabs.get_mut(&tab) {
            state.references.insert(key, references);
        }
    }

    /// The screen may have changed, so what was read of it says nothing now.
    pub(crate) fn forget_references(&mut self, tab: u64, key: &DeviceKey) {
        if let Some(state) = self.tabs.get_mut(&tab) {
            state.references.remove(key);
        }
    }

    pub(crate) fn point_of(
        &self,
        tab: u64,
        key: &DeviceKey,
        reference: &str,
    ) -> Option<(u32, u32)> {
        self.tabs
            .get(&tab)?
            .references
            .get(key)?
            .get(reference)
            .copied()
    }
}

impl Tab {
    fn declines(&self, key: &DeviceKey, now: Instant) -> bool {
        self.declined.get(key).is_some_and(|until| now < *until)
    }
}

fn declined(device: &str) -> anyhow::Error {
    anyhow!(
        "The user declined to let this agent use {device} for now. They are not asked again for \
         ten minutes."
    )
}

fn allowed(grant: &Grant, device: &str) -> Result<Revoked> {
    match grant {
        Grant::Allowed { revoked, .. } => Ok(revoked.clone()),
        Grant::Refused { taken_away: true } => {
            bail!("The user took {device} away from this agent.")
        }
        Grant::Refused { taken_away: false } => {
            bail!("The user did not allow this agent to use {device}. Do not ask again.")
        }
    }
}
