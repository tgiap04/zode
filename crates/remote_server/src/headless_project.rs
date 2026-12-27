use anyhow::{Context as _, Result, anyhow};
use client::ProjectId;
use collections::HashMap;
use collections::HashSet;
use language::File;
use lsp::LanguageServerId;

use extension::ExtensionHostProxy;
use extension_host::headless_host::HeadlessExtensionStore;
use fs::Fs;
use futures::FutureExt as _;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, PromptLevel};
use http_client::HttpClient;
use language::{Buffer, BufferEvent, LanguageRegistry, proto::serialize_operation};
use node_runtime::NodeRuntime;
use project::{
    LanguageServerState, LspStore, LspStoreEvent, ManifestTree, PrettierStore, ProjectEnvironment,
    ProjectPath, ToolchainStore, WorktreeId,
    agent_server_store::AgentServerStore,
    agent_session_host::{AgentSessionHost, AgentSessionService},
    buffer_store::{BufferStore, BufferStoreEvent},
    context_server_store::ContextServerStore,
    debugger::{breakpoint_store::BreakpointStore, dap_store::DapStore},
    git_store::GitStore,
    image_store::ImageId,
    lsp_store::log_store::{self, GlobalLogStore, LanguageServerKind, LogKind},
    project_settings::SettingsObserver,
    search::SearchQuery,
    task_store::TaskStore,
    trusted_worktrees::{PathTrust, RemoteHostLocation, TrustedWorktrees},
    worktree_store::{WorktreeIdCounter, WorktreeStore},
};
use rpc::{
    AnyProtoClient, TypedEnvelope,
    proto::{self, REMOTE_SERVER_PEER_ID, REMOTE_SERVER_PROJECT_ID},
};

use settings::initial_server_settings_content;
use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use sysinfo::{ProcessRefreshKind, RefreshKind, System, UpdateKind};
use util::{ResultExt, paths::PathStyle, rel_path::RelPath};
use worktree::Worktree;

use crate::footprint_meters::FootprintMeters;
use crate::headless_terminals::HeadlessTerminals;
use database::install::{DriverEndpoint, DriverInstaller, store};

/// The database drivers installed on this host.
///
/// Resolved against this host's own store and environment, and installed for
/// this host's platform through the same installer the app uses for itself,
/// which checks the manifest's signature and every archive's checksum.
pub(crate) struct HostDatabaseDrivers {
    root: PathBuf,
    http_client: Arc<dyn HttpClient>,
    /// The one installer, and the API it downloads from: the first one a
    /// request named, or any API when that is `None`.
    ///
    /// One for the life of the server, because its in-flight map is what joins
    /// two requests for the same driver into one download. A request naming
    /// another API is refused rather than served from the first or given a new
    /// installer: serving it would quietly ignore the mirror its client was
    /// pointed at, and a second installer would run a second download of the
    /// same driver into the same store.
    installer: OnceLock<(Option<String>, Arc<DriverInstaller>)>,
    /// This server's own `ZODE_API_URL`, the one API it may reach over plain
    /// http.
    own_api_url: Option<String>,
}

impl HostDatabaseDrivers {
    pub(crate) fn new(root: PathBuf, http_client: Arc<dyn HttpClient>) -> Self {
        Self {
            root,
            http_client,
            installer: OnceLock::new(),
            own_api_url: std::env::var("ZODE_API_URL")
                .ok()
                .filter(|url| !url.trim().is_empty()),
        }
    }

    /// Answers with `installer` for every API, in place of one trusting the
    /// key built into this binary.
    #[cfg(test)]
    pub(crate) fn with_installer(root: PathBuf, installer: Arc<DriverInstaller>) -> Self {
        Self {
            root,
            http_client: http_client::FakeHttpClient::with_404_response(),
            installer: OnceLock::from((None, installer)),
            own_api_url: None,
        }
    }

    /// As though this server had been started with `ZODE_API_URL` set to
    /// `api_url`.
    #[cfg(test)]
    pub(crate) fn with_own_api_url(mut self, api_url: &str) -> Self {
        self.own_api_url = Some(api_url.to_string());
        self
    }

    fn installer_for(&self, api_url: &str) -> Result<Arc<DriverInstaller>, String> {
        let (bound_to, installer) = self.installer.get_or_init(|| {
            let installer = DriverInstaller::with_root(
                self.http_client.clone(),
                DriverEndpoint::new(api_url),
                self.root.clone(),
            );
            (Some(api_url.to_string()), Arc::new(installer))
        });
        match bound_to {
            Some(bound_to) if bound_to != api_url => Err(format!(
                "this remote server already downloads drivers from {bound_to} and keeps to it \
                 while it runs; restart the remote server to download from {api_url}"
            )),
            _ => Ok(installer.clone()),
        }
    }

    /// Why `api_url` may not be downloaded from here, if it may not.
    ///
    /// Plain http is what a developer names for a backend on `localhost`, and
    /// `localhost` here is this host, not the client's machine. Only an API
    /// this server was itself started with is trusted to mean the same thing.
    fn refusal_of(&self, api_url: &str) -> Option<String> {
        let is_https = api_url
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
        if is_https || self.own_api_url.as_deref() == Some(api_url) {
            return None;
        }
        Some(format!(
            "`{api_url}` is not https, and a plain-http API is downloaded from only when this \
             remote server was started with ZODE_API_URL set to it: localhost here is this host, \
             not the client's machine"
        ))
    }

    async fn locate(&self, id: &str) -> Option<proto::ensure_database_driver_response::State> {
        let (root, id) = (self.root.clone(), id.to_string());
        // This process's environment: whatever the remote server was started
        // with, not a login shell's.
        let located =
            smol::unblock(move || store::locate_in(&root, &id, |key| std::env::var_os(key))).await;
        located.map(|(executable, location)| installed_answer(executable, location))
    }

    pub(crate) async fn ensure(
        &self,
        id: String,
        install: bool,
        api_url: &str,
    ) -> proto::ensure_database_driver_response::State {
        use proto::ensure_database_driver_response::{Failed, NotInstalled, State};
        // Before the id reaches a path: it came over the wire.
        if !store::is_published(&id) {
            return State::Failed(Failed {
                reason: format!("`{id}` is not a database driver Zode publishes"),
            });
        }
        if let Some(installed) = self.locate(&id).await {
            return installed;
        }
        if !install {
            return State::NotInstalled(NotInstalled {});
        }
        let installer = match self.refusal_of(api_url) {
            Some(reason) => Err(reason),
            None => self.installer_for(api_url),
        };
        let installer = match installer {
            Ok(installer) => installer,
            Err(reason) => return State::Failed(Failed { reason }),
        };
        match installer.install(&id).await {
            Ok(_) => self.locate(&id).await.unwrap_or_else(|| {
                State::Failed(Failed {
                    reason: format!("the `{id}` driver was installed but cannot be found"),
                })
            }),
            Err(error) => State::Failed(Failed {
                reason: format!("{error:#}"),
            }),
        }
    }
}

/// The answer for a driver found at `executable`.
///
/// A path that is not UTF-8 cannot cross the wire intact, and one mangled on
/// the way names a file that does not exist on this host.
pub(crate) fn installed_answer(
    executable: PathBuf,
    location: store::DriverLocation,
) -> proto::ensure_database_driver_response::State {
    use proto::ensure_database_driver_response::{Failed, Installed, State};
    let Some(path) = executable.to_str() else {
        return State::Failed(Failed {
            reason: format!(
                "the driver at {} has a path that is not UTF-8, which cannot be sent to the \
                 client; move it, or name another copy with ZODE_DB_<ID>",
                executable.display()
            ),
        });
    };
    let origin = match location {
        store::DriverLocation::BesideExecutable => proto::DatabaseDriverOrigin::BesideExecutable,
        store::DriverLocation::Store => proto::DatabaseDriverOrigin::Store,
        store::DriverLocation::Manual => proto::DatabaseDriverOrigin::Manual,
        store::DriverLocation::Override => proto::DatabaseDriverOrigin::Override,
    };
    State::Installed(Installed {
        executable: path.to_string(),
        origin: origin as i32,
    })
}

