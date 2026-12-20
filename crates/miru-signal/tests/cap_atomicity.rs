use futures_util::{SinkExt, StreamExt};
use miru_common::message::{ConnectRequest, Msg, Register};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Barrier;
use tokio_tungstenite::tungstenite::Message;

type TestWs = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

#[cfg(target_os = "linux")]
const CONNECT_BURST: usize = 64;
#[cfg(not(target_os = "linux"))]
const CONNECT_BURST: usize = 19;
#[cfg(target_os = "linux")]
const REGISTER_BURST: usize = 64;
#[cfg(not(target_os = "linux"))]
const REGISTER_BURST: usize = 20;

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_signal(relay_port: u16, rdv_port: u16) -> ServerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_miru-signal"))
        .env("MIRU_LOG", "error")
        .env("MIRU_RDV_PORT", rdv_port.to_string())
        .env("MIRU_RELAY_PORT", relay_port.to_string())
        .env("MIRU_MAX_RELAY_SESSIONS", "1")
        .env("MIRU_MAX_DEVICES", "1")
        .spawn()
        .expect("spawn signal server");
    let guard = ServerGuard(child);
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", rdv_port))
            .await
            .is_ok()
        {
            return guard;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("signal server did not start");
}

#[cfg(target_os = "linux")]
fn source_addr(source_index: usize) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(
            127,
            0,
            (1 + source_index / 250) as u8,
            (1 + source_index % 250) as u8,
        )),
        0,
    )
}

#[cfg(not(target_os = "linux"))]
fn source_addr(_: usize) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 0)
}

async fn connect_ws(rdv_url: &str, rdv_port: u16, source_index: usize) -> TestWs {
    let socket = tokio::net::TcpSocket::new_v4().expect("create tcp socket");
    socket
        .bind(source_addr(source_index))
        .expect("bind loopback source");
    let stream = socket
        .connect(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            rdv_port,
        ))
        .await
        .expect("tcp connect");
    let (ws, _) = tokio_tungstenite::client_async(rdv_url, stream)
        .await
        .expect("websocket connect");
    ws
}

async fn send_msg(ws: &mut TestWs, msg: &Msg) {
    let json = serde_json::to_string(msg).unwrap();
    ws.send(Message::Text(json)).await.unwrap();
}

async fn recv_msg(ws: &mut TestWs) -> Msg {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("message timeout")
            .expect("websocket stream ended")
            .expect("websocket error");
        match frame {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Ping(d) => ws.send(Message::Pong(d)).await.unwrap(),
            _ => {}
        }
    }
}

#[derive(Debug)]
struct BurstCounts {
    admitted: usize,
    capacity: usize,
    rate_limited: usize,
    other: usize,
}

async fn concurrent_connect(
    rdv_url: String,
    rdv_port: u16,
    source_index: usize,
    target: String,
    barrier: Arc<Barrier>,
) -> BurstCounts {
    let mut ws = connect_ws(&rdv_url, rdv_port, source_index).await;
    barrier.wait().await;
    send_msg(
        &mut ws,
        &Msg::Connect(ConnectRequest {
            target_id: target,
            viewer_addr: "127.0.0.1".into(),
            viewer_port: 0,
        }),
    )
    .await;

    for _ in 0..4 {
        let msg = match tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Msg>(&t).unwrap(),
            Ok(Some(Ok(Message::Ping(d)))) => {
                ws.send(Message::Pong(d)).await.unwrap();
                continue;
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        };
        match msg {
            Msg::Relay(_) => {
                return BurstCounts {
                    admitted: 1,
                    capacity: 0,
                    rate_limited: 0,
                    other: 0,
                }
            }
            Msg::Error(err) if err.code == 503 => {
                return BurstCounts {
                    admitted: 0,
                    capacity: 1,
                    rate_limited: 0,
                    other: 0,
                }
            }
            Msg::Error(err) if err.code == 429 => {
                return BurstCounts {
                    admitted: 0,
                    capacity: 0,
                    rate_limited: 1,
                    other: 0,
                }
            }
            Msg::ConnectAck(_) => {}
            _ => {}
        }
    }
    BurstCounts {
        admitted: 0,
        capacity: 0,
        rate_limited: 0,
        other: 1,
    }
}

