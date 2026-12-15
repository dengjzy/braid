use braid_go::{open, Bridge};
use braid_proto::{
    ipc::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK, IPC_TOKEN_LEN},
    rpc::StartParams,
};
use serde_json::{json, Value};
use std::{
    future::Future,
    net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket},
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::Notify,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(5);
const DRIVERS: [&str; 2] = ["tailscale", "netbird"];

fn params(config: Value) -> StartParams {
    StartParams {
        node_name: "local-test".into(),
        state_dir: format!("{}/unused-state", env!("CARGO_TARGET_TMPDIR")),
        // These fields deliberately do not pass legacy IPC validation.
        core_data_addr: "[::1]:0".parse().unwrap(),
        ipc_token_hex: String::new(),
        listen_port: 7733,
        driver_config: config.as_object().unwrap().clone(),
    }
}

fn mock(bind: impl ToString) -> StartParams {
    params(json!({"mock_loopback":true, "mock_bind_addr":bind.to_string()}))
}

async fn local(driver: &str) -> Bridge {
    timeout(WAIT, open(driver, mock("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap()
}

fn address(b: &Bridge) -> SocketAddr {
    let r = b.start_result();
    SocketAddr::new(r.self_underlay_ip, r.listen_port)
}

async fn transfer(a: &Bridge, b: &Bridge, bytes: &[u8]) {
    let n = a.send_to(bytes, address(b), 0).await.unwrap();
    assert_eq!(n, bytes.len());
    let packet = timeout(WAIT, b.recv()).await.unwrap().unwrap();
    assert_eq!(packet.payload, bytes);
    assert_eq!(packet.peer_addr, address(a));
    assert_eq!(packet.token, [0; IPC_TOKEN_LEN]);
    assert_eq!(packet.flags, 0);
}

#[tokio::test]
async fn plain_udp_metadata_and_bidirectional_payloads() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Bridge>();
    let (ts, nb) = tokio::join!(local(DRIVERS[0]), local(DRIVERS[1]));
    assert_ne!(address(&ts), address(&nb));
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for (driver, b) in DRIVERS.into_iter().zip([&ts, &nb]) {
        let result = b.start_result();
        assert_eq!(result.driver, driver);
        assert_eq!(result.sidecar_data_addr, "127.0.0.1:0".parse().unwrap());
        assert_eq!(
            result.self_underlay_ip,
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
        assert_ne!(result.listen_port, 0);
        assert!(result.capabilities.udp);
        assert!(result.capabilities.userspace_no_tun);
        assert!(!result.capabilities.tcp_fallback);
        let (status, peers) = tokio::join!(b.status(), b.peers());
        let status = status.unwrap();
        assert!(status.online);
        assert_eq!(status.version, result.version);
        assert_eq!(status.self_underlay_ip, result.self_underlay_ip);
        assert_eq!(status.detail, "mock_loopback");
        assert_eq!(status.key_expiry, None);
        assert!(peers.unwrap().peers.is_empty());
        // A raw local UDP endpoint sees no token, flags, or wrapper bytes.
        let bytes = b"\x00\xffbraid\0\x02";
        let peer = udp.local_addr().unwrap();
        assert_eq!(
            b.send_to(bytes, peer, FLAG_RELAY_PATH).await.unwrap(),
            bytes.len()
        );
        let mut buf = [0; 128];
        let (n, source) = timeout(WAIT, udp.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(source, address(b));
        assert_eq!(&buf[..n], bytes);
        udp.send_to(bytes, source).await.unwrap();
        let got = timeout(WAIT, b.recv()).await.unwrap().unwrap();
        assert_eq!(got.payload, bytes);
        assert_eq!(got.peer_addr, peer);
        assert_eq!(got.flags, 0);
    }
    tokio::join!(transfer(&ts, &nb, b"hello"), transfer(&nb, &ts, b"reply"));
    transfer(&ts, &nb, &[]).await;
    transfer(&nb, &ts, &[0xa5; 8192]).await;
    ts.stop().await.unwrap();
    nb.stop().await.unwrap();
}

#[tokio::test]
async fn ipv6_and_multiple_instances_of_one_driver() {
    for driver in DRIVERS {
        let a = open(driver, mock("[::1]:0")).await.unwrap();
        let b = open(driver, mock("[::1]:0")).await.unwrap();
        assert_eq!(address(&a).ip(), "::1".parse::<IpAddr>().unwrap());
        transfer(&a, &b, b"same driver, separate handles").await;
        a.stop().await.unwrap();
        transfer(&b, &b, b"still running").await;
        b.stop().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_stop_and_same_port_reopen_100_rounds() {
    timeout(Duration::from_secs(60), async {
        let (mut ts, mut nb) = tokio::join!(local(DRIVERS[0]), local(DRIVERS[1]));
        for i in 0..100u8 {
            let (driver, replace, survivor) = if i % 2 == 0 {
                (DRIVERS[0], &mut ts, &nb)
            } else {
                (DRIVERS[1], &mut nb, &ts)
            };
            transfer(replace, survivor, &[i, 0]).await;
            let original = address(replace);
            let during_stop = [i, 1];
            let (one, two, _) = tokio::join!(
                replace.stop(),
                replace.stop(),
                transfer(survivor, survivor, &during_stop)
            );
            one.unwrap();
            two.unwrap();
            replace.stop().await.unwrap();
            assert!(replace.recv().await.is_err());
            assert!(replace.status().await.is_err());
            assert!(replace.peers().await.is_err());
            assert!(replace
                .send_to(b"late", address(survivor), 0)
                .await
                .is_err());
            let new = open(driver, mock(original)).await.unwrap();
            assert_eq!(address(&new), original);
            // A stale id and a second stop must never reach the new socket.
            replace.stop().await.unwrap();
            *replace = new;
            transfer(survivor, replace, &[i, 2]).await;
            transfer(replace, survivor, &[i, 3]).await;
        }
        ts.stop().await.unwrap();
        nb.stop().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelled_receive_does_not_consume_the_next_packet() {
    for driver in DRIVERS {
        let b = Arc::new(local(driver).await);
        for _ in 0..4 {
            assert!(timeout(Duration::from_millis(5), b.recv()).await.is_err());
        }
        transfer(&b, &b, b"after a cancelled read").await;
        let mut waiting = Vec::new();
        for _ in 0..8 {
            let b = b.clone();
            waiting.push(tokio::spawn(async move { b.recv().await }));
        }
        tokio::task::yield_now().await;
        timeout(WAIT, b.stop()).await.unwrap().unwrap();
        for task in waiting {
            assert!(timeout(WAIT, task).await.unwrap().unwrap().is_err());
        }
    }
}

// Allow one poll of open, then deliberately leave its future unpolled until
// the Go listener has started. Dropping that future must still release the port.
struct Signal(Notify);
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

async fn await_rebind(addr: SocketAddr) {
    timeout(WAIT, async {
        loop {
            match StdUdpSocket::bind(addr) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("rebind: {e}"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn drop_during_start_and_without_stop_releases_port() {
    for driver in DRIVERS {
        let addr = StdUdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let signal = Arc::new(Signal(Notify::new()));
        let waker = Waker::from(signal.clone());
        let mut opening = Box::pin(open(driver, mock(addr)));
        let poll = opening.as_mut().poll(&mut Context::from_waker(&waker));
        match poll {
            Poll::Pending => {
                timeout(WAIT, signal.0.notified()).await.unwrap();
                assert!(StdUdpSocket::bind(addr).is_err());
            }
            Poll::Ready(result) => drop(result.unwrap()),
        }
        drop(opening);
        await_rebind(addr).await;
        let bridge = open(driver, mock(addr)).await.unwrap();
        assert_eq!(address(&bridge), addr);
        drop(bridge);
        await_rebind(addr).await;
    }
}

#[tokio::test]
async fn invalid_or_missing_config_never_falls_back_or_echoes_input() {
    assert!(open("other", mock("127.0.0.1:0")).await.is_err());
    for driver in DRIVERS {
        for config in [
            json!({}),
            json!({"mock_loopback":false}),
            json!({"MOCK_LOOPBACK":true}),
            json!({"mock_loopback":null}),
            json!({"mock_loopback":"true"}),
            json!({"mock_bind_addr":"127.0.0.1:0"}),
            json!({"mock_loopback":true, "mock_bind_addr":1}),
            json!({"mock_loopback":true, "mock_bind_addr":"[::1%eth0]:0"}),
            json!({"mock_loopback":true, "mock_bind_addr":"0.0.0.0:0"}),
            json!({"mock_loopback":true, "mock_bind_addr":"private-marker:0"}),
            json!({"auth_key":["private-marker"], "setup_key":["private-marker"]}),
        ] {
            let err = open(driver, params(config)).await.unwrap_err();
            let text = format!("{err:#}");
            assert!(!text.contains("private-marker"));
            assert!(!text.contains("unused-state"));
        }
        let b = open(driver, params(json!({"mock_loopback":true})))
            .await
            .unwrap();
        assert!(open(driver, mock(address(&b))).await.is_err());
        for flags in [FLAG_TCP_FALLBACK, 0x80] {
            assert!(b.send_to(b"x", address(&b), flags).await.is_err());
        }
        assert!(b
            .send_to(b"x", "127.0.0.1:0".parse().unwrap(), 0)
            .await
            .is_err());
        assert!(b
            .send_to(b"x", "[::1]:1".parse().unwrap(), 0)
            .await
            .is_err());
        assert!(b.send_to(&vec![0; 65536], address(&b), 0).await.is_err());
        transfer(&b, &b, b"still usable").await;
        b.stop().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_under_load_unblocks_writes_and_discards_pending_packets() {
    for driver in DRIVERS {
        let b = Arc::new(local(driver).await);
        let addr = address(&b);
        // Deliberately leave the receive queue full.
        for _ in 0..256 {
            b.send_to(b"unread", addr, 0).await.unwrap();
        }
        let mut tasks = Vec::new();
        for i in 0..32 {
            let b = b.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    let result = match i % 4 {
                        0 => b.status().await.map(|_| ()),
                        1 => b.peers().await.map(|_| ()),
                        _ => b.send_to(b"pending", addr, 0).await.map(|_| ()),
                    };
                    if result.is_err() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }));
        }
        tokio::task::yield_now().await;
        timeout(WAIT, b.stop()).await.unwrap().unwrap();
        for task in tasks {
            timeout(WAIT, task).await.unwrap().unwrap();
        }
        assert!(b.recv().await.is_err());
        let fresh = open(driver, mock(addr)).await.unwrap();
        transfer(&fresh, &fresh, b"new generation").await;
        fresh.stop().await.unwrap();
    }
}
