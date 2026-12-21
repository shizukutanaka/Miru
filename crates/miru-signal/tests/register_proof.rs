//! Regression test for registration-proof classification.
//!
//! A Register carrying only half of the ownership-proof pair is malformed,
//! not an unsigned legacy registration. Treating it as unsigned once allowed
//! identity-lock decisions to key off the mere presence of a signature string.

use futures_util::{SinkExt, StreamExt};
use miru_common::message::{Msg, Register};
use std::process::{Child, Command};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_signal(relay_port: u16, rdv_port: u16) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .spawn()
        .expect("spawn signal server");
    std::thread::sleep(Duration::from_millis(500));
    ServerGuard(child)
}

async fn partial_proof_case(
    signature: Option<String>,
    signed_at_sec: Option<u64>,
    port_offset: u16,
) {
    let rdv_port = 32415 + port_offset;
    let relay_port = 32417 + port_offset;
    let _guard = start_signal(relay_port, rdv_port);
    let url = format!("ws://127.0.0.1:{rdv_port}/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("rendezvous connect");

    let reg = Register {
        device_id: format!("partial-proof-{port_offset}"),
        pubkey: "partially-present-proof-key".to_string(),
        pub_addr: None,
        pub_port: None,
        signature,
        signed_at_sec,
    };
    let json = serde_json::to_string(&Msg::Register(reg)).unwrap();
    ws.send(Message::Text(json)).await.unwrap();

    let msg = loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for Register response")
            .expect("websocket ended")
            .expect("websocket error");
        match frame {
            Message::Text(t) => break serde_json::from_str::<Msg>(&t).unwrap(),
            Message::Ping(d) => ws.send(Message::Pong(d)).await.unwrap(),
            _ => {}
        }
    };

    match msg {
        Msg::Error(e) => assert_eq!(e.code, 403, "partial proof must be rejected as invalid"),
        other => panic!("partial ownership proof was accepted/misclassified: {other:?}"),
    }
}

#[tokio::test]
async fn signature_without_timestamp_is_rejected() {
    partial_proof_case(Some("not-a-proof".to_string()), None, 0).await;
}

#[tokio::test]
async fn timestamp_without_signature_is_rejected() {
    partial_proof_case(None, Some(1_700_000_000), 10).await;
}