async fn concurrent_register(
    rdv_url: String,
    rdv_port: u16,
    source_index: usize,
    device_id: String,
    barrier: Arc<Barrier>,
    release: Arc<Barrier>,
) -> BurstCounts {
    let mut ws = connect_ws(&rdv_url, rdv_port, source_index).await;
    barrier.wait().await;
    send_msg(
        &mut ws,
        &Msg::Register(Register {
            device_id,
            pubkey: String::new(),
            pub_addr: None,
            pub_port: None,
            signature: None,
            signed_at_sec: None,
        }),
    )
    .await;

    let outcome = 'outcome: {
        for _ in 0..3 {
            let msg = match tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Msg>(&t).unwrap(),
                Ok(Some(Ok(Message::Ping(d)))) => {
                    ws.send(Message::Pong(d)).await.unwrap();
                    continue;
                }
                Ok(Some(Ok(_))) => continue,
                _ => break,
            };
            match msg {
                Msg::RegisterAck(_) => {
                    break 'outcome BurstCounts {
                        admitted: 1,
                        capacity: 0,
                        rate_limited: 0,
                        other: 0,
                    }
                }
                Msg::Error(err) if err.code == 503 => {
                    break 'outcome BurstCounts {
                        admitted: 0,
                        capacity: 1,
                        rate_limited: 0,
                        other: 0,
                    }
                }
                Msg::Error(err) if err.code == 429 => {
                    break 'outcome BurstCounts {
                        admitted: 0,
                        capacity: 0,
                        rate_limited: 1,
                        other: 0,
                    }
                }
                Msg::Error(_) => break,
                _ => {}
            }
        }
        BurstCounts {
            admitted: 0,
            capacity: 0,
            rate_limited: 0,
            other: 1,
        }
    };

    release.wait().await;
    drop(ws);
    outcome
}

fn merge_counts(total: &mut BurstCounts, item: BurstCounts) {
    total.admitted += item.admitted;
    total.capacity += item.capacity;
    total.rate_limited += item.rate_limited;
    total.other += item.other;
}

async fn connect_round(round: usize) -> BurstCounts {
    let relay_port = 31517u16 + (round * 10) as u16;
    let rdv_port = 31515u16 + (round * 10) as u16;
    let _guard = start_signal(relay_port, rdv_port).await;
    let rdv_url = format!("ws://127.0.0.1:{rdv_port}/ws");
    let host_device_id = format!("atomic-host-{}-{round}", std::process::id());

    let mut host_rdv = connect_ws(&rdv_url, rdv_port, 0).await;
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
    assert!(matches!(recv_msg(&mut host_rdv).await, Msg::RegisterAck(_)));

    let barrier = Arc::new(Barrier::new(CONNECT_BURST));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..CONNECT_BURST {
        tasks.spawn(concurrent_connect(
            rdv_url.clone(),
            rdv_port,
            i + 1,
            host_device_id.clone(),
            barrier.clone(),
        ));
    }

    let mut total = BurstCounts {
        admitted: 0,
        capacity: 0,
        rate_limited: 0,
        other: 0,
    };
    while let Some(result) = tasks.join_next().await {
        merge_counts(&mut total, result.expect("connect task panicked"));
    }
    total
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_connect_burst_never_exceeds_relay_cap() {
    for round in 0..8 {
        let total = connect_round(round).await;
        assert_eq!(
            total.admitted, 1,
            "round {round}: exactly one burst Connect may allocate the cap=1 relay slot: {total:?}"
        );
        assert_eq!(
            total.capacity,
            CONNECT_BURST - 1,
            "round {round}: all remaining burst Connects must receive the 503 capacity shape: {total:?}"
        );
        assert_eq!(
            total.rate_limited, 0,
            "round {round}: burst must stay below the rate limit: {total:?}"
        );
        assert_eq!(
            total.other, 0,
            "round {round}: all burst Connects must receive a classified response: {total:?}"
        );
    }
}

async fn register_round(round: usize) -> BurstCounts {
    let relay_port = 31617u16 + (round * 10) as u16;
    let rdv_port = 31615u16 + (round * 10) as u16;
    let _guard = start_signal(relay_port, rdv_port).await;
    let rdv_url = format!("ws://127.0.0.1:{rdv_port}/ws");

    let barrier = Arc::new(Barrier::new(REGISTER_BURST));
    let release = Arc::new(Barrier::new(REGISTER_BURST));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..REGISTER_BURST {
        let device_id = format!("atomic-reg-{}-{round}-{i}", std::process::id());
        let device_id = format!("{device_id:x<256}");
        tasks.spawn(concurrent_register(
            rdv_url.clone(),
            rdv_port,
            i,
            device_id,
            barrier.clone(),
            release.clone(),
        ));
    }

    let mut total = BurstCounts {
        admitted: 0,
        capacity: 0,
        rate_limited: 0,
        other: 0,
    };
    while let Some(result) = tasks.join_next().await {
        merge_counts(&mut total, result.expect("register task panicked"));
    }
    total
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_register_burst_never_exceeds_device_cap() {
    for round in 0..8 {
        let total = register_round(round).await;
        assert_eq!(
            total.admitted, 1,
            "round {round}: exactly one burst Register may use the cap=1 device slot: {total:?}"
        );
        assert_eq!(
            total.capacity,
            REGISTER_BURST - 1,
            "round {round}: all remaining burst Registers must receive the 503 capacity shape: {total:?}"
        );
        assert_eq!(
            total.rate_limited, 0,
            "round {round}: burst must stay within the rate limit: {total:?}"
        );
        assert_eq!(
            total.other, 0,
            "round {round}: all burst Registers must receive a classified response: {total:?}"
        );
    }
}