/// How long a kernel that was just started is watched before the client is told
/// that it runs. A Python without `ipykernel` ends well within it. The client sees
/// nothing of the process, and would otherwise wait out its whole time limit for a
/// kernel that is gone.
pub(crate) const KERNEL_EARLY_EXIT_WINDOW: Duration = Duration::from_secs(1);

pub struct HeadlessProject {
    pub fs: Arc<dyn Fs>,
    pub session: AnyProtoClient,
    pub worktree_store: Entity<WorktreeStore>,
    pub buffer_store: Entity<BufferStore>,
    pub lsp_store: Entity<LspStore>,
    pub task_store: Entity<TaskStore>,
    pub dap_store: Entity<DapStore>,
    pub breakpoint_store: Entity<BreakpointStore>,
    pub agent_server_store: Entity<AgentServerStore>,
    pub agent_sessions: Entity<AgentSessionService>,
    pub context_server_store: Entity<ContextServerStore>,
    pub settings_observer: Entity<SettingsObserver>,
    pub next_entry_id: Arc<AtomicUsize>,
    pub languages: Arc<LanguageRegistry>,
    pub extensions: Entity<HeadlessExtensionStore>,
    pub git_store: Entity<GitStore>,
    pub environment: Entity<ProjectEnvironment>,
    pub profiling_collector: gpui::ProfilingCollector,
    // Used mostly to keep alive the toolchain store for RPC handlers.
    // Local variant is used within LSP store, but that's a separate entity.
    pub _toolchain_store: Entity<ToolchainStore>,
    pub kernels: HashMap<String, util::process::Child>,
    /// Set when the server quits: nobody would stop a kernel that is started after
    /// that.
    kernels_stopped: bool,
    pub(crate) terminals: HeadlessTerminals,
    pub(crate) database_drivers: Arc<HostDatabaseDrivers>,
    pub(crate) footprint_meters: Arc<parking_lot::Mutex<FootprintMeters>>,
    pub(crate) execution_mirrors: Arc<crate::execution_mirror::MirrorManifests>,
    pub(crate) host_processes: Arc<crate::host_processes::HostProcesses>,
    /// Set while the listening ports are being read.
    pub(crate) reading_ports: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) execution_mirrors_root: PathBuf,
}

pub struct HeadlessAppState {
    pub session: AnyProtoClient,
    pub fs: Arc<dyn Fs>,
    pub http_client: Arc<dyn HttpClient>,
    pub node_runtime: NodeRuntime,
    pub languages: Arc<LanguageRegistry>,
    pub extension_host_proxy: Arc<ExtensionHostProxy>,
    pub startup_time: Instant,
}

impl HeadlessProject {
    pub fn init(cx: &mut App) {
        settings::init(cx);
        log_store::init(true, cx);
    }

    pub fn new(
        HeadlessAppState {
            session,
            fs,
            http_client,
            node_runtime,
            languages,
            extension_host_proxy: proxy,
            startup_time,
        }: HeadlessAppState,
        init_worktree_trust: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        debug_adapter_extension::init(proxy.clone(), cx);
        languages::init(languages.clone(), fs.clone(), node_runtime.clone(), cx);

        let worktree_store = cx.new(|cx| {
            let mut store = WorktreeStore::local(true, fs.clone(), WorktreeIdCounter::get(cx));
            store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            store
        });

        if init_worktree_trust {
            project::trusted_worktrees::track_worktree_trust(
                worktree_store.clone(),
                None::<RemoteHostLocation>,
                Some((session.clone(), ProjectId(REMOTE_SERVER_PROJECT_ID))),
                None,
                cx,
            );
        }

        let environment =
            cx.new(|cx| ProjectEnvironment::new(None, worktree_store.downgrade(), None, true, cx));
        let manifest_tree = ManifestTree::new(worktree_store.clone(), cx);
        let toolchain_store = cx.new(|cx| {
            ToolchainStore::local(
                languages.clone(),
                worktree_store.clone(),
                environment.clone(),
                manifest_tree.clone(),
                cx,
            )
        });

        let buffer_store = cx.new(|cx| {
            let mut buffer_store = BufferStore::local(worktree_store.clone(), cx);
            buffer_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            buffer_store
        });

        let breakpoint_store = cx.new(|_| {
            let mut breakpoint_store =
                BreakpointStore::local(worktree_store.clone(), buffer_store.clone());
            breakpoint_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone());

            breakpoint_store
        });

        let dap_store = cx.new(|cx| {
            let mut dap_store = DapStore::new_local(
                http_client.clone(),
                node_runtime.clone(),
                fs.clone(),
                environment.clone(),
                toolchain_store.read(cx).as_language_toolchain_store(),
                worktree_store.clone(),
                breakpoint_store.clone(),
                true,
                cx,
            );
            dap_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            dap_store
        });

        let git_store = cx.new(|cx| {
            let mut store = GitStore::local(
                &worktree_store,
                buffer_store.clone(),
                environment.clone(),
                fs.clone(),
                cx,
            );
            store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            store
        });

        let prettier_store = cx.new(|cx| {
            PrettierStore::new(
                node_runtime.clone(),
                fs.clone(),
                languages.clone(),
                worktree_store.clone(),
                cx,
            )
        });

        let task_store = cx.new(|cx| {
            let mut task_store = TaskStore::local(
                buffer_store.downgrade(),
                worktree_store.clone(),
                toolchain_store.read(cx).as_language_toolchain_store(),
                environment.clone(),
                git_store.clone(),
                cx,
            );
            task_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            task_store
        });
        let settings_observer = cx.new(|cx| {
            let mut observer = SettingsObserver::new_local(
                fs.clone(),
                worktree_store.clone(),
                task_store.clone(),
                true,
                cx,
            );
            observer.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            observer
        });

        let lsp_store = cx.new(|cx| {
            let mut lsp_store = LspStore::new_local(
                buffer_store.clone(),
                worktree_store.clone(),
                prettier_store.clone(),
                toolchain_store
                    .read(cx)
                    .as_local_store()
                    .expect("Toolchain store to be local")
                    .clone(),
                environment.clone(),
                manifest_tree,
                languages.clone(),
                http_client.clone(),
                fs.clone(),
                cx,
            );
            lsp_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            lsp_store
        });

