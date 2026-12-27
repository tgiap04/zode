use std::{net::TcpStream, sync::Arc};

use gpui::{AsyncApp, BorrowAppContext as _, Modifiers, TestAppContext, VisualTestContext};
use project::Project;
use rpc::TypedEnvelope;
use settings::{SettingsStore, SshPortForwardOption};
use workspace::AppState;

use super::*;

/// The other machine, answering only what the ports list asks of it.
#[derive(Default)]
struct FakeHost {
    ports: Vec<proto::HostPort>,
    unavailable: String,
    silent: bool,
    fails: bool,
    readings: usize,
    connections: usize,
}

async fn list_ports(
    this: Entity<FakeHost>,
    _: TypedEnvelope<proto::ListHostPorts>,
    mut cx: AsyncApp,
) -> Result<proto::ListHostPortsResponse> {
    let (response, silent, fails) = this.update(&mut cx, |this, _| {
        this.readings += 1;
        let response = proto::ListHostPortsResponse {
            ports: this.ports.clone(),
            unavailable: this.unavailable.clone(),
        };
        (response, this.silent, this.fails)
    });
    if fails {
        anyhow::bail!("the ports are already being read");
    }
    if silent {
        // A request never answered must not keep the fake host alive.
        drop(this);
        futures::future::pending::<()>().await;
    }
    Ok(response)
}

async fn connect_port(
    this: Entity<FakeHost>,
    _: TypedEnvelope<proto::ConnectHostPort>,
    mut cx: AsyncApp,
) -> Result<proto::Ack> {
    this.update(&mut cx, |this, _| this.connections += 1);
    Ok(proto::Ack {})
}

async fn ping(
    _: Entity<FakeHost>,
    _: TypedEnvelope<proto::Ping>,
    _: AsyncApp,
) -> Result<proto::Ack> {
    Ok(proto::Ack {})
}

fn port(number: u32, name: &str) -> proto::HostPort {
    proto::HostPort {
        port: number,
        process_name: name.to_string(),
        folder: "/srv/app".to_string(),
        started_by_zode: false,
    }
}

fn init_test(cx: &mut TestAppContext, server_cx: &mut TestAppContext) -> Arc<AppState> {
    cx.executor().allow_parking();
    server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
    cx.update(|cx| {
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        Project::init(&app_state.client, cx);
        crate::port_forward_hosts::init(cx);
        app_state
    })
}

/// A connection to a fake host; `lists` is whether its server knows of ports.
async fn connect(
    lists: bool,
    ports: Vec<proto::HostPort>,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<FakeHost>, Entity<RemoteClient>) {
    let (options, server, _) = RemoteClient::fake_server(cx, server_cx);
    let host = server_cx.new(|_| FakeHost {
        ports,
        ..FakeHost::default()
    });
    if lists {
        server.add_request_handler(host.downgrade(), list_ports);
    }
    server.add_request_handler(host.downgrade(), connect_port);
    server.add_request_handler(host.downgrade(), ping);
    let client = RemoteClient::connect_mock(options, cx).await;
    (host, client)
}

/// A window with a project on the host behind `client`, in front.
fn open_window<'a>(
    app_state: &Arc<AppState>,
    client: &Entity<RemoteClient>,
    cx: &'a mut TestAppContext,
) -> (Entity<MultiWorkspace>, &'a mut VisualTestContext) {
    let project = cx.update(|cx| {
        Project::remote(
            client.clone(),
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            false,
            cx,
        )
    });
    let app_state = app_state.clone();
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(None, project, app_state, window, cx));
        MultiWorkspace::new(workspace, window, cx)
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (multi_workspace, cx)
}

fn key_of(client: &Entity<RemoteClient>, cx: &mut TestAppContext) -> HostKey {
    cx.update(|cx| {
        HostKey::new(&client.read(cx).connection_options()).expect("a mock host has a key")
    })
}

fn list(key: &HostKey, cx: &mut TestAppContext) -> Option<PortList> {
    cx.update(|cx| HostPorts::global(cx).read(cx).list(key, cx))
}

