use anyhow::Result;
use braid_native::{open, Bridge};
use braid_proto::{
    ipc::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK, IPC_TOKEN_LEN},
    rpc::StartParams,
};
use serde_json::{json, Value};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::UdpSocket, time::timeout};

const DRIVERS: [&str; 3] = ["easytier", "vnt", "zerotier"];
const LIMIT: Duration = Duration::from_secs(3);

fn params(config: Value) -> StartParams {
    StartParams {
        node_name: "local-test".into(),
        state_dir: String::new(),
        // Deliberately invalid IPC fields. Embedded channels do not use them.
        core_data_addr: "0.0.0.0:0".parse().unwrap(),
        ipc_token_hex: String::new(),
        listen_port: 7733,
        driver_config: config.as_object().unwrap().clone(),
    }
}

fn mock(addr: &str) -> StartParams {
    params(json!({"mock_loopback":true, "mock_bind_addr":addr}))
}

fn endpoint(bridge: &Bridge) -> SocketAddr {
    let start = bridge.start_result();
    SocketAddr::new(start.self_underlay_ip, start.listen_port)
}

async fn send_and_receive(from: &Bridge, to: &Bridge, payload: &[u8]) -> Result<()> {
    assert_eq!(from.send_to(payload, endpoint(to), 0).await?, payload.len());
    let packet = timeout(LIMIT, to.recv()).await??;
    assert_eq!(packet.peer_addr, endpoint(from));
    assert_eq!(packet.token, [0; IPC_TOKEN_LEN]);
    assert_eq!(packet.flags, 0);
    assert_eq!(packet.payload, payload);
    Ok(())
}

