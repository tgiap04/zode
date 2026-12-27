//! The ports programs listen on, on the machines the open projects are on. One
//! machine has one list and one set of forwards, however many windows are on
//! it, and nothing is forwarded without being asked for.

use i18n::{error_text, mark, t, tr, tr_message, translated};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Duration,
};

use anyhow::{Context as _, Result};
use futures::FutureExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity, Window, WindowHandle, actions,
};
use remote::{ConnectionState, RemoteClient, RemoteConnectionOptions, SshConnectionOptions};
use settings::{OfferPortForwarding, RegisterSetting, Settings, SettingsContent, SshConnection};
use workspace::{
    MultiWorkspace, RemotePortForwarder, Toast, Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

use crate::{
    HostProcesses, PortForwards,
    port_forward_list::{PortsIndicator, PortsModal},
};

actions!(
    execution_host,
    [
        /// Lists the ports that programs listen on on this project's host.
        ShowPorts
    ]
);

/// How often a host is read while a window on it is the active one.
const SCAN_INTERVAL: Duration = Duration::from_secs(3);
/// Readings that may fail one after the other before the list is given up.
const MAX_FAILURES: u32 = 5;
/// How long a host is given to answer before it is left alone.
const SCAN_TIMEOUT: Duration = Duration::from_secs(30);
/// Everything here is chosen by the other machine, so it is all bounded.
const MAX_PORTS: usize = 500;
const MAX_OFFERS_AT_ONCE: usize = 3;
const MAX_NAME_CHARACTERS: usize = 64;
const MAX_FOLDER_CHARACTERS: usize = 256;
const MAX_REASON_CHARACTERS: usize = 300;
/// Ports below this belong to the system's services.
const FIRST_UNPRIVILEGED_PORT: u16 = 1024;

#[derive(RegisterSetting)]
pub(crate) struct PortForwardingSettings {
    offer: OfferPortForwarding,
    ssh_connections: Vec<SshConnection>,
}

impl Settings for PortForwardingSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        Self {
            offer: content.remote.offer_port_forwarding.unwrap_or_default(),
            ssh_connections: content.remote.ssh_connections.clone().unwrap_or_default(),
        }
    }
}

impl PortForwardingSettings {
    fn offers(&self, options: &RemoteConnectionOptions) -> bool {
        let of_the_connection = match options {
            RemoteConnectionOptions::Ssh(options) => self
                .ssh_connections
                .iter()
                .filter(|connection| is_entry_for(connection, options))
                .find_map(|connection| connection.offer_port_forwarding),
            _ => None,
        };
        of_the_connection.unwrap_or(self.offer) == OfferPortForwarding::Ask
    }
}

fn is_entry_for(connection: &SshConnection, options: &SshConnectionOptions) -> bool {
    connection.host == options.host.to_string()
        && connection.username == options.username
        && connection.port == options.port
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(RemotePortForwarder(forward_for_link));
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, _: &ShowPorts, window, cx| {
            show_ports(workspace, window, cx);
        });
        let Some(window) = window else {
            return;
        };
        let project = workspace.project().clone();
        let Some(client) = project.read(cx).remote_client() else {
            return;
        };
        let options = client.read(cx).connection_options();
        let Some(key) = HostKey::new(&options) else {
            return;
        };
        HostPorts::global(cx).update(cx, |ports, cx| {
            ports.register(key.clone(), &project, client, cx)
        });
        let indicator = cx.new(|cx| PortsIndicator::new(key, cx));
        workspace.status_bar().update(cx, |status_bar, cx| {
            status_bar.add_right_item(indicator, window, cx);
        });
    })
    .detach();
}

fn show_ports(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let key = workspace
        .project()
        .read(cx)
        .remote_client()
        .and_then(|client| HostKey::new(&client.read(cx).connection_options()));
    let Some(key) = key else {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<PortForwardedToast>(),
                t("Ports are listed for a project on an SSH host or in a container."),
            )
            .autohide(),
            cx,
        );
        return;
    };
    let handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, |_, cx| PortsModal::new(key, handle, cx));
}

/// A machine whose ports are listed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HostKey(String);