fn numbers(list: &PortList) -> Vec<u16> {
    list.rows.iter().map(|row| row.port).collect()
}

fn row(key: &HostKey, number: u16, cx: &mut TestAppContext) -> PortRow {
    list(key, cx)
        .expect("the host is listed")
        .rows
        .into_iter()
        .find(|row| row.port == number)
        .expect("the port is listed")
}

fn read_again(cx: &mut TestAppContext) {
    cx.executor().advance_clock(SCAN_INTERVAL);
    cx.run_until_parked();
}

fn offers(
    multi_workspace: &Entity<MultiWorkspace>,
    cx: &mut VisualTestContext,
) -> Vec<NotificationId> {
    multi_workspace.read_with(cx, |multi_workspace, cx| {
        multi_workspace.workspace().read(cx).notification_ids()
    })
}

fn set_ports(host: &Entity<FakeHost>, ports: Vec<proto::HostPort>, cx: &mut TestAppContext) {
    host.update(cx, |host, _| host.ports = ports);
}

fn readings(host: &Entity<FakeHost>, cx: &mut TestAppContext) -> usize {
    host.read_with(cx, |host, _| host.readings)
}

fn reaches(local_port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", local_port)).is_ok()
}

/// Real sockets are answered by the system, not by the test's executor.
fn wait_for(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
async fn a_port_opened_after_the_connection_is_offered_once(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, vec![port(3000, "node")], cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    let name = list(&key, cx).expect("listed").host_name.to_string();

    assert_eq!(numbers(&list(&key, cx).expect("listed")), [3000]);
    assert_eq!(offers(&multi_workspace, cx), []);

    set_ports(
        &host,
        vec![port(3000, "node"), port(5173, "vite")],
        server_cx,
    );
    read_again(cx);
    let offered = offer_id(&name, 5173);
    assert_eq!(offers(&multi_workspace, cx), std::slice::from_ref(&offered));
    assert_eq!(row(&key, 5173, cx).local_port, None, "nothing is forwarded");
    assert_eq!(row(&key, 5173, cx).process_name, "vite");
    assert_eq!(row(&key, 5173, cx).folder, "/srv/app");

    multi_workspace.update(cx, |multi_workspace, cx| {
        multi_workspace
            .workspace()
            .clone()
            .update(cx, |workspace, cx| {
                workspace.dismiss_notification(&offered, cx)
            });
    });
    read_again(cx);
    assert_eq!(offers(&multi_workspace, cx), []);
    set_ports(&host, vec![port(3000, "node")], server_cx);
    read_again(cx);
    set_ports(
        &host,
        vec![port(3000, "node"), port(5173, "vite")],
        server_cx,
    );
    read_again(cx);
    assert_eq!(offers(&multi_workspace, cx), []);
}

#[gpui::test]
async fn system_ports_and_zodes_own_processes_are_listed_but_not_offered(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);

    let mut language_server = port(4000, "rust-analyzer");
    language_server.started_by_zode = true;
    set_ports(&host, vec![port(80, "nginx"), language_server], server_cx);
    read_again(cx);

    assert_eq!(numbers(&list(&key, cx).expect("listed")), [80, 4000]);
    assert_eq!(offers(&multi_workspace, cx), []);
}

#[gpui::test]
async fn a_burst_of_ports_offers_only_a_few(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);

    set_ports(
        &host,
        (3000..3050).map(|number| port(number, "x")).collect(),
        server_cx,
    );
    read_again(cx);
    assert_eq!(offers(&multi_workspace, cx).len(), MAX_OFFERS_AT_ONCE);
    read_again(cx);
    assert_eq!(offers(&multi_workspace, cx).len(), MAX_OFFERS_AT_ONCE);
}

#[gpui::test]
async fn the_setting_can_turn_offers_off(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let app_state = init_test(cx, server_cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.remote.offer_port_forwarding = Some(OfferPortForwarding::Never);
            });
        });
    });
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);

    set_ports(&host, vec![port(5173, "vite")], server_cx);
    read_again(cx);

    assert_eq!(numbers(&list(&key, cx).expect("listed")), [5173]);
    assert_eq!(offers(&multi_workspace, cx), []);
}

