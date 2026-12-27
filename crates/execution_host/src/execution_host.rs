//! Running a project's builds, terminals and language servers on another
//! machine while its code stays on this one.

mod connection_probe;
mod execution_indicator;
mod execution_session;
mod host_directory;
mod host_process;
mod host_terminals;
mod hosted_language_servers;
mod lsp_uri_rewrite;
mod mirror_sync;
mod path_mapping;
mod port_forward;
mod port_forward_hosts;
mod port_forward_list;

pub use execution_indicator::ExecutionIndicator;
pub use execution_session::{
    ExecutionHosts, ExecutionSession, HostError, IDLE_DISCONNECT, MirrorWorktree, SessionLease,
    mirror_id,
};
pub use host_directory::{HostDirectory, RelayHostDirectory};
pub use host_process::{HostProcess, HostProcesses, HostStdin};
pub use host_terminals::{
    PrepareTask, local_path_like_target, open_host_terminal_link, open_shell_on_host,
    spawn_task_on_host,
};
pub use hosted_language_servers::launch_language_server;
pub use mirror_sync::{MirrorSync, SyncStatus};
pub use path_mapping::PathMapping;
pub use port_forward::PortForwards;
pub use port_forward_hosts::ShowPorts;

use i18n::{Message, error_text, t, tr, tr_message};
use std::time::Instant;

use futures::FutureExt as _;
use gpui::{App, AppContext as _, ClipboardItem, Context};
use workspace::{
    Toast, Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};
use zode_actions::execution_host::{ForwardPort, MeasureConnection};

use crate::connection_probe::{Probe, run_probe};

pub fn init(cx: &mut App) {
    ExecutionHosts::set_global(
        std::rc::Rc::new(RelayHostDirectory),
        None,
        IDLE_DISCONNECT,
        cx,
    );
    cx.set_global(project::lsp_store::GlobalLanguageServerLauncher(
        std::sync::Arc::new(launch_language_server),
    ));
    port_forward_hosts::init(cx);
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, _: &MeasureConnection, _window, cx| {
            measure_connection(workspace, cx);
        });
        workspace.register_action(|workspace, action: &ForwardPort, _window, cx| {
            forward_port(workspace, action.clone(), cx);
        });
        let (Some(window), Some(hosts)) = (window, ExecutionHosts::try_global(cx)) else {
            return;
        };
        let project = workspace.project().clone();
        hosts.update(cx, |hosts, _| hosts.register_project(&project));
        let project = project.downgrade();
        let indicator = cx.new(|cx| ExecutionIndicator::new(project, hosts, cx));
        workspace.status_bar().update(cx, |status_bar, cx| {
            status_bar.add_right_item(indicator, window, cx);
        });
    })
    .detach();
}

struct ConnectionMeasurement;

fn measure_connection(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let id = NotificationId::unique::<ConnectionMeasurement>();
    let Some(remote_client) = workspace.project().read(cx).remote_client() else {
        workspace.show_toast(
            Toast::new(
                id,
                t("Open a project on the other machine first (Open a Project on…), then measure from its window."),
            ),
            cx,
        );
        return;
    };
    let remote_client = remote_client.read(cx);
    let host = remote_client.connection_options().display_name();
    let client = remote_client.proto_client();
    workspace.show_toast(
        Toast::new(
            id.clone(),
            tr!(
                "Measuring the connection to {host}; this takes about a minute…",
                host
            ),
        ),
        cx,
    );

    let send = move |probe: Probe| {
        client
            .request(proto::ProbeConnection {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                payload: vec![0; probe.payload_bytes],
                reply_bytes: probe.reply_bytes as u64,
                write_to_disk: probe.write_to_disk,
            })
            .map(|response| response.map(drop))
            .boxed()
    };
    // Only waits on requests, so the foreground thread is not held up.
    cx.spawn(async move |workspace, cx| {
        let text = match run_probe(&send, &Instant::now).await {
            Ok(report) => report.render(&host),
            Err(error) => tr_message!(
                "Measuring the connection to {host} failed: {error}",
                host,
                error = Message::of(&error)
            ),
        };
        log::info!("{text}");
        workspace
            .update(cx, |workspace, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.shown().to_string()));
                workspace.dismiss_notification(&id, cx);
                workspace.show_notification(id, cx, |cx| {
                    cx.new(|cx| {
                        MessageNotification::new(
                            format!("{text:#}\n\n{}", t("Copied to the clipboard.")),
                            cx,
                        )
                        .with_title(t("Connection measurement"))
                    })
                });
            })
            .ok();
    })
    .detach();
}

struct PortForwarded;

fn forward_port(workspace: &mut Workspace, action: ForwardPort, cx: &mut Context<Workspace>) {
    let Some(hosts) = ExecutionHosts::try_global(cx) else {
        return;
    };
    let project = workspace.project().clone();
    let session = hosts.update(cx, |hosts, cx| hosts.session(&project, &action.host, cx));
    cx.spawn(async move |workspace, cx| {
        let forwarded = async {
            let session = session.await?;
            cx.update(|cx| session.update(cx, |session, cx| session.forward_port(action.port, cx)))
                .await
        }
        .await;
        let message = match forwarded {
            Ok(local_port) => tr!(
                "Port {port} on {host} is reachable here at 127.0.0.1:{local_port}",
                port = action.port,
                host = action.host,
                local_port
            ),
            Err(error) => tr!(
                "Couldn't forward port {port} from {host}: {error}",
                port = action.port,
                host = action.host,
                error = error_text(&error)
            ),
        };
        workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(
                        NotificationId::composite::<PortForwarded>(action.port as usize),
                        message,
                    ),
                    cx,
                )
            })
            .ok();
    })
    .detach();
}
