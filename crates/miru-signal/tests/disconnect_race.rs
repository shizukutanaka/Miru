//! Regression coverage for the disconnect-cleanup race.
//!
//! Registration is replacement: a second connection may re-register a device_id
//! that is already present, swapping the registry entry to the new connection's
//! sender. When the *old* connection later disconnects, its cleanup must not
//! remove the entry that now belongs to the new connection. Conversely, the
//! current owner's disconnect must still remove the entry as before, and a
//! connection that never registered must leave the registry untouched.

use futures_util::{SinkExt, StreamExt};
use miru_common::message::{ConnectRequest, Msg, Register};
use std::process::{Child, Command};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

type TestWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_signal(rdv_port: u16, relay_port: u16) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .spawn()
        .expect("spawn signal server");
    ServerGuard(child)
}

async fn connect_ws(rdv_port: u16) -> TestWs {
    let url = format!("ws://127.0.0.1:{rdv_port}/ws");
    for _ in 0..100 {
        if let Ok((ws, _)) = tokio_tungstenite::connect_async(&url).await {
            return ws;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("signal server did not accept websocket connections");
}

async fn send_register(ws: &mut TestWs, device_id: &str) {
    let reg = Register {
        device_id: device_id.to_string(),
        pubkey: String::new(),
        pub_addr: None,
        pub_port: None,
        signature: None,
        signed_at_sec: None,
    };
    let json = serde_json::to_string(&Msg::Register(reg)).unwrap();
    ws.send(Message::Text(json)).await.unwrap();
}

async fn recv_msg(ws: &mut TestWs) -> Msg {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for server message")
            .expect("websocket ended")
            .expect("websocket error");
        match frame {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Ping(d) => ws.send(Message::Pong(d)).await.unwrap(),
            _ => {}
        }
    }
}

async fn register_response(rdv_port: u16, device_id: &str) -> (TestWs, Msg) {
    let mut ws = connect_ws(rdv_port).await;
    send_register(&mut ws, device_id).await;
    let response = recv_msg(&mut ws).await;
    (ws, response)
}

fn assert_register_ack(msg: Msg, device_id: &str) {
    match msg {
        Msg::RegisterAck(ack) => assert_eq!(ack.device_id, device_id),
        other => panic!("expected RegisterAck for {device_id}, got {other:?}"),
    }
}

/// Probe whether `target_id` is currently registered by issuing a Connect
/// from a fresh viewer connection. Returns true when the server answers with
/// a ConnectAck (device present), false on a 404 error (device absent).
async fn probe_registered(rdv_port: u16, target_id: &str) -> bool {
    let mut ws = connect_ws(rdv_port).await;
    let connect = ConnectRequest {
        target_id: target_id.to_string(),
        viewer_addr: "127.0.0.1".to_string(),
        viewer_port: 0,
    };
    let json = serde_json::to_string(&Msg::Connect(connect)).unwrap();
    ws.send(Message::Text(json)).await.unwrap();
    match recv_msg(&mut ws).await {
        Msg::ConnectAck(_) => true,
        Msg::Error(err) => {
            assert_eq!(err.code, 404, "unexpected error probing {target_id}");
            false
        }
        other => panic!("unexpected probe response for {target_id}: {other:?}"),
    }
}

/// Wait until the server has processed a client disconnect (the cleanup runs
/// asynchronously after the socket closes).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn stale_disconnect_does_not_remove_reregistered_entry() {
    let rdv_port = 39415;
    let relay_port = 39417;
    let _server = start_signal(rdv_port, relay_port);

    // Connection A registers device-x.
    let (conn_a, first) = register_response(rdv_port, "device-x").await;
    assert_register_ack(first, "device-x");

    // Connection B re-registers the same device_id, replacing the entry.
    let (_conn_b, second) = register_response(rdv_port, "device-x").await;
    assert_register_ack(second, "device-x");

    // The stale connection A disconnects. Its cleanup must not remove the
    // entry that now belongs to connection B.
    drop(conn_a);
    settle().await;

    assert!(
        probe_registered(rdv_port, "device-x").await,
        "stale disconnect removed the re-registered entry"
    );
}

#[tokio::test]
async fn current_owner_disconnect_still_removes_entry() {
    let rdv_port = 39515;
    let relay_port = 39517;
    let _server = start_signal(rdv_port, relay_port);

    let (conn_a, first) = register_response(rdv_port, "device-y").await;
    assert_register_ack(first, "device-y");

    // Re-register on a second connection so the entry belongs to conn_b.
    let (conn_b, second) = register_response(rdv_port, "device-y").await;
    assert_register_ack(second, "device-y");
    drop(conn_a);
    settle().await;

    // The current owner disconnects — the entry must be removed as before.
    drop(conn_b);
    settle().await;

    assert!(
        !probe_registered(rdv_port, "device-y").await,
        "owner disconnect must still remove its own entry"
    );
}

#[tokio::test]
async fn unregistered_connection_disconnect_leaves_registry_untouched() {
    let rdv_port = 39615;
    let relay_port = 39617;
    let _server = start_signal(rdv_port, relay_port);

    let (_owner, ack) = register_response(rdv_port, "device-z").await;
    assert_register_ack(ack, "device-z");

    // A connection that never registered anything disconnects.
    let transient = connect_ws(rdv_port).await;
    drop(transient);
    settle().await;

    assert!(
        probe_registered(rdv_port, "device-z").await,
        "unregistered disconnect must not affect other entries"
    );
}