impl HostKey {
    /// Only for connections whose ports are the machine's own: an SSH host or a
    /// container. A WSL distribution shares this machine's network already.
    pub(crate) fn new(options: &RemoteConnectionOptions) -> Option<Self> {
        match options {
            RemoteConnectionOptions::Ssh(options) => Some(Self(format!(
                "ssh:{}@{}:{}",
                options.username.as_deref().unwrap_or_default(),
                options.host.to_string(),
                options.port.unwrap_or(22),
            ))),
            RemoteConnectionOptions::Docker(options) => {
                Some(Self(format!("container:{}", options.container_id)))
            }
            #[cfg(test)]
            RemoteConnectionOptions::Mock(options) => Some(Self(format!("mock:{}", options.id))),
            // Not a `Wsl(_) | Relay(_)` arm: the `Mock` variant exists whenever
            // `remote` is built for tests, which this crate may not be.
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn named(name: &str) -> Self {
        Self(name.to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PortRow {
    pub(crate) port: u16,
    pub(crate) process_name: SharedString,
    pub(crate) folder: SharedString,
    pub(crate) local_port: Option<u16>,
    /// Forwarded by the connection's `port_forwards`, so not ours to stop.
    pub(crate) from_settings: bool,
    pub(crate) listening: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PortList {
    pub(crate) host_name: SharedString,
    pub(crate) rows: Vec<PortRow>,
    /// Why the ports cannot be listed.
    pub(crate) unavailable: Option<SharedString>,
    /// Whether the host has answered yet.
    pub(crate) read: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Listening {
    process_name: SharedString,
    folder: SharedString,
    started_by_zode: bool,
}

/// One project on a host, and the connection it reaches it by.
struct Member {
    owner: EntityId,
    client: WeakEntity<RemoteClient>,
    client_id: EntityId,
    connected: bool,
    _subscriptions: [Subscription; 2],
}

struct Host {
    name: SharedString,
    members: Vec<Member>,
    /// The connection forwards are carried by.
    carrier: EntityId,
    forwards: Entity<PortForwards>,
    /// What was turned on: the port there to the port it last had here.
    wanted: BTreeMap<u16, u16>,
    /// From the connection's `port_forwards`: the port there to the port here.
    configured: BTreeMap<u16, u16>,
    listening: BTreeMap<u16, Listening>,
    /// Ports that need no offer: those of the first reading and those offered
    /// since. `None` until the first reading.
    known: Option<HashSet<u16>>,
    unavailable: Option<SharedString>,
    /// Readings that failed one after the other.
    failures: u32,
    _reading: Task<()>,
}

#[derive(Default)]
pub(crate) struct HostPorts {
    hosts: HashMap<HostKey, Host>,
    /// A connection takes one `HostProcesses` for as long as it lives.
    processes: HashMap<EntityId, (Entity<HostProcesses>, Subscription)>,
}

struct GlobalHostPorts(Entity<HostPorts>);

impl Global for GlobalHostPorts {}

struct PortOffer;

struct PortForwardedToast;

impl HostPorts {
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(ports) = cx.try_global::<GlobalHostPorts>() {
            return ports.0.clone();
        }
        let ports = cx.new(|_| Self::default());
        cx.set_global(GlobalHostPorts(ports.clone()));
        ports
    }

    /// Adds `owner`'s connection to the machine `key` names, until `owner` is
    /// released.
    pub(crate) fn register<T: 'static>(
        &mut self,
        key: HostKey,
        owner: &Entity<T>,
        client: Entity<RemoteClient>,
        cx: &mut Context<Self>,
    ) {
        let owner_id = owner.entity_id();
        if self
            .hosts
            .get(&key)
            .is_some_and(|host| host.members.iter().any(|member| member.owner == owner_id))
        {
            return;
        }
        let processes = self.processes_of(&client, cx);
        let (options, state) = {
            let client = client.read(cx);
            (client.connection_options(), client.connection_state())
        };
        let member = Member {
            owner: owner_id,
            client: client.downgrade(),
            client_id: client.entity_id(),
            connected: state == ConnectionState::Connected,
            _subscriptions: [
                cx.observe_release(owner, move |this, _, cx| this.release(owner_id, cx)),
                cx.observe(&client, |this, client, cx| {
                    this.connection_changed(client, cx)
                }),
            ],
        };
        let host = self.hosts.entry(key.clone()).or_insert_with(|| {
            let forwards = cx.new(|_| PortForwards::kept(processes));
            Host {
                name: options.display_name().into(),
                members: Vec::new(),
                carrier: client.entity_id(),
                forwards,
                wanted: BTreeMap::new(),
                configured: configured_forwards(&options),
                listening: BTreeMap::new(),
                known: None,
                unavailable: None,
                failures: 0,
                _reading: Self::keep_reading(key.clone(), cx),
            }
        });
        host.members.push(member);
        self.refresh(&key, cx);
    }

    fn processes_of(
        &mut self,
        client: &Entity<RemoteClient>,
        cx: &mut Context<Self>,
    ) -> Entity<HostProcesses> {
        let id = client.entity_id();
        if let Some((processes, _)) = self.processes.get(&id) {
            return processes.clone();
        }
        let proto_client = client.read(cx).proto_client();
        let processes = cx.new(|cx| HostProcesses::new(proto_client, cx));
        let released = cx.observe_release(client, move |this, _, _| {
            this.processes.remove(&id);
        });
        self.processes.insert(id, (processes.clone(), released));
        processes
    }

    fn release(&mut self, owner: EntityId, cx: &mut Context<Self>) {
        let mut emptied = Vec::new();
        let mut changed = Vec::new();
        for (key, host) in &mut self.hosts {
            let before = host.members.len();
            host.members.retain(|member| member.owner != owner);
            if host.members.is_empty() {
                emptied.push(key.clone());
            } else if host.members.len() != before {
                changed.push(key.clone());
            }
        }
        // Dropping a host drops its forwards: closing the last project on it
        // ends them.
        for key in emptied {
            self.hosts.remove(&key);
        }
        for key in changed {
            self.refresh(&key, cx);
        }
        cx.notify();
    }

    fn connection_changed(&mut self, client: Entity<RemoteClient>, cx: &mut Context<Self>) {
        let client_id = client.entity_id();
        let connected = client.read(cx).connection_state() == ConnectionState::Connected;
        let mut changed = Vec::new();
        for (key, host) in &mut self.hosts {
            for member in &mut host.members {
                if member.client_id != client_id {
                    continue;
                }
                // A connection that is back may reach a newer server.
                if connected && !member.connected {
                    host.unavailable = None;
                    host.failures = 0;
                }
                member.connected = connected;
                changed.push(key.clone());
            }
        }
        for key in changed {
            self.refresh(&key, cx);
        }
    }

    /// Gives the forwards a connection that is alive, and opens those that were
    /// on; with no connection left, closes them and remembers which they were.
    fn refresh(&mut self, key: &HostKey, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get_mut(key) else {
            return;
        };
        let alive = |member: &&Member| {
            member
                .client
                .upgrade()
                .is_some_and(|client| !client.read(cx).is_disconnected())
        };
        let carrier = host
            .members
            .iter()
            .filter(alive)
            .max_by_key(|member| (member.connected, member.client_id == host.carrier))
            .map(|member| member.client_id);
        let Some(carrier) = carrier else {
            let open: Vec<u16> = host
                .forwards
                .read(cx)
                .forwarded()
                .map(|(port, _)| port)
                .collect();
            host.forwards.update(cx, |forwards, _| {
                for port in open {
                    forwards.stop(port);
                }
            });
            host.listening.clear();
            cx.notify();
            return;
        };
        let Some((processes, _)) = self.processes.get(&carrier) else {
            return;
        };
        let processes = processes.clone();
        host.carrier = carrier;
        host.forwards.update(cx, |forwards, cx| {
            forwards.set_processes(processes);
            for (port, local_port) in &mut host.wanted {
                match forwards.open(*port, *local_port, cx) {
                    Ok(opened) => *local_port = opened,
                    Err(error) => log::warn!("forwarding port {port} again failed: {error:#}"),
                }
            }
        });
        cx.notify();
    }

    /// Reads the host's ports for as long as the host is known, one reading at
    /// a time.
    fn keep_reading(key: HostKey, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(reading) = this.update(cx, |this, cx| this.next_reading(&key, cx)) else {
                    break;
                };
                if let Some((client, request)) = reading {
                    let answer = futures::select_biased! {
                        answer = request.fuse() => answer,
                        _ = cx.background_executor().timer(SCAN_TIMEOUT).fuse() => {
                            Err(anyhow::anyhow!(mark("The host did not answer.")))
                        }
                    };
                    if this
                        .update(cx, |this, cx| this.apply_reading(&key, client, answer, cx))
                        .is_err()
                    {
                        break;
                    }
                }
                let Ok(wait) = this.read_with(cx, |this, _| this.wait_before_reading(&key)) else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        })
    }

    /// Twice as long after each reading that failed.
    fn wait_before_reading(&self, key: &HostKey) -> Duration {
        let failures = self.hosts.get(key).map_or(0, |host| host.failures);
        SCAN_INTERVAL * 2u32.saturating_pow(failures)
    }

    /// Asks again about a host whose list was given up.
    pub(crate) fn retry(&mut self, key: &HostKey, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get_mut(key) else {
            return;
        };
        if host.unavailable.take().is_some() {
            host._reading = Self::keep_reading(key.clone(), cx);
            cx.notify();
        }
    }

    /// The request to send now: none while the host cannot be read, is not
    /// connected, or, after the first reading, has no window in front.
    fn next_reading(
        &self,
        key: &HostKey,
        cx: &mut App,
    ) -> Option<(
        WeakEntity<RemoteClient>,
        impl Future<Output = Result<proto::ListHostPortsResponse>> + use<>,
    )> {
        let host = self.hosts.get(key)?;
        if host.unavailable.is_some() {
            return None;
        }
        if host.known.is_some() && host.active_window(cx).is_none() {
            return None;
        }
        let client = host
            .members
            .iter()
            .filter(|member| member.connected)
            .max_by_key(|member| member.client_id == host.carrier)?
            .client
            .upgrade()?;
        let request = client
            .read(cx)
            .proto_client()
            .request(proto::ListHostPorts {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
            });
        Some((client.downgrade(), request))
    }

    fn apply_reading(
        &mut self,
        key: &HostKey,
        client: WeakEntity<RemoteClient>,
        answer: Result<proto::ListHostPortsResponse>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.hosts.get_mut(key) else {
            return;
        };
        let response = match answer {
            Ok(response) => response,
            Err(error) => {
                // A request lost to a dropped connection says nothing about
                // the host.
                let connected = client.upgrade().is_some_and(|client| {
                    client.read(cx).connection_state() == ConnectionState::Connected
                });
                if connected {
                    log::warn!("listing the ports of {} failed: {error:#}", host.name);
                    let error = format!("{error:#}");
                    host.failures += 1;
                    // A host that has answered before is likely to again.
                    if is_unknown_to_the_server(&error)
                        || host.known.is_none()
                        || host.failures >= MAX_FAILURES
                    {
                        host.give_up(reason_of(&error));
                        cx.notify();
                    }
                }
                return;
            }
        };
        if !response.unavailable.is_empty() {
            host.give_up(reason_of(&response.unavailable));
            cx.notify();
            return;
        }
        host.failures = 0;

        let listening = listening_of(response.ports);
        let changed = listening != host.listening || host.known.is_none();
        host.listening = listening;
        if changed {
            cx.notify();
        }

        let Some(known) = &mut host.known else {
            host.known = Some(host.listening.keys().copied().collect());
            return;
        };
        let offers = client.upgrade().is_some_and(|client| {
            PortForwardingSettings::get_global(cx).offers(&client.read(cx).connection_options())
        });
        let mut offered = Vec::new();
        for (port, listening) in &host.listening {
            if known.contains(port) {
                continue;
            }
            let offerable = offers
                && *port >= FIRST_UNPRIVILEGED_PORT
                && !listening.started_by_zode
                && !host.configured.contains_key(port)
                && !host.wanted.contains_key(port);
            if offerable {
                offered.push((*port, listening.process_name.clone()));
            } else {
                known.insert(*port);
            }
        }
        if offered.is_empty() {
            return;
        }
        // With no window to show it in, the offer waits for one.
        let Some(window) = host.active_window(cx) else {
            return;
        };
        let Some(known) = &mut host.known else {
            return;
        };
        // Past the first few, a burst of ports is only listed.
        known.extend(offered.iter().map(|(port, _)| *port));
        offered.truncate(MAX_OFFERS_AT_ONCE);
        let host_name = host.name.clone();
        let key = key.clone();
        cx.defer(move |cx| {
            for (port, process_name) in offered {
                offer(window, key.clone(), &host_name, port, &process_name, cx);
            }
        });
    }

    pub(crate) fn list(&self, key: &HostKey, cx: &App) -> Option<PortList> {
        let host = self.hosts.get(key)?;
        let forwards = host.forwards.read(cx);
        let mut ports: Vec<u16> = host
            .listening
            .keys()
            .chain(host.wanted.keys())
            .chain(host.configured.keys())
            .copied()
            .collect();
        ports.sort_unstable();
        ports.dedup();
        let rows = ports
            .into_iter()
            .map(|port| {
                let listening = host.listening.get(&port);
                let configured = host.configured.get(&port).copied();
                PortRow {
                    port,
                    process_name: listening
                        .map(|listening| listening.process_name.clone())
                        .unwrap_or_default(),
                    folder: listening
                        .map(|listening| listening.folder.clone())
                        .unwrap_or_default(),
                    local_port: configured.or_else(|| forwards.local_port(port)),
                    from_settings: configured.is_some(),
                    listening: listening.is_some(),
                }
            })
            .collect();
        Some(PortList {
            host_name: host.name.clone(),
            rows,
            unavailable: host.unavailable.clone(),
            read: host.known.is_some(),
        })
    }

    /// Forwards `port` of the host here and keeps it forwarded until stopped;
    /// returns the port it has on this machine.
    pub(crate) fn forward(
        &mut self,
        key: &HostKey,
        port: u16,
        cx: &mut Context<Self>,
    ) -> Result<u16> {
        let host = self
            .hosts
            .get_mut(key)
            .context(mark("the project on that host is closed"))?;
        anyhow::ensure!(
            host.members.iter().any(|member| member
                .client
                .upgrade()
                .is_some_and(|client| !client.read(cx).is_disconnected())),
            tr_message!("the connection to {name} has ended", name = host.name)
        );
        let preferred = host.wanted.get(&port).copied().unwrap_or(port);
        let local_port = host
            .forwards
            .update(cx, |forwards, cx| forwards.open(port, preferred, cx))?;
        host.wanted.insert(port, local_port);
        cx.notify();
        Ok(local_port)
    }

    pub(crate) fn stop(&mut self, key: &HostKey, port: u16, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get_mut(key) else {
            return;
        };
        host.wanted.remove(&port);
        host.forwards.update(cx, |forwards, _| {
            forwards.stop(port);
        });
        cx.notify();
    }
}

impl Host {
    fn give_up(&mut self, reason: SharedString) {
        self.unavailable = Some(reason);
        self.failures = 0;
        self.listening.clear();
    }

    /// The active window, when the project it shows is on this host.
    fn active_window(&self, cx: &mut App) -> Option<WindowHandle<MultiWorkspace>> {
        let window = cx.active_window()?.downcast::<MultiWorkspace>()?;
        // The system can still name a window when the app is not in front.
        if window.is_active(cx) != Some(true) {
            return None;
        }
        let multi_workspace = window.read(cx).ok()?;
        let client = multi_workspace
            .workspace()
            .read(cx)
            .project()
            .read(cx)
            .remote_client()?;
        self.members
            .iter()
            .any(|member| member.client_id == client.entity_id())
            .then_some(window)
    }
}

/// The port here that a link to `port` of `client`'s machine is to open: one
/// that is forwarded already, else a forward that is listed like any other.
fn forward_for_link(client: &Entity<RemoteClient>, port: u16, cx: &mut App) -> Result<u16> {
    let key = HostKey::new(&client.read(cx).connection_options())
        .context(mark("this connection cannot forward ports"))?;
    HostPorts::global(cx).update(cx, |ports, cx| {
        let configured = ports
            .hosts
            .get(&key)
            .and_then(|host| host.configured.get(&port).copied());
        match configured {
            Some(local_port) => Ok(local_port),
            None => ports.forward(&key, port, cx),
        }
    })
}

/// Forwards `port` and says in `workspace` where it can now be reached.
pub(crate) fn forward_and_report(
    workspace: &WeakEntity<Workspace>,
    key: &HostKey,
    port: u16,
    cx: &mut App,
) {
    let ports = HostPorts::global(cx);
    let (forwarded, host_name) = ports.update(cx, |ports, cx| {
        let forwarded = ports.forward(key, port, cx);
        let host_name = ports
            .hosts
            .get(key)
            .map(|host| host.name.clone())
            .unwrap_or_default();
        (forwarded, host_name)
    });
    let message = match forwarded {
        Ok(local_port) => {
            tr!(
                "Port {port} on {host} is reachable here at localhost:{local_port}",
                port,
                host = host_name,
                local_port
            )
        }
        Err(error) => tr!(
            "Couldn't forward port {port}: {error}",
            port,
            error = error_text(&error)
        ),
    };
    let shown = workspace.update(cx, |workspace, cx| {
        workspace.show_toast(
            Toast::new(
                NotificationId::composite::<PortForwardedToast>(port as usize),
                message,
            )
            .autohide(),
            cx,
        )
    });
    if let Err(error) = shown {
        log::debug!("the window asking for port {port} is gone: {error:#}");
    }
}

pub(crate) fn offer_id(host_name: &str, port: u16) -> NotificationId {
    NotificationId::composite::<PortOffer>(SharedString::from(format!("{host_name}:{port}")))
}

fn offer(
    window: WindowHandle<MultiWorkspace>,
    key: HostKey,
    host_name: &SharedString,
    port: u16,
    process_name: &str,
    cx: &mut App,
) {
    let program = if process_name.is_empty() {
        t("A program").to_string()
    } else {
        process_name.to_string()
    };
    let message = tr!(
        "{program} is listening on port {port} on {host}.",
        program,
        port,
        host = host_name
    );
    let title = tr!("Port {port} on {host}", port, host = host_name);
    let id = offer_id(host_name, port);
    let shown = window.update(cx, |multi_workspace, _, cx| {
        multi_workspace.workspace().update(cx, |workspace, cx| {
            let handle = cx.weak_entity();
            workspace.show_notification(id, cx, |cx| {
                cx.new(|cx| {
                    MessageNotification::new(message, cx)
                        .with_title(title)
                        .primary_message(t("Forward"))
                        .primary_on_click(move |_, cx| {
                            forward_and_report(&handle, &key, port, cx);
                        })
                })
            });
        })
    });
    if let Err(error) = shown {
        log::debug!("the window to offer port {port} in is gone: {error:#}");
    }
}

/// What the host said, fit to show: bounded in number and length, with nothing
/// that could rearrange the text around it.
fn listening_of(ports: Vec<proto::HostPort>) -> BTreeMap<u16, Listening> {
    let mut listening = BTreeMap::new();
    for port in ports {
        if listening.len() == MAX_PORTS {
            break;
        }
        let Some(number) = u16::try_from(port.port).ok().filter(|number| *number != 0) else {
            continue;
        };
        listening.entry(number).or_insert_with(|| Listening {
            process_name: clean(&port.process_name, MAX_NAME_CHARACTERS),
            folder: clean(&port.folder, MAX_FOLDER_CHARACTERS),
            started_by_zode: port.started_by_zode,
        });
    }
    listening
}

fn clean(text: &str, max_characters: usize) -> SharedString {
    text.chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    character,
                    '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                )
        })
        .take(max_characters)
        .collect::<String>()
        .into()
}

fn is_unknown_to_the_server(error: &str) -> bool {
    // What a server says to a message it does not know.
    error.contains("no handler registered")
}

fn reason_of(error: &str) -> SharedString {
    if is_unknown_to_the_server(error) {
        return t("The Zode server on this host is too old to list ports.").into();
    }
    clean(translated(error).unwrap_or(error), MAX_REASON_CHARACTERS)
}

/// The forwards the connection's `port_forwards` already make to the host
/// itself.
fn configured_forwards(options: &RemoteConnectionOptions) -> BTreeMap<u16, u16> {
    let RemoteConnectionOptions::Ssh(options) = options else {
        return BTreeMap::new();
    };
    options
        .port_forwards
        .iter()
        .flatten()
        .filter(|forward| {
            matches!(
                forward.remote_host.as_deref(),
                None | Some("localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
            )
        })
        .map(|forward| (forward.remote_port, forward.local_port))
        .collect()
}

#[cfg(test)]
#[path = "port_forward_hosts_tests.rs"]
mod tests;