#[gpui::test]
async fn a_host_with_no_window_in_front_is_not_read(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    assert_eq!(readings(&host, server_cx), 1);
    read_again(cx);
    assert_eq!(readings(&host, server_cx), 2);

    cx.deactivate_window();
    for _ in 0..5 {
        read_again(cx);
    }
    assert_eq!(readings(&host, server_cx), 2);

    cx.update(|window, _| window.activate_window());
    read_again(cx);
    assert_eq!(readings(&host, server_cx), 3);
}

#[gpui::test]
async fn a_host_that_cannot_list_its_ports_is_asked_once(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    host.update(server_cx, |host, _| {
        host.unavailable = "lsof is not installed".into()
    });
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    for _ in 0..5 {
        read_again(cx);
    }

    assert_eq!(readings(&host, server_cx), 1);
    assert_eq!(
        list(&key, cx)
            .expect("listed")
            .unavailable
            .as_ref()
            .map(|reason| reason.as_ref()),
        Some("lsof is not installed")
    );
}

#[gpui::test]
async fn an_older_server_is_left_alone_and_the_list_says_why(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (_host, client) = connect(false, Vec::new(), cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    read_again(cx);

    let listed = list(&key, cx).expect("listed");
    assert_eq!(
        listed.unavailable.as_ref().map(|reason| reason.as_ref()),
        Some("The Zode server on this host is too old to list ports.")
    );
    assert!(listed.rows.is_empty());
    assert_eq!(offers(&multi_workspace, cx), []);
}

#[gpui::test]
async fn readings_never_overlap_and_a_silent_host_is_given_up_on(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, Vec::new(), cx, server_cx).await;
    host.update(server_cx, |host, _| host.silent = true);
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    for _ in 0..5 {
        read_again(cx);
    }
    assert_eq!(readings(&host, server_cx), 1);
    assert_eq!(list(&key, cx).expect("listed").unavailable, None);

    for _ in 0..10 {
        read_again(cx);
    }
    assert_eq!(readings(&host, server_cx), 1);
    assert_eq!(
        list(&key, cx)
            .expect("listed")
            .unavailable
            .as_ref()
            .map(|reason| reason.as_ref()),
        Some("The host did not answer.")
    );
}

/// Enough for the longest wait between two readings.
fn read_after_backing_off(cx: &mut TestAppContext) {
    cx.executor().advance_clock(SCAN_INTERVAL * 20);
    cx.run_until_parked();
}

fn unavailable(key: &HostKey, cx: &mut TestAppContext) -> Option<SharedString> {
    list(key, cx).expect("listed").unavailable
}

#[gpui::test]
async fn one_failed_reading_keeps_the_list_and_is_tried_again_later(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);

    host.update(server_cx, |host, _| host.fails = true);
    read_again(cx);
    assert_eq!(readings(&host, server_cx), 2);
    assert_eq!(unavailable(&key, cx), None);
    assert_eq!(numbers(&list(&key, cx).expect("listed")), [9]);

    read_again(cx);
    assert_eq!(readings(&host, server_cx), 2, "not at once");

    host.update(server_cx, |host, _| {
        host.fails = false;
        host.ports = vec![port(9, "node"), port(10, "vite")];
    });
    read_after_backing_off(cx);
    assert_eq!(numbers(&list(&key, cx).expect("listed")), [9, 10]);

    // Back to its usual pace.
    let before = readings(&host, server_cx);
    read_again(cx);
    assert_eq!(readings(&host, server_cx), before + 1);
}

