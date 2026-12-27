//! A project's connection to one machine it runs things on.
//!
//! The project stays local: its files, git and editor never move. What the
//! session holds is a second, hidden project on the other machine whose
//! worktrees are copies of this project's, so that terminals and tasks started
//! there run against the same code. Sessions open when something first needs
//! the machine and close once nothing has used them for a while.

use i18n::Message;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::mpsc::{UnboundedSender, unbounded},
    future::Shared,
};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, Task};
use project::{Project, Worktree};
use remote::{RelayConnectionOptions, RemoteClient};
use sha2::{Digest as _, Sha256};
use util::paths::PathStyle;

use crate::{
    host_directory::HostDirectory, host_process::HostProcesses, mirror_sync::MirrorSync,
    port_forward::PortForwards,
};

/// How long a session nothing uses stays connected, so that running one task
/// after another does not reconnect each time.
pub const IDLE_DISCONNECT: Duration = Duration::from_secs(10 * 60);

/// Why a machine could not be used, named so the person can act on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("no Zode named \"{0}\" is on this account")]
    Unknown(String),
    #[error("{0} is not paired with this Zode; pair it from Open a Zode on Your Account…")]
    NotPaired(String),
    #[error("{0} is offline")]
    Offline(String),
    #[error(
        "this Zode has no installation identifier yet, so its copies on other machines cannot be named; try again once it has finished starting"
    )]
    NoInstallation,
    #[error("could not use {host}: {reason}")]
    Failed { host: String, reason: String },
}