async fn lifecycle(driver: &'static str) -> Result<()> {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Bridge>();
    let a = Arc::new(tokio::spawn(open(driver, mock("127.0.0.1:0"))).await??);
    let b = open(driver, mock("127.0.0.1:0")).await?;
    let local = endpoint(&a);
    assert_ne!(local, endpoint(&b));
    assert_ne!(local.port(), 0);
    assert!(local.ip().is_loopback());
    let start = a.start_result();
    assert_eq!(start.driver, driver);
    assert_eq!(start.sidecar_data_addr, "127.0.0.1:0".parse()?);
    assert!(start.capabilities.udp && start.capabilities.userspace_no_tun);
    assert!(!start.capabilities.tcp_fallback);
    let status = a.status().await?;
    assert!(status.online);
    assert_eq!(status.self_underlay_ip, local.ip());
    assert_eq!(status.detail, "mock_loopback");
    assert!(a.peers().await?.peers.is_empty());
    assert!(open(driver, mock(&local.to_string())).await.is_err());

    // Cancelled readers must not steal the next message.
    assert!(timeout(Duration::from_millis(5), a.recv()).await.is_err());
    let forward = async {
        for i in 0..32 {
            send_and_receive(&a, &b, &[i; 1500]).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let reverse = async {
        for i in 0..32 {
            send_and_receive(&b, &a, &[255 - i; 128]).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(forward, reverse)?;
    send_and_receive(&a, &b, &[]).await?;
    send_and_receive(&b, &a, &[0x5a; 4096]).await?;

    // An ordinary UDP peer sees only the opaque payload. It can reply
    // directly to the address the bridge actually returned at startup.
    let raw = UdpSocket::bind("127.0.0.1:0").await?;
    let peer = raw.local_addr()?;
    let bytes = b"bare UDP\0\xff";
    assert_eq!(a.send_to(bytes, peer, FLAG_RELAY_PATH).await?, bytes.len());
    let mut buf = [0; 256];
    let (n, source) = timeout(LIMIT, raw.recv_from(&mut buf)).await??;
    assert_eq!(source, local);
    assert_eq!(&buf[..n], bytes);
    raw.send_to(bytes, local).await?;
    let packet = timeout(LIMIT, a.recv()).await??;
    assert_eq!(packet.peer_addr, peer);
    assert_eq!(packet.payload, bytes);
    assert!(a.send_to(bytes, peer, FLAG_TCP_FALLBACK).await.is_err());
    assert!(a.send_to(bytes, peer, 128).await.is_err());
    assert!(a.send_to(&[0; 65528], peer, 0).await.is_err());
    assert!(a
        .send_to(bytes, "192.0.2.1:1234".parse()?, 0)
        .await
        .is_err());

    let reader = tokio::spawn({
        let a = Arc::clone(&a);
        async move { a.recv().await }
    });
    tokio::task::yield_now().await;
    let (one, two) = tokio::join!(a.stop(), a.stop());
    one?;
    two?;
    assert!(timeout(LIMIT, reader).await??.is_err());
    a.stop().await?;
    assert!(!a.status().await?.online);
    assert!(a.send_to(bytes, peer, 0).await.is_err());
    assert!(a.recv().await.is_err());

    let replacement = open(driver, mock(&local.to_string())).await?;
    assert_eq!(endpoint(&replacement), local);
    send_and_receive(&replacement, &b, b"new generation").await?;
    send_and_receive(&b, &replacement, b"same peer").await?;
    replacement.stop().await?;
    b.stop().await?;
    UdpSocket::bind(local).await?;
    Ok(())
}

#[tokio::test]
async fn explicit_mock_duplex_lifecycle_all_drivers() -> Result<()> {
    for driver in DRIVERS {
        timeout(Duration::from_secs(15), lifecycle(driver)).await??;
    }
    Ok(())
}

#[tokio::test]
async fn explicit_mock_ipv6_and_default_ephemeral_port() -> Result<()> {
    for driver in DRIVERS {
        let a = open(driver, mock("[::1]:0")).await?;
        let b = open(driver, mock("[::1]:0")).await?;
        assert!(endpoint(&a).is_ipv6() && endpoint(&b).is_ipv6());
        send_and_receive(&a, &b, b"ipv6").await?;
        a.stop().await?;
        b.stop().await?;
        let mut request = params(json!({"mock_loopback": true}));
        request.listen_port = 0;
        let c = open(driver, request).await?;
        assert_ne!(endpoint(&c).port(), 0);
        c.stop().await?;
    }
    Ok(())
}

#[tokio::test]
async fn no_implicit_mock_or_off_host_bind() -> Result<()> {
    assert!(open("unknown", mock("127.0.0.1:0")).await.is_err());
    for driver in DRIVERS {
        for invalid in [
            json!({}),
            json!({"mock_bind_addr":"127.0.0.1:0"}),
            json!({"mock_loopback":false, "mock_bind_addr":"127.0.0.1:0"}),
            json!({"mock_loopback":"true"}),
            json!({"mock_loopback":1}),
            json!({"mock_loopback":true, "mock_bind_addr":"0.0.0.0:0"}),
            json!({"mock_loopback":true, "mock_bind_addr":false}),
            json!({"mock_loopback":true, "mock_bind_addr":"[::]:0"}),
        ] {
            assert!(open(driver, params(invalid)).await.is_err(), "{driver}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn saturated_incoming_queue_does_not_block_writes_or_stop() -> Result<()> {
    for driver in DRIVERS {
        let a = open(driver, mock("127.0.0.1:0")).await?;
        let peer = UdpSocket::bind("127.0.0.1:0").await?;
        for i in 0u16..1024 {
            peer.send_to(&i.to_be_bytes(), endpoint(&a)).await?;
        }
        timeout(LIMIT, a.send_to(b"alive", peer.local_addr()?, 0)).await??;
        let mut buf = [0; 64];
        let (n, addr) = timeout(LIMIT, peer.recv_from(&mut buf)).await??;
        assert_eq!(addr, endpoint(&a));
        assert_eq!(&buf[..n], b"alive");
        timeout(LIMIT, a.stop()).await??;
        assert!(a.recv().await.is_err());
        UdpSocket::bind(endpoint(&a)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn independent_restarts_keep_other_channels_live() -> Result<()> {
    let mut bridges = Vec::new();
    for driver in DRIVERS {
        bridges.push(open(driver, mock("127.0.0.1:0")).await?);
    }
    for round in 0u8..100 {
        for (i, driver) in DRIVERS.iter().enumerate() {
            let addr = endpoint(&bridges[i]);
            timeout(LIMIT, bridges[i].stop()).await??;
            let (a, b) = (&bridges[(i + 1) % 3], &bridges[(i + 2) % 3]);
            let (out, back) = ([round, 1], [round, 2]);
            tokio::try_join!(send_and_receive(a, b, &out), send_and_receive(b, a, &back))?;
            bridges[i] = open(driver, mock(&addr.to_string())).await?;
            assert_eq!(endpoint(&bridges[i]), addr);
        }
    }
    for bridge in bridges {
        bridge.stop().await?;
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_readers_cancelled_stop_and_last_handle_drop() -> Result<()> {
    for driver in DRIVERS {
        let bridge = Arc::new(open(driver, mock("127.0.0.1:0")).await?);
        let local = endpoint(&bridge);
        let mut waiting = Vec::new();
        for _ in 0..16 {
            let bridge = Arc::clone(&bridge);
            waiting.push(tokio::spawn(async move { bridge.recv().await }));
        }
        tokio::task::yield_now().await;
        // Start a stop, then cancel only its waiter. Cleanup must continue.
        tokio::select! {
            biased;
            result = bridge.stop() => result?,
            _ = std::future::ready(()) => {}
        }
        for reader in waiting {
            assert!(timeout(LIMIT, reader).await??.is_err());
        }
        timeout(LIMIT, bridge.stop()).await??;
        let reopened = open(driver, mock(&local.to_string())).await?;
        drop(reopened);
        // Drop is nonblocking. Once its runtime has exited the OS port can
        // be rebound without waiting for any unrelated bridge.
        timeout(LIMIT, async {
            loop {
                match UdpSocket::bind(local).await {
                    Ok(socket) => return Ok::<_, std::io::Error>(socket),
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn invalid_controller_is_rejected_before_identity_creation() -> Result<()> {
    let lib = if cfg!(windows) {
        "libzt.dll"
    } else if cfg!(target_os = "macos") {
        "libzt.dylib"
    } else {
        "libzt.so"
    };
    let exe_dir = std::env::current_exe()?.with_file_name(lib);
    // This test must never start a locally installed real ZeroTier node.
    assert!(
        !exe_dir.exists(),
        "run the standalone test without a staged {lib}"
    );
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("absent");
    let mut request = params(json!({"network_id": "0000000000000001"}));
    request.state_dir = state.display().to_string();
    for _ in 0..2 {
        let err = open("zerotier", request.clone())
            .await
            .err()
            .expect("invalid controller");
        assert!(err.to_string().contains("invalid ZeroTier configuration"), "unexpected error {err}");
        assert!(!state.exists());
    }
    Ok(())
}

/// The pinned client probes the host's default route using connect() on an
/// unconnected UDP socket, even without STUN. Require isolated loopback.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires a fresh network namespace with only lo and OUTSIDE_net set"]
async fn cancel_pending_vnt_registration_releases_transport() -> Result<()> {
    use std::{fs, path::PathBuf};
    let outside = PathBuf::from(std::env::var("OUTSIDE_net")?);
    assert_ne!(fs::read_link("/proc/self/ns/net")?, outside);
    let interfaces = fs::read_to_string("/proc/net/dev")?;
    let names: Vec<_> = interfaces
        .lines()
        .skip(2)
        .filter_map(|line| line.split_once(':').map(|item| item.0.trim()))
        .collect();
    assert_eq!(names, ["lo"]);

    let other = open("easytier", mock("127.0.0.1:0")).await?;
    let peer = open("zerotier", mock("127.0.0.1:0")).await?;
    for round in 0..5 {
        // A silent, local UDP sink never grants a registration. Wait for a
        // real handshake to establish that open() is running, then cancel it.
        let sink = UdpSocket::bind("127.0.0.1:0").await?;
        let settings = params(json!({
            "server": sink.local_addr()?,
            "token": "loopback-test-only",
            "device_id": format!("cancel-{round}"),
            "ip": "10.26.0.2",
            "stun_servers": [],
        }));
        let pending = tokio::spawn(open("vnt", settings));
        let mut buf = [0; 2048];
        let (n, source) = timeout(LIMIT, sink.recv_from(&mut buf)).await??;
        assert!(n > 0 && source.ip().is_loopback());
        assert!(UdpSocket::bind(source).await.is_err());
        send_and_receive(&other, &peer, b"unrelated channel").await?;
        pending.abort();
        assert!(matches!(pending.await, Err(e) if e.is_cancelled()));
        timeout(LIMIT, async {
            loop {
                match UdpSocket::bind(source).await {
                    Ok(_) => return Ok::<_, std::io::Error>(()),
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
        .await??;
        send_and_receive(&peer, &other, b"still online").await?;
    }
    other.stop().await?;
    peer.stop().await?;
    Ok(())
}

#[tokio::test]
async fn duplex_and_stop_while_many_senders_are_active() -> Result<()> {
    use tokio::{sync::Barrier, task::JoinSet};
    const WRITERS: usize = 32;
    for driver in DRIVERS {
        let local = Arc::new(open(driver, mock("127.0.0.1:0")).await?);
        let peer = UdpSocket::bind("127.0.0.1:0").await?;
        let remote = peer.local_addr()?;
        let ready = Arc::new(Barrier::new(WRITERS + 1));
        let mut writers = JoinSet::new();
        for id in 0..WRITERS {
            let local = local.clone();
            let ready = ready.clone();
            writers.spawn(async move {
                let payload = [id as u8; 64];
                // Reach the barrier after an acknowledged send from each task.
                assert_eq!(local.send_to(&payload, remote, 0).await?, payload.len());
                ready.wait().await;
                while local.send_to(&payload, remote, 0).await.is_ok() {}
                Ok::<_, anyhow::Error>(())
            });
        }
        timeout(LIMIT, ready.wait()).await?;
        // Keep reverse traffic flowing before stopping with writes in flight.
        for id in 0..8u8 {
            peer.send_to(&[id], endpoint(&local)).await?;
            let recv = timeout(LIMIT, local.recv()).await??;
            assert_eq!(recv.peer_addr, remote);
            assert_eq!(recv.payload, [id]);
        }
        assert!(local.status().await?.online);
        assert!(writers.try_join_next().is_none());
        timeout(LIMIT, local.stop()).await??;
        timeout(LIMIT, async {
            while let Some(result) = writers.join_next().await {
                result??;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        UdpSocket::bind(endpoint(&local)).await?;
    }
    Ok(())
}