#[gpui::test]
async fn failures_in_a_row_give_the_list_up_until_it_is_opened_again(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);

    host.update(server_cx, |host, _| host.fails = true);
    for _ in 0..10 {
        read_after_backing_off(cx);
    }
    assert_eq!(readings(&host, server_cx), 1 + MAX_FAILURES as usize);
    assert!(unavailable(&key, cx).is_some());
    assert!(list(&key, cx).expect("listed").rows.is_empty());

    host.update(server_cx, |host, _| host.fails = false);
    cx.dispatch_action(ShowPorts);
    cx.run_until_parked();
    assert_eq!(unavailable(&key, cx), None);
    assert_eq!(numbers(&list(&key, cx).expect("listed")), [9]);
}

#[gpui::test]
async fn a_forwarded_port_reaches_the_host_until_it_is_stopped(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (host, client) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    let ports = cx.update(|_, cx| HostPorts::global(cx));

    let local_port = ports
        .update(cx, |ports, cx| ports.forward(&key, 9, cx))
        .expect("forwarded");
    assert_eq!(row(&key, 9, cx).local_port, Some(local_port));
    let connection = TcpStream::connect(("127.0.0.1", local_port)).expect("the forward listens");
    wait_for(cx, |_| {
        host.read_with(server_cx, |host, _| host.connections) == 1
    });
    drop(connection);

    ports.update(cx, |ports, cx| ports.stop(&key, 9, cx));
    cx.run_until_parked();
    assert_eq!(row(&key, 9, cx).local_port, None);
    assert!(!reaches(local_port));
}

#[gpui::test]
async fn a_clicked_link_uses_the_forward_that_is_there_or_adds_one_to_the_list(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (_host, client) = connect(true, Vec::new(), cx, server_cx).await;
    let (_multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);
    let click = |port, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let forward = cx.global::<RemotePortForwarder>().0;
            forward(&client, port, cx).expect("a port here")
        })
    };

    let opened = click(45173, cx);
    assert_eq!(row(&key, 45173, cx).local_port, Some(opened));
    assert_eq!(click(45173, cx), opened);

    cx.update(|_, cx| {
        HostPorts::global(cx).update(cx, |ports, _| {
            let host = ports.hosts.get_mut(&key).expect("the host");
            host.configured.insert(45174, 9000);
        })
    });
    assert_eq!(click(45174, cx), 9000, "the settings forward it already");
}

