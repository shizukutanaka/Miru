//! Regression test for applying the relay-session capacity limit at slot creation.
//!
//! `MIRU_MAX_RELAY_SESSIONS` must cap Connect-driven slot allocation itself, not
//! only unknown-token admission in the relay handler. Run with:
//! cargo test -p miru-signal --test relay_cap

use futures_util::{SinkExt, StreamExt};
use miru_common::message::{ConnectRequest, Msg, Register};
use std::process::{Child, Command};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

type TestWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Guard that kills the signal child process on drop.
struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_signal(relay_port: u16, rdv_port: u16) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "warn")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .env("MIRU_MAX_RELAY_SESSIONS", "1")
        .spawn()
        .expect("spawn signal server");
    std::thread::sleep(Duration::from_millis(800));
    ServerGuard(child)
}

/// Send a Msg as JSON text over a WebSocket.
async fn send_msg(ws: &mut TestWs, msg: &Msg) {
    let json = serde_json::to_string(msg).unwrap();
    ws.send(Message::Text(json)).await.unwrap();
}

/// Receive the next JSON Msg within `wait`, returning None if no message arrives.
async fn recv_msg_within(ws: &mut TestWs, wait: Duration) -> Option<Msg> {
    tokio::time::timeout(wait, async {
        loop {
            let frame = ws
                .next()
                .await
                .expect("websocket stream ended")
                .expect("websocket error");
            match frame {
                Message::Text(t) => return serde_json::from_str(&t).unwrap(),
                Message::Ping(d) => ws.send(Message::Pong(d)).await.unwrap(),
                _ => {}
            }
        }
    })
    .await
    .ok()
}

async fn recv_msg(ws: &mut TestWs) -> Msg {
    recv_msg_within(ws, Duration::from_secs(2))
        .await
        .expect("timed out waiting for message")
}

/// Collect the response messages produced by one Connect request. The first
/// frame gets a generous startup allowance; later frames use a short drain
/// window so the absence of a relay token is also asserted.
async fn collect_connect_response(ws: &mut TestWs) -> Vec<Msg> {
    let mut messages = Vec::new();
    for i in 0..3 {
        let wait = if i == 0 {
            Duration::from_secs(2)
        } else {
            Duration::from_millis(300)
        };
        match recv_msg_within(ws, wait).await {
            Some(msg) => messages.push(msg),
            None => break,
        }
    }
    messages
}

#[tokio::test]
async fn connect_relay_slots_enforce_capacity() {
    let relay_port = 31417u16;
    let rdv_port = 31415u16;
    let _guard = start_signal(relay_port, rdv_port);

    let rdv_url = format!("ws://127.0.0.1:{rdv_port}/ws");
    let host_device_id = format!("cap-host-{}", std::process::id());

    // Register the host that both Connect requests will target.
    let (mut host_rdv, _) = match tokio_tungstenite::connect_async(&rdv_url).await {
        Ok(x) => x,
        Err(e) => {
            eprintln!("skip: cannot connect to rendezvous: {e}");
            return;
        }
    };
    send_msg(
        &mut host_rdv,
        &Msg::Register(Register {
            device_id: host_device_id.clone(),
            pubkey: String::new(),
            pub_addr: None,
            pub_port: None,
            signature: None,
            signed_at_sec: None,
        }),
    )
    .await;
    match recv_msg(&mut host_rdv).await {
        Msg::RegisterAck(_) => {}
        other => panic!("expected RegisterAck, got {other:?}"),
    }

    let (mut viewer_rdv, _) = tokio_tungstenite::connect_async(&rdv_url)
        .await
        .expect("viewer rdv connect");

    // First Connect allocates the single permitted relay slot. The slot stays
    // unclaimed (within its 60-second TTL) because the test never joins it.
    send_msg(
        &mut viewer_rdv,
        &Msg::Connect(ConnectRequest {
            target_id: host_device_id.clone(),
            viewer_addr: "127.0.0.1".into(),
            viewer_port: 0,
        }),
    )
    .await;
    let first = collect_connect_response(&mut viewer_rdv).await;
    let first_tokens: Vec<&str> = first
        .iter()
        .filter_map(|m| match m {
            Msg::Relay(offer) => Some(offer.token.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        first_tokens.len(),
        1,
        "first Connect must issue one relay token: {first:?}"
    );
    assert!(
        first.iter().any(|m| matches!(m, Msg::ConnectAck(_))),
        "first Connect must be acknowledged: {first:?}"
    );
    assert!(
        !first.iter().any(|m| matches!(m, Msg::Error(_))),
        "first Connect must not be rejected: {first:?}"
    );
    match recv_msg(&mut host_rdv).await {
        Msg::Relay(offer) => assert_eq!(
            offer.token, first_tokens[0],
            "host and viewer must receive the first Connect's shared token"
        ),
        other => panic!("expected first host RelayOffer, got {other:?}"),
    }

    // While that slot is still unclaimed, a second Connect must be refused at
    // creation time with the same 503 shape as the registry cap.
    send_msg(
        &mut viewer_rdv,
        &Msg::Connect(ConnectRequest {
            target_id: host_device_id,
            viewer_addr: "127.0.0.1".into(),
            viewer_port: 0,
        }),
    )
    .await;
    let second = collect_connect_response(&mut viewer_rdv).await;
    let errors: Vec<_> = second
        .iter()
        .filter_map(|m| match m {
            Msg::Error(err) => Some(err),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors.len(),
        1,
        "second Connect must return one error: {second:?}"
    );
    assert_eq!(
        errors[0].code, 503,
        "capacity rejection must use 503: {second:?}"
    );
    assert_eq!(
        errors[0].message, "server at capacity",
        "capacity rejection must match the registry-cap shape: {second:?}"
    );
    assert!(
        !second.iter().any(|m| matches!(m, Msg::Relay(_))),
        "second Connect must not issue another relay token: {second:?}"
    );
    assert!(
        !second.iter().any(|m| matches!(m, Msg::ConnectAck(_))),
        "second Connect must not be acknowledged: {second:?}"
    );
    assert!(
        recv_msg_within(&mut host_rdv, Duration::from_millis(300))
            .await
            .is_none(),
        "second Connect must not issue a host-side relay token"
    );
}