        let agent_server_store = cx.new(|cx| {
            let mut agent_server_store = AgentServerStore::local(environment.clone(), cx);
            agent_server_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone(), cx);
            agent_server_store
        });

        let agent_sessions =
            cx.new(|_| AgentSessionService::for_this_host(fs.clone(), agent_server_store.clone()));

        let context_server_store = cx.new(|cx| {
            let mut context_server_store =
                ContextServerStore::local(worktree_store.clone(), None, true, cx);
            context_server_store.shared(REMOTE_SERVER_PROJECT_ID, session.clone());
            context_server_store
        });

        cx.subscribe(&lsp_store, Self::on_lsp_store_event).detach();
        language_extension::init(
            language_extension::LspAccess::ViaLspStore(lsp_store.clone()),
            proxy.clone(),
            languages.clone(),
        );

        cx.subscribe(&buffer_store, |_this, _buffer_store, event, cx| {
            if let BufferStoreEvent::BufferAdded(buffer) = event {
                cx.subscribe(buffer, Self::on_buffer_event).detach();
            }
        })
        .detach();

        let extensions = HeadlessExtensionStore::new(
            fs.clone(),
            http_client.clone(),
            paths::remote_extensions_dir().to_path_buf(),
            proxy,
            node_runtime,
            cx,
        );

        // local_machine -> ssh handlers
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &worktree_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &buffer_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &cx.entity());
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &lsp_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &task_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &toolchain_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &dap_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &breakpoint_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &settings_observer);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &git_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &agent_server_store);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &agent_sessions);
        session.subscribe_to_entity(REMOTE_SERVER_PROJECT_ID, &context_server_store);

        session.add_request_handler(cx.weak_entity(), Self::handle_list_remote_directory);
        session.add_request_handler(cx.weak_entity(), Self::handle_get_path_metadata);
        session.add_request_handler(cx.weak_entity(), Self::handle_shutdown_remote_server);
        session.add_request_handler(cx.weak_entity(), Self::handle_ping);
        session.add_request_handler(cx.weak_entity(), Self::handle_get_processes);
        session.add_request_handler(cx.weak_entity(), Self::handle_get_remote_profiling_data);
        session.add_request_handler(cx.weak_entity(), Self::handle_get_project_footprint);
        session.add_request_handler(cx.weak_entity(), Self::handle_probe_connection);
        // The handlers below let whoever holds the connection write files into
        // copies here, run commands, read files and reach loopback ports: the
        // connection is the paired peer's, and has the access a terminal does.
        session.add_request_handler(
            cx.weak_entity(),
            crate::execution_mirror::handle_resolve_execution_mirror,
        );
        session.add_request_handler(
            cx.weak_entity(),
            crate::execution_mirror::handle_get_mirror_manifest,
        );
        session.add_request_handler(
            cx.weak_entity(),
            crate::execution_mirror::handle_write_mirror_files,
        );
        session.add_request_handler(
            cx.weak_entity(),
            crate::execution_mirror::handle_delete_mirror_paths,
        );
        session.add_request_handler(
            cx.weak_entity(),
            crate::host_processes::handle_spawn_host_process,
        );
        session.add_entity_message_handler(crate::host_processes::handle_host_process_input);
        session.add_entity_message_handler(crate::host_processes::handle_kill_host_process);
        session.add_request_handler(
            cx.weak_entity(),
            crate::host_processes::handle_read_host_file,
        );
        session.add_request_handler(
            cx.weak_entity(),
            crate::host_processes::handle_connect_host_port,
        );
        session.add_request_handler(cx.weak_entity(), crate::host_ports::handle_list_host_ports);

        session.add_entity_request_handler(Self::handle_add_worktree);
        session.add_entity_request_handler(Self::handle_rescan_worktree);
        session.add_request_handler(cx.weak_entity(), Self::handle_remove_worktree);

        session.add_entity_request_handler(Self::handle_open_buffer_by_path);
        session.add_entity_request_handler(Self::handle_open_new_buffer);
        session.add_entity_request_handler(Self::handle_find_search_candidates);
        session.add_entity_request_handler(Self::handle_open_server_settings);
        session.add_entity_request_handler(Self::handle_get_directory_environment);
        session.add_entity_request_handler(Self::handle_create_terminal);
        session.add_entity_message_handler(Self::handle_terminal_input);
        session.add_entity_message_handler(Self::handle_resize_terminal);
        session.add_entity_request_handler(Self::handle_close_terminal);
        session.add_entity_message_handler(Self::handle_toggle_lsp_logs);
        session.add_entity_request_handler(Self::handle_open_image_by_path);
        session.add_entity_request_handler(Self::handle_trust_worktrees);
        session.add_entity_request_handler(Self::handle_restrict_worktrees);
        session.add_entity_request_handler(Self::handle_download_file_by_path);

        session.add_entity_message_handler(Self::handle_find_search_candidates_cancel);
        session.add_entity_request_handler(BufferStore::handle_update_buffer);
        session.add_entity_message_handler(BufferStore::handle_close_buffer);

        session.add_request_handler(
            extensions.downgrade(),
            HeadlessExtensionStore::handle_sync_extensions,
        );
        session.add_request_handler(
            extensions.downgrade(),
            HeadlessExtensionStore::handle_install_extension,
        );

        session.add_request_handler(cx.weak_entity(), Self::handle_spawn_kernel);
        session.add_request_handler(cx.weak_entity(), Self::handle_kill_kernel);
        cx.on_app_quit(Self::stop_kernels).detach();
        session.add_entity_request_handler(Self::handle_ensure_database_driver);

        BufferStore::init(&session);
        WorktreeStore::init(&session);
        WorktreeStore::init_private_files(&session);
        SettingsObserver::init(&session);
        LspStore::init(&session);
        TaskStore::init(Some(&session));
        ToolchainStore::init(&session);
        DapStore::init(&session, cx);
        // todo(debugger): Re init breakpoint store when we set it up for collab
        BreakpointStore::init(&session);
        GitStore::init(&session);
        AgentServerStore::init_headless(&session);
        AgentSessionHost::init_headless(&session);
        ContextServerStore::init_headless(&session);

        HeadlessProject {
            next_entry_id: Default::default(),
            session,
            settings_observer,
            fs,
            worktree_store,
            buffer_store,
            lsp_store,
            task_store,
            dap_store,
            breakpoint_store,
            agent_server_store,
            agent_sessions,
            context_server_store,
            languages,
            extensions,
            git_store,
            environment,
            terminals: HeadlessTerminals::default(),
            profiling_collector: gpui::ProfilingCollector::new(startup_time),
            _toolchain_store: toolchain_store,
            kernels: Default::default(),
            kernels_stopped: false,
            database_drivers: Arc::new(HostDatabaseDrivers::new(
                database::install::store::root().to_path_buf(),
                http_client,
            )),
            footprint_meters: Arc::default(),
            execution_mirrors: Arc::default(),
            host_processes: Arc::default(),
            reading_ports: Arc::default(),
            execution_mirrors_root: crate::execution_mirror::default_mirrors_root(),
        }
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        if let BufferEvent::Operation {
            operation,
            is_local: true,
        } = event
        {
            cx.background_spawn(self.session.request(proto::UpdateBuffer {
                project_id: REMOTE_SERVER_PROJECT_ID,
                buffer_id: buffer.read(cx).remote_id().to_proto(),
                operations: vec![serialize_operation(operation)],
            }))
            .detach()
        }
    }

    fn on_lsp_store_event(
        &mut self,
        lsp_store: Entity<LspStore>,
        event: &LspStoreEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            LspStoreEvent::LanguageServerAdded(id, name, worktree_id) => {
                let log_store = cx
                    .try_global::<GlobalLogStore>()
                    .map(|lsp_logs| lsp_logs.0.clone());
                if let Some(log_store) = log_store {
                    log_store.update(cx, |log_store, cx| {
                        log_store.add_language_server(
                            LanguageServerKind::LocalSsh {
                                lsp_store: self.lsp_store.downgrade(),
                            },
                            *id,
                            Some(name.clone()),
                            *worktree_id,
                            lsp_store.read(cx).language_server_for_id(*id),
                            cx,
                        );
                    });
                }
            }
            LspStoreEvent::LanguageServerRemoved(id) => {
                let log_store = cx
                    .try_global::<GlobalLogStore>()
                    .map(|lsp_logs| lsp_logs.0.clone());
                if let Some(log_store) = log_store {
                    log_store.update(cx, |log_store, cx| {
                        log_store.remove_language_server(*id, cx);
                    });
                }
            }
            LspStoreEvent::LanguageServerUpdate {
                language_server_id,
                name,
                message,
            } => {
                self.session
                    .send(proto::UpdateLanguageServer {
                        project_id: REMOTE_SERVER_PROJECT_ID,
                        server_name: name.as_ref().map(|name| name.to_string()),
                        language_server_id: language_server_id.to_proto(),
                        variant: Some(message.clone()),
                    })
                    .log_err();
            }
            LspStoreEvent::Notification(message) => {
                self.session
                    .send(proto::Toast {
                        project_id: REMOTE_SERVER_PROJECT_ID,
                        notification_id: "lsp".to_string(),
                        message: message.clone(),
                    })
                    .log_err();
            }
            LspStoreEvent::LanguageServerPrompt(prompt) => {
                let request = self.session.request(proto::LanguageServerPromptRequest {
                    project_id: REMOTE_SERVER_PROJECT_ID,
                    actions: prompt
                        .actions
                        .iter()
                        .map(|action| action.title.to_string())
                        .collect(),
                    level: Some(prompt_to_proto(prompt)),
                    lsp_name: prompt.lsp_name.clone(),
                    message: prompt.message.clone(),
                });
                let prompt = prompt.clone();
                cx.background_spawn(async move {
                    let response = request.await?;
                    if let Some(action_response) = response.action_response {
                        prompt.respond(action_response as usize).await;
                    }
                    anyhow::Ok(())
                })
                .detach();
            }
            _ => {}
        }
    }

    pub async fn handle_add_worktree(
        this: Entity<Self>,
        message: TypedEnvelope<proto::AddWorktree>,
        mut cx: AsyncApp,
    ) -> Result<proto::AddWorktreeResponse> {
        use client::ErrorCodeExt;
        let fs = this.read_with(&cx, |this, _| this.fs.clone());
        let path = PathBuf::from(shellexpand::tilde(&message.payload.path).to_string());

        let canonicalized = match fs.canonicalize(&path).await {
            Ok(path) => path,
            Err(e) => {
                let mut parent = path
                    .parent()
                    .ok_or(e)
                    .with_context(|| format!("{path:?} does not exist"))?;
                if parent == Path::new("") {
                    parent = util::paths::home_dir();
                }
                let parent = fs.canonicalize(parent).await.map_err(|_| {
                    anyhow!(
                        proto::ErrorCode::DevServerProjectPathDoesNotExist
                            .with_tag("path", path.to_string_lossy().as_ref())
                    )
                })?;
                if let Some(file_name) = path.file_name() {
                    parent.join(file_name)
                } else {
                    parent
                }
            }
        };
        let next_worktree_id = this
            .update(&mut cx, |this, cx| {
                this.worktree_store
                    .update(cx, |worktree_store, _| worktree_store.next_worktree_id())
            })
            .await?;
        let worktree = this
            .read_with(&cx.clone(), |this, _| {
                Worktree::local(
                    Arc::from(canonicalized.as_path()),
                    message.payload.visible,
                    this.fs.clone(),
                    this.next_entry_id.clone(),
                    true,
                    next_worktree_id,
                    &mut cx,
                )
            })
            .await?;

        let response = this.read_with(&cx, |_, cx| {
            let worktree = worktree.read(cx);
            proto::AddWorktreeResponse {
                worktree_id: worktree.id().to_proto(),
                canonicalized_path: canonicalized.to_string_lossy().into_owned(),
                root_repo_common_dir: worktree
                    .root_repo_common_dir()
                    .map(|p| p.to_string_lossy().into_owned()),
            }
        });

        // We spawn this asynchronously, so that we can send the response back
        // *before* `worktree_store.add()` can send out UpdateProject requests
        // to the client about the new worktree.
        //
        // That lets the client manage the reference/handles of the newly-added
        // worktree, before getting interrupted by an UpdateProject request.
        //
        // This fixes the problem of the client sending the AddWorktree request,
        // headless project sending out a project update, client receiving it
        // and immediately dropping the reference of the new client, causing it
        // to be dropped on the headless project, and the client only then
        // receiving a response to AddWorktree.
        cx.spawn(async move |cx| {
            this.update(cx, |this, cx| {
                this.worktree_store.update(cx, |worktree_store, cx| {
                    worktree_store.add(&worktree, cx);
                });
            });
        })
        .detach();

        Ok(response)
    }

    pub async fn handle_remove_worktree(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::RemoveWorktree>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        let worktree_id = WorktreeId::from_proto(envelope.payload.worktree_id);
        this.update(&mut cx, |this, cx| {
            this.worktree_store.update(cx, |worktree_store, cx| {
                worktree_store.remove_worktree(worktree_id, cx);
            });
        });
        Ok(proto::Ack {})
    }

    pub async fn handle_open_buffer_by_path(
        this: Entity<Self>,
        message: TypedEnvelope<proto::OpenBufferByPath>,
        mut cx: AsyncApp,
    ) -> Result<proto::OpenBufferResponse> {
        let worktree_id = WorktreeId::from_proto(message.payload.worktree_id);
        let path = RelPath::from_proto(&message.payload.path)?;
        let (buffer_store, buffer) = this.update(&mut cx, |this, cx| {
            let buffer_store = this.buffer_store.clone();
            let buffer = this.buffer_store.update(cx, |buffer_store, cx| {
                buffer_store.open_buffer(ProjectPath { worktree_id, path }, cx)
            });
            (buffer_store, buffer)
        });

        let buffer = buffer.await?;
        let buffer_id = buffer.read_with(&cx, |b, _| b.remote_id());
        buffer_store.update(&mut cx, |buffer_store, cx| {
            buffer_store
                .create_buffer_for_peer(&buffer, REMOTE_SERVER_PEER_ID, cx)
                .detach_and_log_err(cx);
        });

        Ok(proto::OpenBufferResponse {
            buffer_id: buffer_id.to_proto(),
        })
    }

    pub async fn handle_rescan_worktree(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::RescanWorktree>,
        mut cx: AsyncApp,
    ) -> Result<proto::RescanWorktreeResponse> {
        let worktree_id = WorktreeId::from_proto(envelope.payload.worktree_id);
        let (worktree_store, git_store) = this.read_with(&cx, |this, _| {
            (this.worktree_store.clone(), this.git_store.clone())
        });
        let worktree = worktree_store
            .read_with(&cx, |store, cx| store.worktree_for_id(worktree_id, cx))
            .with_context(|| format!("no worktree with id {worktree_id}"))?;

        worktree
            .update(&mut cx, |worktree, cx| worktree.rescan(cx))
            .await?;
        git_store
            .update(&mut cx, |git_store, cx| {
                git_store.rescan_repositories_in_worktree(worktree_id, cx)
            })
            .await;

        let scan_id = worktree.read_with(&cx, |worktree, _| worktree.scan_id());
        Ok(proto::RescanWorktreeResponse {
            worktree_scan_id: scan_id as u64,
        })
    }

    pub async fn handle_open_image_by_path(
        this: Entity<Self>,
        message: TypedEnvelope<proto::OpenImageByPath>,
        mut cx: AsyncApp,
    ) -> Result<proto::OpenImageResponse> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let worktree_id = WorktreeId::from_proto(message.payload.worktree_id);
        let path = RelPath::from_proto(&message.payload.path)?;
        let project_id = message.payload.project_id;
        use proto::create_image_for_peer::Variant;

        let (worktree_store, session) = this.read_with(&cx, |this, _| {
            (this.worktree_store.clone(), this.session.clone())
        });

        let worktree = worktree_store
            .read_with(&cx, |store, cx| store.worktree_for_id(worktree_id, cx))
            .context("worktree not found")?;

        let load_task = worktree.update(&mut cx, |worktree, cx| {
            worktree.load_binary_file(path.as_ref(), cx)
        });

        let loaded_file = load_task.await?;
        let content = loaded_file.content;
        let file = loaded_file.file;

        let proto_file = worktree.read_with(&cx, |_worktree, cx| file.to_proto(cx));
        let image_id =
            ImageId::from(NonZeroU64::new(NEXT_ID.fetch_add(1, Ordering::Relaxed)).unwrap());

        let format = image::guess_format(&content)
            .map(|f| format!("{:?}", f).to_lowercase())
            .unwrap_or_else(|_| "unknown".to_string());

        let state = proto::ImageState {
            id: image_id.to_proto(),
            file: Some(proto_file),
            content_size: content.len() as u64,
            format,
        };

        session.send(proto::CreateImageForPeer {
            project_id,
            peer_id: Some(REMOTE_SERVER_PEER_ID),
            variant: Some(Variant::State(state)),
        })?;

        const CHUNK_SIZE: usize = 1024 * 1024; // 1MB chunks
        for chunk in content.chunks(CHUNK_SIZE) {
            session.send(proto::CreateImageForPeer {
                project_id,
                peer_id: Some(REMOTE_SERVER_PEER_ID),
                variant: Some(Variant::Chunk(proto::ImageChunk {
                    image_id: image_id.to_proto(),
                    data: chunk.to_vec(),
                })),
            })?;
        }

        Ok(proto::OpenImageResponse {
            image_id: image_id.to_proto(),
        })
    }

    pub async fn handle_trust_worktrees(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::TrustWorktrees>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        let trusted_worktrees = cx
            .update(|cx| TrustedWorktrees::try_get_global(cx))
            .context("missing trusted worktrees")?;
        let worktree_store = this.read_with(&cx, |project, _| project.worktree_store.clone());
        trusted_worktrees.update(&mut cx, |trusted_worktrees, cx| {
            trusted_worktrees.trust(
                &worktree_store,
                envelope
                    .payload
                    .trusted_paths
                    .into_iter()
                    .filter_map(PathTrust::from_proto)
                    .collect(),
                cx,
            );
        });
        Ok(proto::Ack {})
    }

    pub async fn handle_restrict_worktrees(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::RestrictWorktrees>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        let trusted_worktrees = cx
            .update(|cx| TrustedWorktrees::try_get_global(cx))
            .context("missing trusted worktrees")?;
        let worktree_store = this.read_with(&cx, |project, _| project.worktree_store.downgrade());
        trusted_worktrees.update(&mut cx, |trusted_worktrees, cx| {
            let restricted_paths = envelope
                .payload
                .worktree_ids
                .into_iter()
                .map(WorktreeId::from_proto)
                .map(PathTrust::Worktree)
                .collect::<HashSet<_>>();
            trusted_worktrees.restrict(worktree_store, restricted_paths, cx);
        });
        Ok(proto::Ack {})
    }

    pub async fn handle_download_file_by_path(
        this: Entity<Self>,
        message: TypedEnvelope<proto::DownloadFileByPath>,
        mut cx: AsyncApp,
    ) -> Result<proto::DownloadFileResponse> {
        log::debug!(
            "handle_download_file_by_path: received request: {:?}",
            message.payload
        );

        let worktree_id = WorktreeId::from_proto(message.payload.worktree_id);
        let path = RelPath::from_proto(&message.payload.path)?;
        let project_id = message.payload.project_id;
        let file_id = message.payload.file_id;
        log::debug!(
            "handle_download_file_by_path: worktree_id={:?}, path={:?}, file_id={}",
            worktree_id,
            path,
            file_id
        );
        use proto::create_file_for_peer::Variant;

        let (worktree_store, session): (Entity<WorktreeStore>, AnyProtoClient) = this
            .read_with(&cx, |this, _| {
                (this.worktree_store.clone(), this.session.clone())
            });

        let worktree = worktree_store
            .read_with(&cx, |store, cx| store.worktree_for_id(worktree_id, cx))
            .context("worktree not found")?;

        let download_task = worktree.update(&mut cx, |worktree: &mut Worktree, cx| {
            worktree.load_binary_file(path.as_ref(), cx)
        });

        let downloaded_file = download_task.await?;
        let content = downloaded_file.content;
        let file = downloaded_file.file;
        log::debug!(
            "handle_download_file_by_path: file loaded, content_size={}",
            content.len()
        );

        let proto_file = worktree.read_with(&cx, |_worktree: &Worktree, cx| file.to_proto(cx));
        log::debug!(
            "handle_download_file_by_path: using client-provided file_id={}",
            file_id
        );

        let state = proto::FileState {
            id: file_id,
            file: Some(proto_file),
            content_size: content.len() as u64,
        };

        log::debug!("handle_download_file_by_path: sending State message");
        session.send(proto::CreateFileForPeer {
            project_id,
            peer_id: Some(REMOTE_SERVER_PEER_ID),
            variant: Some(Variant::State(state)),
        })?;

        const CHUNK_SIZE: usize = 1024 * 1024; // 1MB chunks
        let num_chunks = content.len().div_ceil(CHUNK_SIZE);
        log::debug!(
            "handle_download_file_by_path: sending {} chunks",
            num_chunks
        );
        for (i, chunk) in content.chunks(CHUNK_SIZE).enumerate() {
            log::trace!(
                "handle_download_file_by_path: sending chunk {}/{}, size={}",
                i + 1,
                num_chunks,
                chunk.len()
            );
            session.send(proto::CreateFileForPeer {
                project_id,
                peer_id: Some(REMOTE_SERVER_PEER_ID),
                variant: Some(Variant::Chunk(proto::FileChunk {
                    file_id,
                    data: chunk.to_vec(),
                })),
            })?;
        }

        log::debug!(
            "handle_download_file_by_path: returning file_id={}",
            file_id
        );
        Ok(proto::DownloadFileResponse { file_id })
    }

    pub async fn handle_open_new_buffer(
        this: Entity<Self>,
        _message: TypedEnvelope<proto::OpenNewBuffer>,
        mut cx: AsyncApp,
    ) -> Result<proto::OpenBufferResponse> {
        let (buffer_store, buffer) = this.update(&mut cx, |this, cx| {
            let buffer_store = this.buffer_store.clone();
            let buffer = this.buffer_store.update(cx, |buffer_store, cx| {
                buffer_store.create_buffer(None, true, cx)
            });
            (buffer_store, buffer)
        });

        let buffer = buffer.await?;
        let buffer_id = buffer.read_with(&cx, |b, _| b.remote_id());
        buffer_store.update(&mut cx, |buffer_store, cx| {
            buffer_store
                .create_buffer_for_peer(&buffer, REMOTE_SERVER_PEER_ID, cx)
                .detach_and_log_err(cx);
        });

        Ok(proto::OpenBufferResponse {
            buffer_id: buffer_id.to_proto(),
        })
    }

    async fn handle_toggle_lsp_logs(
        _: Entity<Self>,
        envelope: TypedEnvelope<proto::ToggleLspLogs>,
        cx: AsyncApp,
    ) -> Result<()> {
        let server_id = LanguageServerId::from_proto(envelope.payload.server_id);
        cx.update(|cx| {
            let log_store = cx
                .try_global::<GlobalLogStore>()
                .map(|global_log_store| global_log_store.0.clone())
                .context("lsp logs store is missing")?;
            let toggled_log_kind =
                match proto::toggle_lsp_logs::LogType::from_i32(envelope.payload.log_type)
                    .context("invalid log type")?
                {
                    proto::toggle_lsp_logs::LogType::Log => LogKind::Logs,
                    proto::toggle_lsp_logs::LogType::Trace => LogKind::Trace,
                    proto::toggle_lsp_logs::LogType::Rpc => LogKind::Rpc,
                };
            log_store.update(cx, |log_store, _| {
                log_store.toggle_lsp_logs(server_id, envelope.payload.enabled, toggled_log_kind);
            });
            anyhow::Ok(())
        })?;

        Ok(())
    }

    async fn handle_open_server_settings(
        this: Entity<Self>,
        _: TypedEnvelope<proto::OpenServerSettings>,
        mut cx: AsyncApp,
    ) -> Result<proto::OpenBufferResponse> {
        let settings_path = paths::settings_file();
        let (worktree, path) = this
            .update(&mut cx, |this, cx| {
                this.worktree_store.update(cx, |worktree_store, cx| {
                    worktree_store.find_or_create_worktree(settings_path, false, cx)
                })
            })
            .await?;

        let (buffer, buffer_store) = this.update(&mut cx, |this, cx| {
            let buffer = this.buffer_store.update(cx, |buffer_store, cx| {
                buffer_store.open_buffer(
                    ProjectPath {
                        worktree_id: worktree.read(cx).id(),
                        path,
                    },
                    cx,
                )
            });

            (buffer, this.buffer_store.clone())
        });

        let buffer = buffer.await?;

        let buffer_id = cx.update(|cx| {
            if buffer.read(cx).is_empty() {
                buffer.update(cx, |buffer, cx| {
                    buffer.edit([(0..0, initial_server_settings_content())], None, cx)
                });
            }

            let buffer_id = buffer.read(cx).remote_id();

            buffer_store.update(cx, |buffer_store, cx| {
                buffer_store
                    .create_buffer_for_peer(&buffer, REMOTE_SERVER_PEER_ID, cx)
                    .detach_and_log_err(cx);
            });

            buffer_id
        });

        Ok(proto::OpenBufferResponse {
            buffer_id: buffer_id.to_proto(),
        })
    }

    fn kernel_connection_file(kernel_id: &str) -> PathBuf {
        std::env::temp_dir().join(format!("kernel-{kernel_id}.json"))
    }

    async fn handle_spawn_kernel(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::SpawnKernel>,
        cx: AsyncApp,
    ) -> Result<proto::SpawnKernelResponse> {
        let fs = this.update(&mut cx.clone(), |this, _| this.fs.clone());

        let mut ports = Vec::new();
        for _ in 0..5 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let port = listener.local_addr()?.port();
            ports.push(port);
        }

        let connection_info = serde_json::json!({
            "shell_port": ports[0],
            "iopub_port": ports[1],
            "stdin_port": ports[2],
            "control_port": ports[3],
            "hb_port": ports[4],
            "ip": "127.0.0.1",
            "key": uuid::Uuid::new_v4().to_string(),
            "transport": "tcp",
            "signature_scheme": "hmac-sha256",
            "kernel_name": envelope.payload.kernel_name,
        });

        let connection_file_content = serde_json::to_string_pretty(&connection_info)?;
        let kernel_id = uuid::Uuid::new_v4().to_string();

        let working_directory = if envelope.payload.working_directory.is_empty() {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        } else {
            Some(envelope.payload.working_directory)
        };
        // Starting a program in a directory that is not there fails with the error of
        // a program that is not there.
        if let Some(working_directory) = &working_directory {
            anyhow::ensure!(
                fs.is_dir(Path::new(working_directory)).await,
                "the kernel's working directory is not a directory on the host: {working_directory}"
            );
        }

        // The temp directory may be shared and the file holds the key that signs the
        // kernel's messages: an atomic write leaves it readable by its owner only.
        let connection_file_path = Self::kernel_connection_file(&kernel_id);
        fs.atomic_write(
            connection_file_path.clone(),
            connection_file_content.clone(),
        )
        .await?;

        let started = Self::start_kernel(
            &this,
            &kernel_id,
            &connection_file_path,
            working_directory.as_deref(),
            &envelope.payload.command,
            &envelope.payload.args,
            &cx,
        )
        .await;
        if started.is_err() {
            Self::remove_kernel_connection_file(fs.as_ref(), &kernel_id).await;
        }
        started?;

        Ok(proto::SpawnKernelResponse {
            kernel_id,
            connection_file: connection_file_content,
        })
    }

    /// Starts the kernel's process and keeps it, unless it ends while it is watched.
    async fn start_kernel(
        this: &Entity<Self>,
        kernel_id: &str,
        connection_file_path: &Path,
        working_directory: Option<&str>,
        command: &str,
        args: &[String],
        cx: &AsyncApp,
    ) -> Result<()> {
        // Spawn kernel (Assuming python for now, or we'd need to parse kernelspec logic here or pass the command)

        // Spawn kernel
        let spawn_kernel = |binary: &str, args: &[String]| {
            let mut command = util::command::new_std_command(binary);

            if !args.is_empty() {
                for arg in args {
                    if arg == "{connection_file}" {
                        command.arg(connection_file_path);
                    } else {
                        command.arg(arg);
                    }
                }
            } else {
                command
                    .arg("-m")
                    .arg("ipykernel_launcher")
                    .arg("-f")
                    .arg(connection_file_path);
            }

            // This ensures subprocesses spawned from the kernel use the correct Python environment
            let python_bin_dir = std::path::Path::new(binary).parent();
            if let Some(bin_dir) = python_bin_dir {
                if let Some(path_var) = std::env::var_os("PATH") {
                    let mut paths = std::env::split_paths(&path_var).collect::<Vec<_>>();
                    paths.insert(0, bin_dir.to_path_buf());
                    if let Ok(new_path) = std::env::join_paths(paths) {
                        command.env("PATH", new_path);
                    }
                }

                if let Some(venv_root) = bin_dir.parent() {
                    command.env("VIRTUAL_ENV", venv_root.to_string_lossy().to_string());
                }
            }

            if let Some(wd) = working_directory {
                command.current_dir(wd);
            }
            // In a session of its own, so that what the kernel starts ends with it.
            util::process::Child::spawn(
                command,
                std::process::Stdio::inherit(),
                std::process::Stdio::inherit(),
                std::process::Stdio::inherit(),
            )
        };

        // Nothing is awaited between this look and the kernel's entry in the table,
        // so a server that quits finds either no kernel or one that it stops.
        let is_quitting = this.read_with(cx, |this, _| this.kernels_stopped);
        anyhow::ensure!(
            !is_quitting,
            "the server is shutting down, and starts no kernel"
        );

        // We need to manage the child process lifecycle
        let mut child = if !command.is_empty() {
            spawn_kernel(command, args).context(format!(
                "failed to spawn kernel process (command: {})",
                command
            ))?
        } else if let Some(venv_python) = working_directory.and_then(find_venv_python) {
            let path_str = venv_python.to_string_lossy().to_string();
            spawn_kernel(&path_str, &[]).context(format!(
                "failed to spawn kernel process (venv: {})",
                path_str
            ))?
        } else {
            spawn_kernel("python3", &[])
                .or_else(|_| spawn_kernel("python", &[]))
                .context("failed to spawn kernel process (tried python3 and python)")?
        };

        let exit = child.status();
        this.update(&mut cx.clone(), |this, _cx| {
            this.kernels.insert(kernel_id.to_string(), child);
        });

        let window = cx.background_executor().timer(KERNEL_EARLY_EXIT_WINDOW);
        let early_exit = futures::select_biased! {
            status = exit.fuse() => Some(status),
            () = window.fuse() => None,
        };
        let Some(status) = early_exit else {
            return Ok(());
        };
        this.update(&mut cx.clone(), |this, _cx| this.kernels.remove(kernel_id));
        let ended = match status {
            Ok(status) => status.to_string(),
            Err(error) => error.to_string(),
        };
        anyhow::bail!(
            "the kernel ended as soon as it was started ({ended}). Is `ipykernel` installed in the remote environment? Try running `pip install ipykernel` on the remote host."
        )
    }

    async fn remove_kernel_connection_file(fs: &dyn Fs, kernel_id: &str) {
        fs.remove_file(
            &Self::kernel_connection_file(kernel_id),
            fs::RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            },
        )
        .await
        .log_err();
    }

    async fn handle_kill_kernel(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::KillKernel>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        let kernel_id = envelope.payload.kernel_id;
        let (child, fs) = this.update(&mut cx, |this, _| {
            (this.kernels.remove(&kernel_id), this.fs.clone())
        });
        // Only an id handed out here may become part of a path.
        if let Some(mut child) = child {
            Self::stop_kernel(&mut child);
            Self::remove_kernel_connection_file(fs.as_ref(), &kernel_id).await;
        }
        Ok(proto::Ack {})
    }

    /// Ends the kernel together with what it started.
    fn stop_kernel(kernel: &mut util::process::Child) {
        // The number of a kernel that ended by itself, maybe long ago, can belong to
        // an unrelated process by now.
        if !matches!(kernel.try_status(), Ok(Some(_))) {
            kernel.kill().log_err();
        }
    }

    /// Nobody is left to stop the kernels once the server is gone. A server that
    /// crashes still leaves them.
    fn stop_kernels(&mut self, _cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        self.kernels_stopped = true;
        for (kernel_id, mut kernel) in self.kernels.drain() {
            Self::stop_kernel(&mut kernel);
            let connection_file = Self::kernel_connection_file(&kernel_id);
            // A kernel that ended by itself may have removed it.
            if let Err(error) = std::fs::remove_file(connection_file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::error!("removing the connection file of kernel {kernel_id}: {error}");
            }
        }
        std::future::ready(())
    }

    async fn handle_find_search_candidates(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::FindSearchCandidates>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        use futures::stream::StreamExt as _;

        let peer_id = envelope.original_sender_id.unwrap_or(envelope.sender_id);
        let message = envelope.payload;
        let query = SearchQuery::from_proto(
            message.query.context("missing query field")?,
            PathStyle::local(),
        )?;

        let project_id = message.project_id;
        let buffer_store = this.read_with(&cx, |this, _| this.buffer_store.clone());
        let handle = message.handle;
        let _buffer_store = buffer_store.clone();
        let client = this.read_with(&cx, |this, _| this.session.clone());
        let task = cx.spawn(async move |cx| {
            let results = this.update(cx, |this, cx| {
                project::Search::local(
                    this.fs.clone(),
                    this.buffer_store.clone(),
                    this.worktree_store.clone(),
                    message.limit as _,
                    cx,
                )
                .into_handle(query, cx)
                .matching_buffers(cx)
            });
            let (batcher, batches) =
                project::project_search::AdaptiveBatcher::new(cx.background_executor());
            let mut new_matches = Box::pin(results.rx);

            let sender_task = cx.background_executor().spawn({
                let client = client.clone();
                async move {
                    let mut batches = std::pin::pin!(batches);
                    while let Some(buffer_ids) = batches.next().await {
                        client
                            .request(proto::FindSearchCandidatesChunk {
                                handle,
                                peer_id: Some(peer_id),
                                project_id,
                                variant: Some(
                                    proto::find_search_candidates_chunk::Variant::Matches(
                                        proto::FindSearchCandidatesMatches { buffer_ids },
                                    ),
                                ),
                            })
                            .await?;
                    }
                    anyhow::Ok(())
                }
            });

            while let Some(buffer) = new_matches.next().await {
                let _ = buffer_store
                    .update(cx, |this, cx| {
                        this.create_buffer_for_peer(&buffer, REMOTE_SERVER_PEER_ID, cx)
                    })
                    .await;
                let buffer_id = buffer.read_with(cx, |this, _| this.remote_id().to_proto());
                batcher.push(buffer_id).await;
            }
            batcher.flush().await;

            sender_task.await?;

            client
                .request(proto::FindSearchCandidatesChunk {
                    handle,
                    peer_id: Some(peer_id),
                    project_id,
                    variant: Some(proto::find_search_candidates_chunk::Variant::Done(
                        proto::FindSearchCandidatesDone {},
                    )),
                })
                .await?;
            anyhow::Ok(())
        });
        _buffer_store.update(&mut cx, |this, _| {
            this.register_ongoing_project_search((peer_id, handle), task);
        });

        Ok(proto::Ack {})
    }

    // Goes from client to host.
    async fn handle_find_search_candidates_cancel(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::FindSearchCandidatesCancelled>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        let buffer_store = this.read_with(&mut cx, |this, _| this.buffer_store.clone());
        BufferStore::handle_find_search_candidates_cancel(buffer_store, envelope, cx).await
    }

    async fn handle_list_remote_directory(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::ListRemoteDirectory>,
        cx: AsyncApp,
    ) -> Result<proto::ListRemoteDirectoryResponse> {
        use smol::stream::StreamExt;
        let fs = cx.read_entity(&this, |this, _| this.fs.clone());
        let expanded = PathBuf::from(shellexpand::tilde(&envelope.payload.path).to_string());
        let check_info = envelope
            .payload
            .config
            .as_ref()
            .is_some_and(|config| config.is_dir);

        let mut entries = Vec::new();
        let mut entry_info = Vec::new();
        let mut response = fs.read_dir(&expanded).await?;
        while let Some(path) = response.next().await {
            let path = path?;
            if let Some(file_name) = path.file_name() {
                entries.push(file_name.to_string_lossy().into_owned());
                if check_info {
                    let is_dir = fs.is_dir(&path).await;
                    entry_info.push(proto::EntryInfo { is_dir });
                }
            }
        }
        Ok(proto::ListRemoteDirectoryResponse {
            entries,
            entry_info,
        })
    }

    async fn handle_get_path_metadata(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::GetPathMetadata>,
        cx: AsyncApp,
    ) -> Result<proto::GetPathMetadataResponse> {
        let fs = cx.read_entity(&this, |this, _| this.fs.clone());
        let expanded = PathBuf::from(shellexpand::tilde(&envelope.payload.path).to_string());

        let metadata = fs.metadata(&expanded).await?;
        let is_dir = metadata.map(|metadata| metadata.is_dir).unwrap_or(false);

        Ok(proto::GetPathMetadataResponse {
            exists: metadata.is_some(),
            is_dir,
            path: expanded.to_string_lossy().into_owned(),
        })
    }

    async fn handle_shutdown_remote_server(
        _this: Entity<Self>,
        _envelope: TypedEnvelope<proto::ShutdownRemoteServer>,
        cx: AsyncApp,
    ) -> Result<proto::Ack> {
        cx.spawn(async move |cx| {
            cx.update(|cx| {
                // TODO: This is a hack, because in a headless project, shutdown isn't executed
                // when calling quit, but it should be.
                cx.shutdown();
                cx.quit();
            })
        })
        .detach();

        Ok(proto::Ack {})
    }

    pub async fn handle_ping(
        _this: Entity<Self>,
        _envelope: TypedEnvelope<proto::Ping>,
        _cx: AsyncApp,
    ) -> Result<proto::Ack> {
        log::debug!("Received ping from client");
        Ok(proto::Ack {})
    }

    async fn handle_get_processes(
        _this: Entity<Self>,
        _envelope: TypedEnvelope<proto::GetProcesses>,
        _cx: AsyncApp,
    ) -> Result<proto::GetProcessesResponse> {
        let mut processes = Vec::new();
        let refresh_kind = RefreshKind::nothing().with_processes(
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cmd(UpdateKind::Always),
        );

        for process in System::new_with_specifics(refresh_kind)
            .processes()
            .values()
        {
            let name = process.name().to_string_lossy().into_owned();
            let command = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>();

            processes.push(proto::ProcessInfo {
                pid: process.pid().as_u32(),
                name,
                command,
            });
        }

        processes.sort_by_key(|p| p.name.clone());

        Ok(proto::GetProcessesResponse { processes })
    }

    /// Puts the copies of other machines' worktrees under `root`, for tests
    /// whose processes need the copy to be a real directory.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_execution_mirrors_root(&mut self, root: PathBuf) {
        self.execution_mirrors_root = root;
    }

    async fn handle_probe_connection(
        _this: Entity<Self>,
        envelope: TypedEnvelope<proto::ProbeConnection>,
        cx: AsyncApp,
    ) -> Result<proto::ProbeConnectionResponse> {
        /// A probe is a measurement, never a way to make this side allocate or
        /// write without bound.
        const MAX_PROBE_BYTES: usize = 1024 * 1024;
        let probe = envelope.payload;
        let reply_bytes = usize::try_from(probe.reply_bytes)
            .ok()
            .filter(|bytes| *bytes <= MAX_PROBE_BYTES)
            .context("a probe may ask for at most 1 MiB")?;
        anyhow::ensure!(
            probe.payload.len() <= MAX_PROBE_BYTES,
            "a probe may carry at most 1 MiB"
        );
        if probe.write_to_disk {
            let payload = probe.payload;
            cx.background_spawn(async move {
                let mut file = tempfile::NamedTempFile::new()?;
                std::io::Write::write_all(&mut file, &payload)?;
                file.as_file().sync_all()?;
                anyhow::Ok(())
            })
            .await?;
        }
        Ok(proto::ProbeConnectionResponse {
            payload: vec![0; reply_bytes],
        })
    }

    async fn handle_get_project_footprint(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::GetProjectFootprint>,
        cx: AsyncApp,
    ) -> Result<proto::GetProjectFootprintResponse> {
        let (language_server_pids, meters) = this.read_with(&cx, |this, cx| {
            let language_server_pids = this
                .lsp_store
                .read(cx)
                .as_local()
                .map(|local| {
                    local
                        .language_servers
                        .values()
                        .filter_map(|state| match state {
                            LanguageServerState::Running { server, .. } => server.process_id(),
                            LanguageServerState::Starting { .. } => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (language_server_pids, this.footprint_meters.clone())
        });
        let marker = envelope.payload.terminal_marker;
        // The executor's clock rather than the wall's, so a test can carry the
        // meter past its discovery cadence without waiting it out.
        let now = cx.background_executor().now();
        let footprint = cx
            .background_spawn(
                async move { meters.lock().measure(&marker, language_server_pids, now) },
            )
            .await;
        Ok(proto::GetProjectFootprintResponse {
            memory_bytes: footprint.memory_bytes,
            cpu_percent: footprint.cpu_percent,
        })
    }

    async fn handle_get_remote_profiling_data(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::GetRemoteProfilingData>,
        cx: AsyncApp,
    ) -> Result<proto::GetRemoteProfilingDataResponse> {
        let foreground_only = envelope.payload.foreground_only;

        let (deltas, now_nanos) = cx.update(|cx| {
            let dispatcher = cx.foreground_executor().dispatcher();
            let timings = if foreground_only {
                vec![dispatcher.get_current_thread_timings()]
            } else {
                dispatcher.get_all_timings()
            };
            this.update(cx, |this, _cx| {
                let deltas = this.profiling_collector.collect_unseen(timings);
                let now_nanos = Instant::now()
                    .duration_since(this.profiling_collector.startup_time())
                    .as_nanos() as u64;
                (deltas, now_nanos)
            })
        });

        let threads = deltas
            .into_iter()
            .map(|delta| proto::RemoteProfilingThread {
                thread_name: delta.thread_name,
                thread_id: delta.thread_id,
                timings: delta
                    .new_timings
                    .into_iter()
                    .map(|t| proto::RemoteProfilingTiming {
                        location: Some(proto::RemoteProfilingLocation {
                            file: t.location.file.to_string(),
                            line: t.location.line,
                            column: t.location.column,
                        }),
                        start_nanos: t.start as u64,
                        duration_nanos: t.duration as u64,
                    })
                    .collect(),
            })
            .collect();

        Ok(proto::GetRemoteProfilingDataResponse { threads, now_nanos })
    }

    /// Resolves a database driver on this host, and installs it here when
    /// asked: the client runs a remote project's driver through this host and
    /// never one of its own.
    async fn handle_ensure_database_driver(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::EnsureDatabaseDriver>,
        cx: AsyncApp,
    ) -> Result<proto::EnsureDatabaseDriverResponse> {
        let drivers = this.read_with(&cx, |this, _| this.database_drivers.clone());
        let request = envelope.payload;
        let state = drivers
            .ensure(request.driver_id, request.install, &request.api_url)
            .await;
        Ok(proto::EnsureDatabaseDriverResponse { state: Some(state) })
    }

    async fn handle_get_directory_environment(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::GetDirectoryEnvironment>,
        mut cx: AsyncApp,
    ) -> Result<proto::DirectoryEnvironment> {
        let shell = task::shell_from_proto(envelope.payload.shell.context("missing shell")?)?;
        let directory = PathBuf::from(envelope.payload.directory);
        let environment = this
            .update(&mut cx, |this, cx| {
                this.environment.update(cx, |environment, cx| {
                    environment.local_directory_environment(&shell, directory.into(), cx)
                })
            })
            .await
            .context("failed to get directory environment")?
            .into_iter()
            .collect();
        Ok(proto::DirectoryEnvironment { environment })
    }

    /// Ends every terminal process and returns a flag per terminal that is set
    /// once its child has been collected, so that a server told to stop can
    /// wait for the children to go before it exits.
    pub fn close_all_terminals(&mut self) -> Vec<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.terminals.close_all()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn live_terminal_count(&self) -> usize {
        self.terminals.live_len()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn running_terminal_count(&self) -> usize {
        self.terminals.running_len()
    }

    async fn handle_create_terminal(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::CreateTerminal>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        this.update(&mut cx, |this, cx| {
            let session = this.session.clone();
            this.terminals.create(envelope.payload, session, cx)
        })?;
        Ok(proto::Ack {})
    }

    async fn handle_terminal_input(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::TerminalInput>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        this.update(&mut cx, |this, _| {
            this.terminals
                .input(envelope.payload.terminal_id, envelope.payload.data);
        });
        Ok(())
    }

    async fn handle_resize_terminal(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::ResizeTerminal>,
        mut cx: AsyncApp,
    ) -> Result<()> {
        this.update(&mut cx, |this, _| {
            this.terminals.resize(
                envelope.payload.terminal_id,
                envelope.payload.columns,
                envelope.payload.rows,
            );
        });
        Ok(())
    }

    async fn handle_close_terminal(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::CloseTerminal>,
        mut cx: AsyncApp,
    ) -> Result<proto::Ack> {
        this.update(&mut cx, |this, _| {
            this.terminals.close(envelope.payload.terminal_id);
        });
        Ok(proto::Ack {})
    }
}

fn prompt_to_proto(
    prompt: &project::LanguageServerPromptRequest,
) -> proto::language_server_prompt_request::Level {
    match prompt.level {
        PromptLevel::Info => proto::language_server_prompt_request::Level::Info(
            proto::language_server_prompt_request::Info {},
        ),
        PromptLevel::Warning => proto::language_server_prompt_request::Level::Warning(
            proto::language_server_prompt_request::Warning {},
        ),
        PromptLevel::Critical => proto::language_server_prompt_request::Level::Critical(
            proto::language_server_prompt_request::Critical {},
        ),
    }
}

fn find_venv_python(working_directory: &str) -> Option<std::path::PathBuf> {
    let wd = std::path::Path::new(working_directory);
    for dir_name in &[".venv", "venv", ".env", "env"] {
        let venv_dir = wd.join(dir_name);
        let has_pyvenv_cfg = venv_dir.join("pyvenv.cfg").is_file();
        let has_activate = venv_dir.join("bin").join("activate").is_file();
        if has_pyvenv_cfg || has_activate {
            let python = venv_dir.join("bin").join("python");
            if python.is_file() {
                return Some(python);
            }
            let python3 = venv_dir.join("bin").join("python3");
            if python3.is_file() {
                return Some(python3);
            }
        }
    }
    None
}
