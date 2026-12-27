//! The TCP ports this user's programs listen on here, for the machine on the
//! other end of the connection to offer to reach them.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use gpui::{AppContext as _, AsyncApp, Entity};
use process_footprint::listening_ports::{self, ListeningPort};
use rpc::TypedEnvelope;

use crate::headless_project::HeadlessProject;

/// A machine with more listening ports than this has the rest left out.
const MAX_PORTS: usize = 500;

/// What is known of the process behind a port.
struct Holder {
    name: String,
    folder: Option<PathBuf>,
    parent: Option<u32>,
}

/// Held for as long as one reading of the ports runs, so that two never do.
struct Reading(Arc<AtomicBool>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) async fn handle_list_host_ports(
    this: Entity<HeadlessProject>,
    _envelope: TypedEnvelope<proto::ListHostPorts>,
    cx: AsyncApp,
) -> Result<proto::ListHostPortsResponse> {
    let reading = this.read_with(&cx, |this, _| this.reading_ports.clone());
    anyhow::ensure!(
        !reading.swap(true, Ordering::AcqRel),
        "the ports are already being read"
    );
    // Released by the work itself, not by this request: a request that is
    // given up on leaves the reading running.
    let reading = Reading(reading);
    Ok(cx
        .background_spawn(async move {
            let _reading = reading;
            list_ports()
        })
        .await)
}

fn list_ports() -> proto::ListHostPortsResponse {
    match listening_ports::own_listening_ports() {
        Ok(ports) => {
            let holders = holders(&ports);
            proto::ListHostPortsResponse {
                ports: describe(ports, &holders, std::process::id()),
                unavailable: String::new(),
            }
        }
        Err(error) => proto::ListHostPortsResponse {
            ports: Vec::new(),
            unavailable: format!("{error:#}"),
        },
    }
}

fn holders(ports: &[ListeningPort]) -> HashMap<u32, Holder> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pids: Vec<Pid> = ports.iter().map(|port| Pid::from_u32(port.pid)).collect();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    pids.iter()
        .filter_map(|pid| {
            let process = system.process(*pid)?;
            Some((
                pid.as_u32(),
                Holder {
                    name: process.name().to_string_lossy().into_owned(),
                    folder: process.cwd().map(PathBuf::from),
                    parent: process.parent().map(Pid::as_u32),
                },
            ))
        })
        .collect()
}

/// One entry per port. This server's own sockets, those of other copies of it
/// and the SSH daemon's are not ports anyone wants to reach.
fn describe(
    ports: Vec<ListeningPort>,
    holders: &HashMap<u32, Holder>,
    server: u32,
) -> Vec<proto::HostPort> {
    let mut described = Vec::new();
    let mut listed = HashSet::new();
    for port in ports {
        if described.len() == MAX_PORTS {
            break;
        }
        let holder = holders.get(&port.pid);
        let name = holder.map_or(port.process_name.as_str(), |holder| holder.name.as_str());
        // Linux keeps only the first fifteen bytes of a process's name.
        if port.pid == server
            || name.starts_with("zode-remote-ser")
            || name.starts_with("sshd")
            || !listed.insert(port.port)
        {
            continue;
        }
        described.push(proto::HostPort {
            port: u32::from(port.port),
            process_name: name.to_string(),
            folder: holder
                .and_then(|holder| holder.folder.as_ref())
                .map(|folder| folder.to_string_lossy().into_owned())
                .unwrap_or_default(),
            started_by_zode: holder.and_then(|holder| holder.parent) == Some(server),
        });
    }
    described
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(port: u16, pid: u32, name: &str) -> ListeningPort {
        ListeningPort {
            port,
            pid,
            process_name: name.into(),
            identity: None,
        }
    }

    fn holder(name: &str, parent: u32) -> Holder {
        Holder {
            name: name.into(),
            folder: Some(PathBuf::from("/srv/app")),
            parent: Some(parent),
        }
    }

    #[test]
    fn the_server_and_the_ssh_daemon_are_left_out() {
        let holders = HashMap::from([
            (10, holder("zode-remote-ser", 1)),
            (20, holder("sshd-session", 1)),
            (30, holder("node", 1)),
            (40, holder("codelldb", 10)),
        ]);
        let ports = vec![
            port(2000, 10, "zode-remote-ser"),
            port(2001, 99, "zode-remote-server-stable-1.2.3"),
            port(6010, 20, "sshd-session"),
            port(3000, 30, "node"),
            port(3000, 31, "node"),
            port(4000, 40, "codelldb"),
            port(5000, 0, ""),
        ];
        let described = describe(ports, &holders, 10);
        let numbers: Vec<_> = described.iter().map(|port| port.port).collect();
        assert_eq!(numbers, [3000, 4000, 5000]);
        assert_eq!(described[0].process_name, "node");
        assert_eq!(described[0].folder, "/srv/app");
        assert!(!described[0].started_by_zode);
        assert!(described[1].started_by_zode, "a child of the server");
        assert_eq!(described[2].folder, "", "nothing is known of it");
    }

    #[test]
    fn the_count_is_bounded() {
        let ports = (1..=u16::MAX).map(|number| port(number, 0, "")).collect();
        assert_eq!(describe(ports, &HashMap::new(), 1).len(), MAX_PORTS);
    }
}
