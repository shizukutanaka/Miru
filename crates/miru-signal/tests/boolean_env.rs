//! End-to-end regression test for boolean environment-variable semantics.
//!
//! The strict registration switch is safety-relevant configuration: values an
//! operator wrote as "off" must not turn it on, and malformed values must be
//! rejected instead of being silently coerced.

use futures_util::{SinkExt, StreamExt};
use miru_common::message::{Msg, Register};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn_signal(rdv_port: u16, relay_port: u16, value: Option<&str>) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_miru-signal"));
    cmd.env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .env_remove("MIRU_REQUIRE_SIGNED_REGISTER")
        .stderr(Stdio::piped());
    if let Some(v) = value {
        cmd.env("MIRU_REQUIRE_SIGNED_REGISTER", v);
    }
    cmd.spawn().expect("spawn signal server")
}

async fn unsigned_register_response(rdv_port: u16, device_id: &str) -> Msg {
    let url = format!("ws://127.0.0.1:{rdv_port}/ws");
    let mut last_err = None;
    let mut ws = None;
    for _ in 0..40 {
        match tokio_tungstenite::connect_async(&url).await {
            Ok((sock, _)) => {
                ws = Some(sock);
                break;
            }
            Err(e) => {
                last_err = Some(e);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
    let mut ws = ws.unwrap_or_else(|| panic!("rendezvous connect: {last_err:?}"));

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

    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for Register response")
            .expect("websocket ended")
            .expect("websocket error");
        match frame {
            Message::Text(t) => return serde_json::from_str::<Msg>(&t).unwrap(),
            Message::Ping(d) => ws.send(Message::Pong(d)).await.unwrap(),
            _ => {}
        }
    }
}

async fn strict_mode_case(value: Option<&str>, expect_strict: bool, suffix: &str) {
    let rdv_port = free_port();
    let mut relay_port = free_port();
    while relay_port == rdv_port {
        relay_port = free_port();
    }
    let child = spawn_signal(rdv_port, relay_port, value);
    let _guard = ServerGuard(child);

    match unsigned_register_response(rdv_port, &format!("bool-env-{suffix}")).await {
        Msg::RegisterAck(_) => assert!(
            !expect_strict,
            "value {value:?} unexpectedly enabled signed-register strict mode"
        ),
        Msg::Error(e) => {
            assert!(
                expect_strict,
                "value {value:?} unexpectedly rejected unsigned registration: {e:?}"
            );
            assert_eq!(e.code, 403);
        }
        other => panic!("unexpected Register response: {other:?}"),
    }
}

#[tokio::test]
async fn signed_register_switch_false_true_and_malformed_forms() {
    for (idx, value) in [None, Some(""), Some("0"), Some("false")]
        .into_iter()
        .enumerate()
    {
        strict_mode_case(value, false, &format!("false-{idx}")).await;
    }
    for (idx, value) in [Some("1"), Some("true")].into_iter().enumerate() {
        strict_mode_case(value, true, &format!("true-{idx}")).await;
    }

    let rdv_port = free_port();
    let mut relay_port = free_port();
    while relay_port == rdv_port {
        relay_port = free_port();
    }
    let mut child = spawn_signal(rdv_port, relay_port, Some("yes"));
    let mut exited = false;
    for _ in 0..40 {
        if child.try_wait().unwrap().is_some() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !exited {
        let _ = child.kill();
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        exited && stderr.contains("invalid boolean value for MIRU_REQUIRE_SIGNED_REGISTER"),
        "malformed boolean must exit with an explicit error; status={:?} stderr={stderr}",
        out.status
    );
}
