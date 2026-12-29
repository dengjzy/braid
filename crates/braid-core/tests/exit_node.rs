//! Exit routing and capability exchange over authenticated UDP sessions.
//! The in-memory packet devices keep these checks independent of host routes.

#[path = "exit_node/api.rs"]
mod api;
#[path = "exit_node/proxy.rs"]
mod proxy;

use braid_core::config::{BraidConfig, ExitMode, ExitNodeConfig};
use braid_core::engine::{BraidEngine, EngineOptions};
use braid_core::identity::Identity;
use braid_core::sync::{ControlMessage, SignedExitCap};
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const DELL: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 20);
const UBUNTU: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 30);
const INTERNET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const UNDERLAY: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 87);

struct Pair {
    dell: BraidEngine,
    ubuntu: BraidEngine,
    dell_port: ChannelPacketPort,
    ubuntu_port: ChannelPacketPort,
    dell_path: PathBuf,
    ubuntu_path: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start_test_node(
    path: &Path,
    node: &str,
    identity: Identity,
    peer: &Identity,
    endpoint: Option<SocketAddr>,
) -> (BraidEngine, ChannelPacketPort) {
    let (local_ip, peer_name, peer_ip) = if node == "ubuntu" {
        (UBUNTU, "dell", DELL)
    } else {
        (DELL, "ubuntu", UBUNTU)
    };
    let advertise = node == "ubuntu";
    let endpoints = endpoint
        .map(|a| format!("\n    static_direct: ['{a}']"))
        .unwrap_or_default();
    let base = path.parent().unwrap();
    std::fs::create_dir_all(base).unwrap();
    identity.write(base.join("identity.key")).unwrap();
    std::fs::write(path, format!(
        "node: {node}\n\
         overlay: {{ cidr: 10.173.0.0/16, ip: {local_ip} }}\n\
         drivers: {{ direct: {{ enabled: true, listen: '127.0.0.1:0' }} }}\n\
         exit_node: {{ advertise: {advertise}, local_proxy_listen: '127.0.0.1:0' }}\n\
         peers:\n  {peer_name}:\n    ip: {peer_ip}\n    pubkey: '{}'\n    underlay: {{ netbird: ['{UNDERLAY}:7733'] }}{endpoints}\n",
        peer.public_key_string()
    )).unwrap();
    let cfg = BraidConfig::load(path).unwrap();
    let (device, port) = ChannelPacketDevice::new(cfg.overlay.mtu, 32);
    let options = EngineOptions {
        config_path: Some(path.to_owned()),
        ..EngineOptions::default()
    };
    let engine = BraidEngine::start(cfg, identity, Arc::new(device), options)
        .await
        .unwrap();
    (engine, port)
}

async fn start_pair() -> Pair {
    let dir = tempfile::tempdir().unwrap();
    let ubuntu_path = dir.path().join("ubuntu/braid.yaml");
    let dell_path = dir.path().join("dell/braid.yaml");
    let ubuntu_id = Identity::generate();
    let dell_id = Identity::generate();
    let (ubuntu, ubuntu_port) =
        start_test_node(&ubuntu_path, "ubuntu", ubuntu_id.clone(), &dell_id, None).await;
    let (dell, dell_port) = start_test_node(
        &dell_path,
        "dell",
        dell_id,
        &ubuntu_id,
        ubuntu.direct_addr(),
    )
    .await;
    timeout(Duration::from_secs(8), async {
        loop {
            let d = dell.handle().status().await.unwrap();
            let u = ubuntu.handle().status().await.unwrap();
            if d.peers["ubuntu"].can_exit
                && d.peers["ubuntu"].links.iter().any(|l| l.primary)
                && u.peers["dell"].links.iter().any(|l| l.primary)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("encrypted peering and startup capability");
    Pair {
        dell,
        ubuntu,
        dell_port,
        ubuntu_port,
        dell_path,
        ubuntu_path,
        _dir: dir,
    }
}

// A raw IPv4 datagram with the experimental protocol number and a valid checksum.
fn packet(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8) -> Vec<u8> {
    let mut bytes = vec![0; 24];
    bytes[..4].copy_from_slice(&[0x45, 0, 0, 24]);
    bytes[8] = ttl;
    bytes[9] = 253;
    bytes[12..16].copy_from_slice(&src.octets());
    bytes[16..20].copy_from_slice(&dst.octets());
    bytes[20..].copy_from_slice(b"data");
    let mut sum: u32 = bytes[..20]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&word| u32::from(u16::from_be_bytes(word)))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    bytes[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    bytes
}

async fn assert_delivery(port: &mut ChannelPacketPort, expected: &[u8]) {
    let actual = timeout(Duration::from_secs(2), port.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn only_the_owner_can_sign_a_capability() {
    let owner = Identity::generate();
    let cap = SignedExitCap::sign(&owner, true, 7736, 42).unwrap();
    assert_eq!(cap.verify().unwrap(), owner.public_key());
    let msg = ControlMessage::ExitCap(cap.clone());
    assert_eq!(ControlMessage::decode(&msg.encode().unwrap()).unwrap(), msg);
    let mut tampered = cap.clone();
    tampered.exit_proxy_port += 1;
    assert!(tampered.verify().is_err());
    let mut wrong = SignedExitCap::sign(&Identity::generate(), true, 7736, 42).unwrap();
    wrong.node_pubkey = cap.node_pubkey;
    assert!(wrong.verify().is_err());
}

#[tokio::test]
async fn proxy_tracks_loss_and_recovery_without_rebinding_the_listener() {
    let mut pair = start_pair().await;
    let client = pair.dell.handle();
    let mut cfg = BraidConfig::load(&pair.dell_path).unwrap().exit_node;
    cfg.use_node = Some("ubuntu".into());
    cfg.mode = ExitMode::Proxy;
    let initial = client.update_exit_node(cfg).await.unwrap();
    assert!(initial.tun_name.is_none());
    assert!(initial.proxy_active && initial.local_proxy_bound.is_some());

    // One real mesh packet puts the route in active probe mode.
    let marker = packet(DELL, UBUNTU, 64);
    pair.dell_port.send(marker.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &marker).await;
    pair.ubuntu.shutdown().await.unwrap();
    timeout(Duration::from_secs(6), async {
        loop {
            let status = client.status().await.unwrap();
            let peer = &status.peers["ubuntu"];
            if peer.links.iter().all(|link| !link.state.is_up()) {
                assert!(peer.can_exit && peer.session_ids.is_some());
                assert!(!status.exit_node.proxy_active);
                assert_eq!(
                    status.exit_node.local_proxy_bound,
                    initial.local_proxy_bound
                );
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("lost last route while retaining the signed advertisement");

    let (restored, _port) = start_test_node(
        &pair._dir.path().join("restored/braid.yaml"),
        "ubuntu",
        Identity::load(pair.ubuntu_path.with_file_name("identity.key")).unwrap(),
        &Identity::load(pair.dell_path.with_file_name("identity.key")).unwrap(),
        pair.dell.direct_addr(),
    )
    .await;
    timeout(Duration::from_secs(8), async {
        loop {
            let status = client.status().await.unwrap();
            if status.exit_node.proxy_active {
                assert!(status.peers["ubuntu"].links.iter().any(|link| link.primary));
                assert_eq!(
                    status.exit_node.local_proxy_bound,
                    initial.local_proxy_bound
                );
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("proxy resumed after the same peer reconnected");
    restored.shutdown().await.unwrap();
    pair.dell.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoked_exit_drops_internet_packets_before_planning_and_keeps_mesh_connectivity() {
    let mut pair = start_pair().await;
    let client = pair.dell.handle();
    let mut cfg = BraidConfig::load(&pair.dell_path).unwrap().exit_node;
    cfg.use_node = Some("ubuntu".into());
    client.update_exit_node(cfg).await.unwrap();
    pair.ubuntu
        .handle()
        .update_exit_node(ExitNodeConfig::default())
        .await
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while client.status().await.unwrap().peers["ubuntu"].can_exit {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let denied = packet(DELL, INTERNET, 64);
    let marker = packet(DELL, UBUNTU, 64);
    pair.dell_port.send(denied).await.unwrap();
    pair.dell_port.send(marker.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &marker).await;
    let status = client.status().await.unwrap();
    assert_eq!(status.exit_node.config.use_node.as_deref(), Some("ubuntu"));
    assert!(!status.exit_node.proxy_active);
    // The receiver would also discard an Internet packet after withdrawing
    // its capability. Check that the sender only charged the mesh packet.
    let route = status.peers["ubuntu"].explanation.as_ref().unwrap();
    assert_eq!(
        route.projected_egress_bytes,
        Some(route.packet_bytes + marker.len())
    );
    pair.dell.shutdown().await.unwrap();
    pair.ubuntu.shutdown().await.unwrap();
}

#[tokio::test]
async fn exit_traffic_and_returns_obey_loop_guards_and_live_mode_switches() {
    let mut pair = start_pair().await;
    let client = pair.dell.handle();
    let server = pair.ubuntu.handle();
    let mut cfg = BraidConfig::load(&pair.dell_path).unwrap();
    cfg.exit_node.use_node = Some("ubuntu".into());
    cfg.exit_node.advertise = true;
    assert!(cfg.validate().is_err());
    assert!(client
        .update_exit_node(cfg.exit_node.clone())
        .await
        .is_err());
    cfg.exit_node.advertise = false;
    let status = client
        .update_exit_node(cfg.exit_node.clone())
        .await
        .unwrap();
    assert!(!status.os_route_active && status.os_route_error.is_none());
    assert!(status.proxy_active);

    let request = packet(DELL, INTERNET, 64);
    pair.dell_port.send(request.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &request).await;
    let response = packet(INTERNET, DELL, 62);
    pair.ubuntu_port.send(response.clone()).await.unwrap();
    assert_delivery(&mut pair.dell_port, &response).await;

    for denied in [
        packet(DELL, Ipv4Addr::new(192, 168, 1, 1), 64),
        packet(DELL, Ipv4Addr::new(100, 100, 100, 100), 64),
        packet(DELL, INTERNET, 1),
        packet(DELL, UNDERLAY, 64),
        packet(DELL, Ipv4Addr::new(10, 173, 99, 99), 64),
        packet(UBUNTU, INTERNET, 64),
        packet(DELL, Ipv4Addr::LOCALHOST, 64),
        packet(DELL, Ipv4Addr::BROADCAST, 64),
        vec![0x45; 8],
    ] {
        pair.dell_port.send(denied).await.unwrap();
    }
    // The next delivered packet must be this marker, after all denied packets.
    pair.dell_port.send(request.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &request).await;

    cfg.exit_node.allow_lan = false;
    client
        .update_exit_node(cfg.exit_node.clone())
        .await
        .unwrap();
    let lan = packet(DELL, Ipv4Addr::new(192, 168, 1, 1), 64);
    pair.dell_port.send(lan.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &lan).await;

    cfg.exit_node.mode = ExitMode::Proxy;
    client
        .update_exit_node(cfg.exit_node.clone())
        .await
        .unwrap();
    pair.dell_port.send(request).await.unwrap();
    let mesh = packet(DELL, UBUNTU, 64);
    pair.dell_port.send(mesh.clone()).await.unwrap();
    assert_delivery(&mut pair.ubuntu_port, &mesh).await;
    pair.ubuntu_port.send(response).await.unwrap();
    let mesh_return = packet(UBUNTU, DELL, 64);
    pair.ubuntu_port.send(mesh_return.clone()).await.unwrap();
    assert_delivery(&mut pair.dell_port, &mesh_return).await;

    let mut advertised = BraidConfig::load(&pair.ubuntu_path).unwrap().exit_node;
    advertised.exit_proxy_port = 8777;
    server.update_exit_node(advertised).await.unwrap();
    timeout(Duration::from_secs(3), async {
        while client.status().await.unwrap().peers["ubuntu"].exit_proxy_port != 8777 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    server
        .update_exit_node(ExitNodeConfig::default())
        .await
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while client.status().await.unwrap().peers["ubuntu"].can_exit {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!client.status().await.unwrap().exit_node.proxy_active);
    pair.dell.shutdown().await.unwrap();
    pair.ubuntu.shutdown().await.unwrap();
}
