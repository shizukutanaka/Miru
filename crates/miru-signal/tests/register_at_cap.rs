//! Regression coverage for Register admission at device capacity.
//!
//! Re-registering a device_id that is already present replaces the entry and
//! therefore does not increase registry cardinality. It must not be treated
//! like admission of an unknown device when the registry is at capacity.

use futures_util::{SinkExt, StreamExt};
use miru_common::message::{Msg, Register};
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

fn start_signal(rdv_port: u16, relay_port: u16, max_devices: usize) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .env("MIRU_MAX_DEVICES", max_devices.to_string())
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

async fn recv_register_response(ws: &mut TestWs) -> Msg {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for Register response")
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
    let response = recv_register_response(&mut ws).await;
    (ws, response)
}

fn assert_register_ack(msg: Msg, device_id: &str) {
    match msg {
        Msg::RegisterAck(ack) => assert_eq!(ack.device_id, device_id),
        other => panic!("expected RegisterAck for {device_id}, got {other:?}"),
    }
}

#[tokio::test]
async fn same_device_reregister_at_cap_is_admitted() {
    let rdv_port = 39115;
    let relay_port = 39117;
    let _server = start_signal(rdv_port, relay_port, 1);

    let (_first, first_response) = register_response(rdv_port, "device-a").await;
    assert_register_ack(first_response, "device-a");

    let (_second, second_response) = register_response(rdv_port, "device-a").await;
    assert_register_ack(second_response, "device-a");
}

#[tokio::test]
async fn unknown_device_at_cap_is_rejected() {
    let rdv_port = 39215;
    let relay_port = 39217;
    let _server = start_signal(rdv_port, relay_port, 1);

    let (_first, first_response) = register_response(rdv_port, "device-a").await;
    assert_register_ack(first_response, "device-a");

    let (_second, second_response) = register_response(rdv_port, "device-b").await;
    match second_response {
        Msg::Error(err) => assert_eq!(err.code, 503),
        other => panic!("expected 503 for unknown device at capacity, got {other:?}"),
    }
}

#[tokio::test]
async fn same_device_reregister_below_cap_is_admitted() {
    let rdv_port = 39315;
    let relay_port = 39317;
    let _server = start_signal(rdv_port, relay_port, 2);

    let (_first, first_response) = register_response(rdv_port, "device-a").await;
    assert_register_ack(first_response, "device-a");

    let (_second, second_response) = register_response(rdv_port, "device-a").await;
    assert_register_ack(second_response, "device-a");
}
