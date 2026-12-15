//! Two real userspace EasyTier instances, using only a literal loopback
//! carrier. No public peer, STUN, TUN, credential file or external server.
use anyhow::Result;
use braid_native::{open, Bridge};
use braid_proto::rpc::{PathKind, StartParams};
use serde_json::json;
use std::{net::SocketAddr, time::Duration};
use tokio::time::{sleep, timeout};

fn config(name: &str, ip: &str, listen: &[String], peers: &[String]) -> StartParams {
    let config = json!({
        "network_name": "braid-local-test",
        "network_secret": "synthetic-loopback-test-only",
        "ip": ip,
        "listeners": listen,
        "peers": peers,
        "stun_servers": [],
    });
    StartParams {
        node_name: name.into(),
        state_dir: String::new(),
        core_data_addr: "127.0.0.1:0".parse().unwrap(),
        ipc_token_hex: String::new(),
        listen_port: 7733,
        driver_config: config.as_object().unwrap().clone(),
    }
}

fn endpoint(bridge: &Bridge) -> SocketAddr {
    let info = bridge.start_result();
    SocketAddr::new(info.self_underlay_ip, info.listen_port)
}

async fn routes_ready(a: &Bridge, b: &Bridge, name: &str) -> Result<()> {
    timeout(Duration::from_secs(15), async {
        loop {
            if let Some(peer) = a
                .peers()
                .await?
                .peers
                .into_iter()
                .find(|peer| peer.underlay_ip == endpoint(b).ip() && peer.online)
            {
                assert_eq!(peer.hostname, name);
                assert_eq!(peer.port, endpoint(b).port());
                assert_eq!(peer.path, PathKind::Direct);
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?
}

async fn exchange(a: &Bridge, b: &Bridge, bytes: &[u8]) -> Result<()> {
    assert_eq!(a.send_to(bytes, endpoint(b), 0).await?, bytes.len());
    let packet = timeout(Duration::from_secs(3), b.recv()).await??;
    assert_eq!(packet.peer_addr, endpoint(a));
    assert_eq!(packet.payload, bytes);
    assert_eq!(packet.token, [0; 16]);
    assert_eq!(packet.flags, 0);
    Ok(())
}

#[tokio::test]
async fn real_easytier_udp_duplex_restart_and_port_release() -> Result<()> {
    udp_carrier("[::1]:0").await
}

#[tokio::test]
async fn real_easytier_ipv4_udp_duplex_restart_and_port_release() -> Result<()> {
    udp_carrier("127.0.0.1:0").await
}

async fn udp_carrier(bind_addr: &str) -> Result<()> {
    let port = std::net::UdpSocket::bind(bind_addr)?.local_addr()?;
    let listener = [format!("udp://{port}")];
    let settings = config("listener", "10.174.0.1/24", &listener, &[]);
    for round in 0..2 {
        let a = open("easytier", settings.clone()).await?;
        let b = open("easytier", config("dialer", "10.174.0.2", &[], &listener)).await?;
        assert_eq!(endpoint(&a), "10.174.0.1:7733".parse()?);
        assert_eq!(endpoint(&b), "10.174.0.2:7733".parse()?);
        assert!(a.status().await?.online && b.status().await?.online);
        assert!(!a.status().await?.detail.contains("mock"));
        assert!(std::net::UdpSocket::bind(port).is_err());
        tokio::try_join!(
            routes_ready(&a, &b, "dialer"),
            routes_ready(&b, &a, "listener")
        )?;
        let data = [round; 1232];
        tokio::try_join!(exchange(&a, &b, &data), exchange(&b, &a, b"reverse\0\xff"))?;
        exchange(&a, &b, b"after duplex").await?;
        assert!(a
            .send_to(b"no route", "10.174.0.222:7733".parse()?, 0)
            .await
            .is_err());
        timeout(Duration::from_secs(5), a.stop()).await??;
        assert!(b.status().await?.online);
        std::net::UdpSocket::bind(port)?;
        timeout(Duration::from_secs(5), b.stop()).await??;
    }
    Ok(())
}

#[tokio::test]
async fn busy_carrier_fails_start_without_mock_fallback() -> Result<()> {
    busy_udp_carrier("[::1]:0").await
}

#[tokio::test]
async fn busy_ipv4_carrier_fails_start_without_mock_fallback() -> Result<()> {
    busy_udp_carrier("127.0.0.1:0").await
}

async fn busy_udp_carrier(bind_addr: &str) -> Result<()> {
    let reservation = std::net::UdpSocket::bind(bind_addr)?;
    let port = reservation.local_addr()?;
    let listener = [format!("udp://{port}")];
    let settings = config("conflict", "10.174.0.1/24", &listener, &[]);
    let result = open("easytier", settings.clone()).await;
    let error = result.err().expect("busy carrier must fail");
    assert!(!format!("{error:#}").contains("synthetic-loopback-test-only"));
    drop(reservation);
    let bridge = open("easytier", settings).await?;
    bridge.stop().await?;
    std::net::UdpSocket::bind(port)?;
    Ok(())
}

#[tokio::test]
async fn restart_one_real_tcp_endpoint_while_its_peer_stays_online() -> Result<()> {
    let carrier = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let listener = [format!("tcp://{carrier}")];
    let a = open("easytier", config("server", "10.174.0.1", &listener, &[])).await?;
    for round in 0..3 {
        let b = open("easytier", config("client", "10.174.0.2", &[], &listener)).await?;
        tokio::try_join!(
            routes_ready(&a, &b, "client"),
            routes_ready(&b, &a, "server")
        )?;
        // Initial route convergence after a client restart may briefly retain
        // the old peer id. Verify real traffic before calling recovery complete.
        timeout(Duration::from_secs(15), async {
            loop {
                let marker = [round, 0x5a];
                if a.send_to(&marker, endpoint(&b), 0).await.is_ok() {
                    if let Ok(packet) = timeout(Duration::from_millis(100), b.recv()).await {
                        let packet = packet?;
                        assert_eq!(packet.peer_addr, endpoint(&a));
                        assert_eq!(packet.payload, marker);
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await??;
        exchange(&b, &a, &[round, 0xa5]).await?;
        timeout(Duration::from_secs(5), b.stop()).await??;
        assert!(a.status().await?.online);
    }
    a.stop().await?;
    std::net::TcpListener::bind(carrier)?;
    Ok(())
}
