use std::{
    io::{Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    time::{Duration, Instant},
};

use futures::FutureExt as _;
use gpui::{AppContext as _, TestAppContext};

use super::*;
use crate::host_process::tests::{FakeHost, Sent, setup};

/// Lets this side and the test's threads take turns until `done` holds.
fn wait_for(cx: &mut TestAppContext, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn forwards(cx: &mut TestAppContext) -> (std::sync::Arc<FakeHost>, Entity<PortForwards>) {
    let (host, processes) = setup(cx);
    let forwards = cx.new(|_| PortForwards::new(processes));
    (host, forwards)
}

fn open_forward(forwards: &Entity<PortForwards>, remote_port: u16, cx: &mut TestAppContext) -> u16 {
    let forwarding = forwards.update(cx, |forwards, cx| forwards.forward(remote_port, cx));
    let mut forwarding = Box::pin(forwarding.fuse());
    let mut port = None;
    wait_for(cx, || {
        port = (&mut forwarding).now_or_never().map(|port| port.unwrap());
        port.is_some()
    });
    port.unwrap_or_default()
}

#[test]
fn a_forward_is_bound_to_this_machines_loopback() {
    let (listener, port) = bind_loopback(0).unwrap();
    let address = listener.local_addr().unwrap();
    assert!(address.ip().is_loopback());
    assert_eq!(address.port(), port);
}

#[test]
fn a_forward_does_not_shadow_a_service_listening_here() {
    // A server on every address, as many dev servers are: binding the
    // loopback address of the same port would win over it for local clients.
    let service = TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let taken = service.local_addr().unwrap().port();
    let (_listener, port) = bind_loopback(taken).unwrap();
    assert_ne!(port, taken);
}

#[test]
fn the_same_number_is_used_when_nothing_here_has_it() {
    let free = {
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        probe.local_addr().unwrap().port()
    };
    let (_listener, port) = bind_loopback(free).unwrap();
    assert_eq!(port, free);
}

#[gpui::test]
async fn a_client_that_stops_sending_still_gets_the_answer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (host, forwards) = forwards(cx);
    host.answer_ok();
    let local_port = open_forward(&forwards, 9, cx);

    let client = std::thread::spawn(move || {
        let mut connection = TcpStream::connect(("127.0.0.1", local_port)).unwrap();
        connection.write_all(b"hello").unwrap();
        connection.shutdown(Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        connection.read_to_end(&mut answer).unwrap();
        answer
    });

    wait_for(cx, || {
        host.sent()
            .iter()
            .any(|sent| matches!(sent, Sent::Input { close: true, .. }))
    });
    // The other machine has not answered yet: the connection must still be there.
    for _ in 0..5 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(host.kills().is_empty(), "half-closing is not hanging up");

    host.deliver(
        proto::HostProcessOutput {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            process_id: 0,
            data: b"HELLO".to_vec(),
            stderr: false,
        },
        cx,
    )
    .await;
    host.deliver(
        proto::HostProcessExited {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            process_id: 0,
            code: None,
        },
        cx,
    )
    .await;
    wait_for(cx, || client.is_finished());
    assert_eq!(client.join().unwrap(), b"HELLO");
}

#[gpui::test]
async fn connections_beyond_the_cap_are_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (host, forwards) = forwards(cx);
    for _ in 0..MAX_CONNECTIONS {
        host.answer_never();
    }
    let local_port = open_forward(&forwards, 9, cx);

    let mut connections = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        connections.push(TcpStream::connect(("127.0.0.1", local_port)).unwrap());
    }
    wait_for(cx, || host.request_count() == MAX_CONNECTIONS);

    let mut extra = TcpStream::connect(("127.0.0.1", local_port)).unwrap();
    // Not a blocking read: this thread is the one that lets the other side run.
    extra.set_nonblocking(true).unwrap();
    let mut buffer = [0; 1];
    wait_for(cx, || match extra.read(&mut buffer) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => error.kind() != std::io::ErrorKind::WouldBlock,
    });
    assert_eq!(host.request_count(), MAX_CONNECTIONS);
}

#[gpui::test]
async fn a_forward_nobody_uses_is_closed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_host, forwards) = forwards(cx);
    let local_port = open_forward(&forwards, 9, cx);
    assert_eq!(
        forwards.read_with(cx, |forwards, _| forwards.forwards.len()),
        1
    );

    cx.executor()
        .advance_clock(IDLE_CLOSE + Duration::from_secs(1));
    cx.run_until_parked();

    assert_eq!(
        forwards.read_with(cx, |forwards, _| forwards.forwards.len()),
        0
    );
    assert!(TcpStream::connect(("127.0.0.1", local_port)).is_err());
}

#[gpui::test]
async fn a_stopped_forward_closes_its_listener_and_its_connections(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (host, forwards) = forwards(cx);
    host.answer_ok();
    let local_port = open_forward(&forwards, 9, cx);
    let mut connection = TcpStream::connect(("127.0.0.1", local_port)).unwrap();
    connection.set_nonblocking(true).unwrap();
    wait_for(cx, || host.request_count() == 1);

    assert!(forwards.update(cx, |forwards, _| forwards.stop(9)));
    let mut buffer = [0; 1];
    wait_for(cx, || match connection.read(&mut buffer) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => error.kind() != std::io::ErrorKind::WouldBlock,
    });
    assert!(TcpStream::connect(("127.0.0.1", local_port)).is_err());
    assert_eq!(host.kills().len(), 1, "the connection there is ended too");
    assert!(!forwards.update(cx, |forwards, _| forwards.stop(9)));
}

#[gpui::test]
async fn a_kept_forward_is_not_closed_for_being_idle(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_host, processes) = setup(cx);
    let forwards = cx.new(|_| PortForwards::kept(processes));
    let local_port = open_forward(&forwards, 9, cx);

    cx.executor().advance_clock(IDLE_CLOSE * 3);
    cx.run_until_parked();

    assert_eq!(
        forwards.read_with(cx, |forwards, _| forwards.local_port(9)),
        Some(local_port)
    );
    assert!(TcpStream::connect(("127.0.0.1", local_port)).is_ok());
}

#[gpui::test]
async fn new_connections_go_to_the_server_reached_now(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (first, forwards) = forwards(cx);
    let (second, processes) = setup(cx);
    second.answer_ok();
    let local_port = open_forward(&forwards, 9, cx);

    forwards.update(cx, |forwards, _| forwards.set_processes(processes));
    let _connection = TcpStream::connect(("127.0.0.1", local_port)).unwrap();

    wait_for(cx, || second.request_count() == 1);
    assert_eq!(first.request_count(), 0);
}

#[gpui::test]
async fn a_forward_can_ask_for_the_local_port_it_had(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_host, forwards) = forwards(cx);
    let preferred = {
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        probe.local_addr().unwrap().port()
    };
    let local_port = forwards
        .update(cx, |forwards, cx| forwards.open(9, preferred, cx))
        .unwrap();
    assert_eq!(local_port, preferred);
    assert_eq!(
        forwards.read_with(cx, |forwards, _| forwards.forwarded().collect::<Vec<_>>()),
        [(9, preferred)]
    );
}
