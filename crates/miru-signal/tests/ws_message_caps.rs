//! Regression test for WebSocket-layer assembly limits on the rendezvous socket.
//!
//! Application-level field validation does not bound memory if axum first
//! reassembles a huge fragmented WebSocket message. A message far beyond the
//! largest legitimate signaling payload must be rejected by the WebSocket
//! layer instead of reaching application validation.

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

#[tokio::test]
async fn rendezvous_oversize_websocket_message_is_cut_before_application_validation() {
    // Keep fixed test ports below Linux's default ephemeral range
    // (32768–60999): an outbound WebSocket client port in TIME-WAIT otherwise
    // intermittently prevents the child server from binding here.
    let relay_port = 31717u16;
    let rdv_port = 31715u16;
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .spawn()
        .expect("spawn signal server");
    std::thread::sleep(Duration::from_millis(500));
    let _guard = ServerGuard(child);

    let url = format!("ws://127.0.0.1:{rdv_port}/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("rendezvous connect");

    // 80 KiB is larger than any legitimate rendezvous message but small enough
    // to keep the regression test cheap. Before the WebSocket-layer cap this
    // whole string was assembled and application validation returned a 400
    // device_id-length error — proof that the lower layer had no bound.
    let reg = Register {
        device_id: "x".repeat(80 * 1024),
        pubkey: String::new(),
        pub_addr: None,
        pub_port: None,
        signature: None,
        signed_at_sec: None,
    };
    let json = serde_json::to_string(&Msg::Register(reg)).unwrap();
    ws.send(Message::Text(json)).await.unwrap();

    let outcome = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let msg: Msg = serde_json::from_str(&text).unwrap();
                    panic!("oversized message reached application validation: {msg:?}");
                }
                Some(Ok(Message::Ping(d))) => ws.send(Message::Pong(d)).await.unwrap(),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(
        outcome.is_ok(),
        "oversized WebSocket message neither closed nor errored within timeout"
    );
}