/// The name of the directory a worktree's copy lives in on the other machine:
/// the same for the same worktree of the same installation, and different for
/// two installations that happen to share a path.
pub fn mirror_id(installation_id: &str, worktree_root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(installation_id.as_bytes());
    hasher.update([0]);
    hasher.update(worktree_root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// One worktree of the local project and its copy on the other machine.
pub struct MirrorWorktree {
    pub mirror_id: String,
    pub local_worktree: project::WorktreeId,
    pub local_root: Arc<Path>,
    pub sync: Entity<MirrorSync>,
    /// The copy's root, as the other machine writes paths.
    pub remote_root: PathBuf,
    pub remote_worktree: Entity<Worktree>,
}

struct AddingMirror {
    worktree: project::WorktreeId,
    task: Shared<Task<Result<(), Arc<anyhow::Error>>>>,
}

pub struct ExecutionSession {
    host_name: String,
    client: Entity<RemoteClient>,
    project: Entity<Project>,
    processes: Entity<HostProcesses>,
    forwards: Entity<PortForwards>,
    mirrors: Vec<MirrorWorktree>,
    key: SessionKey,
    idle: Duration,
    installation_id: String,
    local_fs: Arc<dyn fs::Fs>,
    /// Copies of worktrees added to the project after the session opened,
    /// which a sync waits for. One that failed stays until the next sync, which
    /// says so rather than reporting a worktree as copied that is not, and
    /// then tries it again.
    adding_mirrors: Vec<AddingMirror>,
    local_project: gpui::WeakEntity<Project>,
    leases: usize,
    lease_events: UnboundedSender<()>,
    idle_disconnect: Option<Task<()>>,
    _watch_leases: Task<()>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl ExecutionSession {
    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    pub fn client(&self) -> &Entity<RemoteClient> {
        &self.client
    }

    /// The hidden project on the other machine whose worktrees are the copies.
    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// Processes on the other machine whose streams come here.
    pub fn processes(&self) -> &Entity<HostProcesses> {
        &self.processes
    }

    /// The port here that reaches `remote_port` on the other machine. Forwards
    /// last as long as the session.
    pub fn forward_port(&self, remote_port: u16, cx: &mut App) -> Task<Result<u16>> {
        self.forwards
            .update(cx, |forwards, cx| forwards.forward(remote_port, cx))
    }

    pub fn path_style(&self, cx: &App) -> PathStyle {
        self.client.read(cx).path_style()
    }

    pub fn mirrors(&self) -> &[MirrorWorktree] {
        &self.mirrors
    }

    /// The copy holding `local_path`, if the path is inside a worktree.
    pub fn mirror_for(&self, local_path: &Path) -> Option<&MirrorWorktree> {
        self.mirrors
            .iter()
            .filter(|mirror| local_path.starts_with(&mirror.local_root))
            .max_by_key(|mirror| mirror.local_root.components().count())
    }

    /// Completes once every file saved before the call is in the copies.
    pub fn ensure_synced(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.retry_failed_mirrors(cx);
        let adding = self
            .adding_mirrors
            .iter()
            .map(|adding| adding.task.clone())
            .collect::<Vec<_>>();
        let syncs = self
            .mirrors
            .iter()
            .map(|mirror| mirror.sync.update(cx, |sync, cx| sync.ensure_synced(cx)))
            .collect::<Vec<_>>();
        let session = self.key.clone();
        let hosts = ExecutionHosts::try_global(cx);
        cx.spawn(async move |_, cx| {
            // Every part runs to its end even when another failed, so one
            // copy that cannot be made does not hold the others back.
            let mut first_error = None;
            for adding in adding {
                if let Err(error) = adding.await {
                    first_error.get_or_insert_with(|| anyhow::anyhow!(Message::of(&error)));
                }
            }
            for sync in syncs {
                if let Err(error) = sync.await {
                    first_error.get_or_insert(error);
                }
            }
            // Copies added meanwhile are synced too.
            let added = cx.update(|cx| {
                let session = hosts?.read(cx).ready_session(&session)?;
                Some(session.update(cx, |session, cx| {
                    session
                        .mirrors
                        .iter()
                        .map(|mirror| mirror.sync.update(cx, |sync, cx| sync.ensure_synced(cx)))
                        .collect::<Vec<_>>()
                }))
            });
            for sync in added.unwrap_or_default() {
                if let Err(error) = sync.await {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        })
    }

    /// Makes again the copies that could not be made, so that one failure does
    /// not fail every sync for as long as the session lives.
    fn retry_failed_mirrors(&mut self, cx: &mut Context<Self>) {
        let Some(local_project) = self.local_project.upgrade() else {
            return;
        };
        let has_failed = |adding: &AddingMirror| matches!(adding.task.peek(), Some(Err(_)));
        let failed = self
            .adding_mirrors
            .iter()
            .filter(|adding| has_failed(adding))
            .map(|adding| adding.worktree)
            .collect::<Vec<_>>();
        self.adding_mirrors.retain(|adding| !has_failed(adding));
        for worktree_id in failed {
            self.worktree_added(&local_project, worktree_id, cx);
        }
    }

    /// Brings the copies in line with the project's worktrees, for changes
    /// made before this session was listening to the project.
    fn reconcile_worktrees(&mut self, local_project: &Entity<Project>, cx: &mut Context<Self>) {
        let current = local_project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).id())
            .collect::<Vec<_>>();
        self.mirrors
            .retain(|mirror| current.contains(&mirror.local_worktree));
        for worktree_id in current {
            self.worktree_added(local_project, worktree_id, cx);
        }
        cx.notify();
    }

    fn worktree_added(
        &mut self,
        local_project: &Entity<Project>,
        worktree_id: project::WorktreeId,
        cx: &mut Context<Self>,
    ) {
        let Some(local_worktree) = local_project
            .read(cx)
            .worktree_for_id(worktree_id, cx)
            .filter(|worktree| worktree.read(cx).is_visible())
        else {
            return;
        };
        if self
            .mirrors
            .iter()
            .any(|mirror| mirror.local_worktree == worktree_id)
            || self
                .adding_mirrors
                .iter()
                .any(|adding| adding.worktree == worktree_id && adding.task.peek().is_none())
        {
            return;
        }
        let opening = open_mirror(
            local_worktree,
            self.project.clone(),
            self.client.read(cx).proto_client(),
            self.local_fs.clone(),
            self.installation_id.clone(),
            cx,
        );
        let local_project = local_project.downgrade();
        let adding = cx
            .spawn(async move |session, cx| {
                let mirror = opening.await.map_err(Arc::new)?;
                session
                    .update(cx, |session, cx| {
                        // Removed while its copy was being made.
                        let still_open = local_project.upgrade().is_some_and(|project| {
                            project.read(cx).worktree_for_id(worktree_id, cx).is_some()
                        });
                        if still_open {
                            session.mirrors.push(mirror);
                            cx.notify();
                        }
                    })
                    .ok();
                Ok(())
            })
            .shared();
        self.adding_mirrors
            .retain(|adding| !matches!(adding.task.peek(), Some(Ok(()))));
        self.adding_mirrors.push(AddingMirror {
            worktree: worktree_id,
            task: adding,
        });
    }

    /// Keeps the session connected for as long as the lease lives.
    pub fn lease(&mut self) -> SessionLease {
        self.leases += 1;
        self.idle_disconnect = None;
        SessionLease {
            released: self.lease_events.clone(),
        }
    }

    fn lease_released(&mut self, cx: &mut Context<Self>) {
        self.leases = self.leases.saturating_sub(1);
        if self.leases == 0 {
            self.schedule_idle_disconnect(cx);
        }
    }

    fn schedule_idle_disconnect(&mut self, cx: &mut Context<Self>) {
        let idle = self.idle;
        self.idle_disconnect = Some(cx.spawn(async move |session, cx| {
            cx.background_executor().timer(idle).await;
            session.update(cx, |session, cx| session.end(cx)).ok();
        }));
    }

    /// Forgets this session, so the next use connects again. Only this one: a
    /// newer session under the same key is left alone.
    fn end(&mut self, cx: &mut Context<Self>) {
        let (key, this) = (self.key.clone(), cx.entity_id());
        if let Some(hosts) = ExecutionHosts::try_global(cx) {
            hosts.update(cx, |hosts, cx| {
                if hosts
                    .ready_session(&key)
                    .is_some_and(|session| session.entity_id() == this)
                {
                    hosts.sessions.remove(&key);
                    cx.notify();
                }
            });
        }
    }
}

/// Held by whatever runs on the other machine; the last one dropped starts the
/// countdown to disconnecting.
pub struct SessionLease {
    released: UnboundedSender<()>,
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        // A closed channel means the session is already gone.
        self.released.unbounded_send(()).ok();
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct SessionKey {
    project: EntityId,
    host_name: String,
}

type StartingSession = Shared<Task<Result<Entity<ExecutionSession>, HostError>>>;

pub struct ExecutionHosts {
    directory: Rc<dyn HostDirectory>,
    /// Stands in for this installation's identifier where there is none to read.
    installation_id: Option<String>,
    idle: Duration,
    sessions: HashMap<SessionKey, StartingSession>,
    /// Projects whose release is already watched, so that connecting again
    /// does not add another watcher.
    watched_projects: HashSet<EntityId>,
    paired_host_names: Vec<String>,
    _refresh_hosts: Option<Task<()>>,
    projects: Vec<gpui::WeakEntity<Project>>,
}

struct GlobalExecutionHosts(Entity<ExecutionHosts>);

impl Global for GlobalExecutionHosts {}

impl ExecutionHosts {
    pub fn set_global(
        directory: Rc<dyn HostDirectory>,
        installation_id: Option<String>,
        idle: Duration,
        cx: &mut App,
    ) -> Entity<Self> {
        let hosts = cx.new(|_| Self {
            directory,
            installation_id,
            idle,
            sessions: HashMap::default(),
            watched_projects: HashSet::default(),
            paired_host_names: Vec::new(),
            _refresh_hosts: None,
            projects: Vec::new(),
        });
        cx.set_global(GlobalExecutionHosts(hosts.clone()));
        hosts
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalExecutionHosts>()
            .map(|global| global.0.clone())
    }

    fn ready_session(&self, key: &SessionKey) -> Option<Entity<ExecutionSession>> {
        self.sessions.get(key)?.peek()?.as_ref().ok().cloned()
    }

    /// Makes `project` findable by its worktrees, for language servers, which
    /// start knowing only the worktree they serve.
    pub fn register_project(&mut self, project: &Entity<Project>) {
        self.projects.retain(|project| project.upgrade().is_some());
        if !self
            .projects
            .iter()
            .any(|known| known == &project.downgrade())
        {
            self.projects.push(project.downgrade());
        }
    }

    /// The open project one of whose worktrees is `worktree_root`.
    pub fn project_for_worktree(&self, worktree_root: &Path, cx: &App) -> Option<Entity<Project>> {
        self.projects
            .iter()
            .filter_map(|project| project.upgrade())
            .find(|project| {
                project
                    .read(cx)
                    .visible_worktrees(cx)
                    .any(|worktree| worktree.read(cx).abs_path().as_ref() == worktree_root)
            })
    }

    /// The other Zodes this one is paired with, as of the last
    /// [`Self::refresh_paired_hosts`], for menus that cannot wait for the relay.
    pub fn paired_host_names(&self) -> &[String] {
        &self.paired_host_names
    }

    pub fn refresh_paired_hosts(&mut self, cx: &mut Context<Self>) {
        let listing = self.directory.hosts(cx);
        self._refresh_hosts = Some(cx.spawn(async move |this, cx| {
            // Signed out, or the relay unreachable: the menus keep what they had.
            let Ok(hosts) = listing.await else {
                return;
            };
            let mut names = hosts
                .into_iter()
                .filter(|host| host.paired)
                .map(|host| host.name)
                .collect::<Vec<_>>();
            names.sort();
            names.dedup();
            this.update(cx, |this, cx| {
                this.paired_host_names = names;
                cx.notify();
            })
            .ok();
        }));
    }

    /// The sessions of `project` that are connected.
    pub fn sessions_for(&self, project: &Entity<Project>) -> Vec<Entity<ExecutionSession>> {
        let project_id = project.entity_id();
        self.sessions
            .iter()
            .filter(|(key, _)| key.project == project_id)
            .filter_map(|(_, starting)| starting.peek()?.as_ref().ok().cloned())
            .collect()
    }

    /// Whether a session to `host_name` is open or opening for `project`.
    pub fn has_session(&self, project: &Entity<Project>, host_name: &str) -> bool {
        self.sessions.contains_key(&SessionKey {
            project: project.entity_id(),
            host_name: host_name.to_string(),
        })
    }

    /// The session to `host_name` for `project`, connecting if there is none.
    /// Callers asking at once share one connection attempt; a failed attempt is
    /// forgotten, so the next ask tries again.
    pub fn session(
        &mut self,
        project: &Entity<Project>,
        host_name: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<ExecutionSession>, HostError>> {
        let key = SessionKey {
            project: project.entity_id(),
            host_name: host_name.to_string(),
        };
        if let Some(existing) = self.sessions.get(&key) {
            return cx.background_spawn(existing.clone());
        }
        if self.watched_projects.insert(key.project) {
            let project_id = key.project;
            cx.observe_release(project, move |hosts, _, cx| {
                hosts.sessions.retain(|key, _| key.project != project_id);
                hosts.watched_projects.remove(&project_id);
                cx.notify();
            })
            .detach();
        }

        let starting = self.start_session(project.clone(), key.clone(), cx);
        let shared = cx
            .spawn({
                let key = key.clone();
                async move |hosts, cx| {
                    let result = starting.await;
                    hosts
                        .update(cx, |hosts, cx| {
                            if result.is_err() {
                                hosts.sessions.remove(&key);
                            }
                            cx.notify();
                        })
                        .ok();
                    result
                }
            })
            .shared();
        self.sessions.insert(key, shared.clone());
        cx.background_spawn(shared)
    }

    fn start_session(
        &self,
        local_project: Entity<Project>,
        key: SessionKey,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<ExecutionSession>, HostError>> {
        let directory = self.directory.clone();
        let installation_id = self.installation_id.clone();
        let idle = self.idle;
        let host_name = key.host_name.clone();
        let listing = directory.hosts(cx);
        cx.spawn(async move |_, cx| {
            let failed = |error: anyhow::Error| HostError::Failed {
                host: host_name.clone(),
                reason: format!("{error:#}"),
            };
            // Copies are named by this id, so a stand-in shared by every
            // installation that has none could make two of them write into one.
            let installation_id = match installation_id {
                Some(id) => id,
                None => cx
                    .update(|cx| {
                        local_project
                            .read(cx)
                            .client()
                            .telemetry()
                            .installation_id()
                            .map(|id| id.to_string())
                    })
                    .ok_or(HostError::NoInstallation)?,
            };
            let hosts = listing.await.map_err(failed)?;
            let candidates = hosts
                .into_iter()
                .filter(|host| host.name == host_name)
                .collect::<Vec<_>>();
            let Some(host) = candidates
                .iter()
                .find(|host| host.paired && host.online)
                .or_else(|| candidates.iter().find(|host| host.paired))
                .or_else(|| candidates.first())
                .cloned()
            else {
                return Err(HostError::Unknown(host_name));
            };
            if !host.paired {
                return Err(HostError::NotPaired(host_name));
            }
            if !host.online {
                return Err(HostError::Offline(host_name));
            }
            let client = cx
                .update(|cx| {
                    directory.connect(
                        RelayConnectionOptions {
                            host_device_id: host.device_id.clone(),
                            host_name: host.name.clone(),
                        },
                        cx,
                    )
                })
                .await
                .map_err(failed)?;
            open_session(
                local_project,
                client,
                host_name.clone(),
                installation_id,
                idle,
                key,
                cx,
            )
            .await
            .map_err(failed)
        })
    }
}

async fn open_session(
    local_project: Entity<Project>,
    client: Entity<RemoteClient>,
    host_name: String,
    installation_id: String,
    idle: Duration,
    key: SessionKey,
    cx: &mut AsyncApp,
) -> Result<Entity<ExecutionSession>> {
    let (hidden_project, local_roots) = cx.update(|cx| {
        let local = local_project.read(cx);
        let node = local
            .node_runtime()
            .cloned()
            .unwrap_or_else(node_runtime::NodeRuntime::unavailable);
        let (client_handle, user_store, languages, fs) = (
            local.client(),
            local.user_store(),
            local.languages().clone(),
            local.fs().clone(),
        );
        let roots = local.visible_worktrees(cx).collect::<Vec<_>>();
        let hidden = Project::remote(
            client.clone(),
            client_handle,
            node,
            user_store,
            languages,
            fs,
            false,
            cx,
        );
        (hidden, roots)
    });

    let (proto_client, local_fs) = cx.update(|cx| {
        (
            client.read(cx).proto_client(),
            local_project.read(cx).fs().clone(),
        )
    });
    let mut mirrors = Vec::with_capacity(local_roots.len());
    for local_worktree in local_roots {
        let opening = cx.update(|cx| {
            open_mirror(
                local_worktree,
                hidden_project.clone(),
                proto_client.clone(),
                local_fs.clone(),
                installation_id.clone(),
                cx,
            )
        });
        mirrors.push(opening.await?);
    }

    let processes = cx.new(|cx| HostProcesses::new(proto_client.clone(), cx));
    let forwards = cx.new(|_| PortForwards::new(processes.clone()));
    Ok(cx.new(|cx: &mut Context<ExecutionSession>| {
        let (lease_events, mut released) = unbounded::<()>();
        let watch_leases = cx.spawn(async move |session, cx| {
            while released.next().await.is_some() {
                if session
                    .update(cx, |session: &mut ExecutionSession, cx| {
                        session.lease_released(cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let subscriptions = vec![
            cx.subscribe(&local_project, |session, project, event, cx| match event {
                project::Event::WorktreeAdded(worktree_id) => {
                    session.worktree_added(&project, *worktree_id, cx)
                }
                project::Event::WorktreeRemoved(worktree_id) => {
                    session
                        .mirrors
                        .retain(|mirror| mirror.local_worktree != *worktree_id);
                    cx.notify();
                }
                _ => {}
            }),
            // A connection that is gone does not come back: the next use opens a new one.
            cx.subscribe(&client, |session, _, event, cx| {
                if matches!(event, remote::RemoteClientEvent::Disconnected { .. }) {
                    session.end(cx);
                }
            }),
        ];
        let mut session = ExecutionSession {
            host_name,
            client,
            project: hidden_project,
            processes,
            forwards,
            mirrors,
            key,
            idle,
            installation_id,
            local_fs,
            adding_mirrors: Vec::new(),
            local_project: local_project.downgrade(),
            leases: 0,
            lease_events,
            idle_disconnect: None,
            _watch_leases: watch_leases,
            _subscriptions: subscriptions,
        };
        // Worktrees may have come or gone while the copies were being made.
        session.reconcile_worktrees(&local_project, cx);
        // Nothing may have leased it yet; it must not stay connected forever.
        session.schedule_idle_disconnect(cx);
        // The first copy starts now, so the first build waits less for it.
        session.ensure_synced(cx).detach_and_log_err(cx);
        session
    }))
}

/// Prepares the copy of one local worktree on the other machine and the sync
/// that keeps it current.
fn open_mirror(
    local_worktree: Entity<Worktree>,
    hidden_project: Entity<Project>,
    proto_client: rpc::AnyProtoClient,
    local_fs: Arc<dyn fs::Fs>,
    installation_id: String,
    cx: &mut App,
) -> Task<Result<MirrorWorktree>> {
    let (local_root, local_worktree_id) = {
        let worktree = local_worktree.read(cx);
        (worktree.abs_path(), worktree.id())
    };
    cx.spawn(async move |cx| {
        let mirror_id = mirror_id(&installation_id, &local_root);
        let response = proto_client
            .request(proto::ResolveExecutionMirror {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: mirror_id.clone(),
            })
            .await
            .with_context(|| format!("preparing a copy of {}", local_root.display()))?;
        let remote_root = PathBuf::from(response.path);
        let (remote_worktree, _) = hidden_project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(&remote_root, true, cx)
            })
            .await
            .with_context(|| format!("opening the copy of {}", local_root.display()))?;
        let sync = cx.new(|cx| {
            MirrorSync::new(
                mirror_id.clone(),
                local_worktree,
                local_fs,
                proto_client,
                cx,
            )
        });
        Ok(MirrorWorktree {
            mirror_id,
            local_worktree: local_worktree_id,
            local_root,
            sync,
            remote_root,
            remote_worktree,
        })
    })
}

#[cfg(test)]
#[path = "execution_session_tests.rs"]
mod tests;