#[gpui::test]
async fn two_windows_on_one_host_share_one_list_and_one_forward(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx, server_cx);
    let (first_host, first) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let (second_host, second) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let key = HostKey::named("one host");
    let first_window = cx.new(|_| ());
    let second_window = cx.new(|_| ());
    let ports = cx.update(HostPorts::global);
    ports.update(cx, |ports, cx| {
        ports.register(key.clone(), &first_window, first.clone(), cx);
        ports.register(key.clone(), &second_window, second.clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(numbers(&list(&key, cx).expect("listed")), [9]);
    assert_eq!(
        readings(&first_host, server_cx) + readings(&second_host, server_cx),
        1,
        "the host is read once, not once a window"
    );

    let local_port = ports
        .update(cx, |ports, cx| ports.forward(&key, 9, cx))
        .expect("forwarded");
    let again = ports
        .update(cx, |ports, cx| ports.forward(&key, 9, cx))
        .expect("forwarded already");
    assert_eq!(local_port, again);

    drop(first_window);
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(row(&key, 9, cx).local_port, Some(local_port));
    let _connection = TcpStream::connect(("127.0.0.1", local_port)).expect("still listening");
    wait_for(cx, |_| {
        second_host.read_with(server_cx, |host, _| host.connections) == 1
    });
    assert_eq!(
        first_host.read_with(server_cx, |host, _| host.connections),
        0
    );

    drop(second_window);
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(list(&key, cx), None);
    assert!(!reaches(local_port), "closing the last project ends it");
}

#[gpui::test]
async fn forwards_end_with_the_connection_and_come_back_with_the_next(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx, server_cx);
    let (_first_host, first) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let key = HostKey::named("one host");
    let first_window = cx.new(|_| ());
    let ports = cx.update(HostPorts::global);
    ports.update(cx, |ports, cx| {
        ports.register(key.clone(), &first_window, first.clone(), cx);
    });
    cx.run_until_parked();
    let local_port = ports
        .update(cx, |ports, cx| ports.forward(&key, 9, cx))
        .expect("forwarded");

    first.update(cx, |client, cx| client.force_server_not_running(cx));
    cx.run_until_parked();
    assert!(!reaches(local_port));
    assert_eq!(row(&key, 9, cx).local_port, None);
    assert!(
        ports
            .update(cx, |ports, cx| ports.forward(&key, 9, cx))
            .is_err()
    );

    let (_second_host, second) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let second_window = cx.new(|_| ());
    ports.update(cx, |ports, cx| {
        ports.register(key.clone(), &second_window, second.clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(row(&key, 9, cx).local_port, Some(local_port));
    assert!(reaches(local_port));
}

#[gpui::test]
async fn the_list_forwards_opens_and_stops_with_one_press(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let app_state = init_test(cx, server_cx);
    let (_host, client) = connect(true, vec![port(9, "node")], cx, server_cx).await;
    let (multi_workspace, cx) = open_window(&app_state, &client, cx);
    let key = key_of(&client, cx);

    cx.dispatch_action(ShowPorts);
    let shown = multi_workspace.read_with(cx, |multi_workspace, cx| {
        multi_workspace
            .workspace()
            .read(cx)
            .active_modal::<PortsModal>(cx)
            .is_some()
    });
    assert!(shown);

    press("forward-port-9", cx);
    let local_port = row(&key, 9, cx).local_port.expect("forwarded");

    press("open-port-9", cx);
    assert_eq!(
        cx.opened_url(),
        Some(format!("http://localhost:{local_port}"))
    );

    press("stop-port-9", cx);
    assert_eq!(row(&key, 9, cx).local_port, None);
}

fn press(selector: &'static str, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    let bounds = cx.debug_bounds(selector).expect("the button is drawn");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

#[test]
fn what_a_host_says_is_bounded_and_cleaned() {
    let mut ports: Vec<proto::HostPort> = vec![
        port(0, "zero"),
        port(70_000, "too large"),
        port(1, "a\u{202e}b\n\u{1b}c"),
        port(1, "the same port again"),
    ];
    ports.push(port(2, &"x".repeat(10_000)));
    ports.extend((3..5_000).map(|number| port(number, "n")));

    let listening = listening_of(ports);
    assert_eq!(listening.len(), MAX_PORTS);
    assert_eq!(listening[&1].process_name, "abc");
    assert_eq!(listening[&2].process_name.len(), MAX_NAME_CHARACTERS);
}

#[test]
fn only_forwards_to_the_host_itself_count_as_configured() {
    let forward = |local_port, remote_host: Option<&str>, remote_port| SshPortForwardOption {
        local_host: None,
        local_port,
        remote_host: remote_host.map(str::to_string),
        remote_port,
    };
    let options = RemoteConnectionOptions::Ssh(SshConnectionOptions {
        host: "box".into(),
        port_forwards: Some(vec![
            forward(8001, None, 80),
            forward(8002, Some("localhost"), 3000),
            forward(8003, Some("database.internal"), 5432),
        ]),
        ..Default::default()
    });
    assert_eq!(
        configured_forwards(&options),
        BTreeMap::from([(80, 8001), (3000, 8002)])
    );
}

#[test]
fn a_connections_own_setting_wins() {
    let options = |host: &str| {
        RemoteConnectionOptions::Ssh(SshConnectionOptions {
            host: host.into(),
            ..Default::default()
        })
    };
    let entry = |host: &str, offer| SshConnection {
        host: host.to_string(),
        offer_port_forwarding: offer,
        ..Default::default()
    };
    let settings = PortForwardingSettings {
        offer: OfferPortForwarding::Never,
        ssh_connections: vec![
            entry("asks", Some(OfferPortForwarding::Ask)),
            entry("silent", None),
        ],
    };
    assert!(settings.offers(&options("asks")));
    assert!(!settings.offers(&options("silent")));
    assert!(!settings.offers(&options("unknown")));
}
