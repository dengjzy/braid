#![cfg(feature = "embedded")]
//! Real packet devices are never needed here. The wire protocol, routing,
//! crypto, shared Go archive and native adapters are the product versions.
#[path = "common/packets.rs"]
#[allow(dead_code)]
mod packets;

use braid_core::config::{BraidConfig, DriverKind};
use braid_core::engine::{BraidEngine, ComponentStatus, EngineHandle, EngineOptions, PeerStatus};
use braid_core::identity::Identity;
use braid_core::lazy::DriverLifecycle;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use packets::{icmp, LAPTOP, MTU, NAS};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout, Instant};

const DRIVERS: [DriverKind; 6] = [
    DriverKind::Direct,
    DriverKind::Tailscale,
    DriverKind::Netbird,
    DriverKind::Easytier,
    DriverKind::Vnt,
    DriverKind::Zerotier,
];
const DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(15);

type Addresses = BTreeMap<DriverKind, SocketAddr>;

fn reserve(held: &mut Vec<UdpSocket>) -> Addresses {
    DRIVERS
        .into_iter()
        .map(|driver| {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = socket.local_addr().unwrap();
            held.push(socket);
            (driver, addr)
        })
        .collect()
}

fn mock(addr: SocketAddr) -> Value {
    json!({"enabled":true,"binary":"missing-worker",
        "driver_config":{"mock_loopback":true,"mock_bind_addr":addr}})
}

fn config(node: &str, ip: Ipv4Addr, addresses: &Addresses) -> Value {
    let mut drivers = json!({});
    for (&driver, &addr) in addresses {
        drivers[driver.as_str()] = if driver == DriverKind::Direct {
            json!({"listen":addr})
        } else {
            mock(addr)
        };
    }
    json!({"node":node,"overlay":{"cidr":"10.173.0.0/16","ip":ip},
        "drivers":drivers, "update":{"enabled":false}})
}

fn peer(ip: Ipv4Addr, identity: &Identity, mut remote: Addresses) -> Value {
    let direct = remote.remove(&DriverKind::Direct).unwrap();
    json!({"ip":ip,"pubkey":identity.public_key_string(),
        "static_direct":[direct],"underlay":remote})
}

async fn start(root: &Path, cfg: Value, identity: Identity) -> (BraidEngine, ChannelPacketPort) {
    let config = BraidConfig::from_yaml(&cfg.to_string()).unwrap();
    let mut options = EngineOptions::from_config(&config, &root.join(&config.node)).unwrap();
    options.base_dir = None;
    let (device, port) = ChannelPacketDevice::new(MTU, 128);
    let engine = BraidEngine::start(config, identity, Arc::new(device), options)
        .await
        .unwrap();
    (engine, port)
}

async fn wait_for_channel(
    handle: &EngineHandle,
    driver: DriverKind,
    check: impl Fn(&ComponentStatus) -> bool,
) -> ComponentStatus {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let status = handle
            .components()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.driver == driver)
            .unwrap();
        if check(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "channel did not converge: {status:?}"
        );
        sleep(POLL).await;
    }
}

async fn connected(handle: &EngineHandle, peer: &str, paths: usize) -> PeerStatus {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let node = handle.status().await.unwrap();
        assert!(node.embedded);
        assert_eq!(node.pid, Some(std::process::id()));
        let peer = node.peers[peer].clone();
        if peer.session_ids.is_some()
            && peer.links.iter().filter(|l| l.state.is_up()).count() == paths
        {
            return peer;
        }
        assert!(Instant::now() < deadline, "peer did not converge: {peer:?}");
        sleep(POLL).await;
    }
}

async fn echo(a: &mut ChannelPacketPort, b: &mut ChannelPacketPort, seq: u16) {
    let request = icmp(LAPTOP, NAS, seq, 8);
    let reply = icmp(NAS, LAPTOP, seq, 0);
    a.send(request.clone()).await.unwrap();
    assert_eq!(timeout(DEADLINE, b.recv()).await.unwrap(), Some(request));
    b.send(reply.clone()).await.unwrap();
    assert_eq!(timeout(DEADLINE, a.recv()).await.unwrap(), Some(reply));
}

async fn probe(
    handle: &EngineHandle,
    name: &str,
    remote: &Addresses,
    sleeping: Option<DriverKind>,
) {
    let round = handle.ping(name).await.unwrap();
    assert!(round.fused_ms.is_some(), "{round:?}");
    assert_eq!(round.links.len(), remote.len(), "{round:?}");
    for (&driver, addr) in remote {
        let link = format!("{driver}/{addr}");
        if sleeping == Some(driver) {
            assert_eq!(&round.skipped[&link], "sleeping");
            assert!(round.links[&link].is_none());
        } else {
            assert!(round.links[&link].is_some(), "{round:?}");
        }
    }
}

fn endpoint(status: &ComponentStatus) -> SocketAddr {
    assert!(status.online && status.embedded && !status.restart_required);
    assert!(status.binary.is_none() && status.rss_bytes.is_none());
    assert!(status.stats.queue_capacity > 0);
    if status.driver == DriverKind::Direct {
        assert!(status.sidecar.is_none());
        return status.direct_addr.unwrap();
    }
    let snapshot = status.sidecar.as_ref().unwrap();
    assert!(snapshot.pid.is_none() && snapshot.sha256.is_none());
    let ready = snapshot.start.as_ref().unwrap();
    assert_eq!(ready.driver, status.driver.as_str());
    assert!(ready.capabilities.userspace_no_tun && ready.capabilities.udp);
    assert_ne!(ready.listen_port, 0);
    SocketAddr::new(ready.self_underlay_ip, ready.listen_port)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_channel_can_sleep_while_five_others_carry_authenticated_traffic() {
    let root = tempfile::tempdir().unwrap();
    let mut held = Vec::new();
    let (left, right) = (reserve(&mut held), reserve(&mut held));
    let (id_a, id_b) = (Identity::generate(), Identity::generate());
    let mut a = config("laptop", LAPTOP, &left);
    let mut b = config("nas", NAS, &right);
    a["peers"]["nas"] = peer(NAS, &id_b, right.clone());
    b["peers"]["laptop"] = peer(LAPTOP, &id_a, left.clone());
    drop(held);
    let ((a, mut port_a), (b, mut port_b)) =
        tokio::join!(start(root.path(), a, id_a), start(root.path(), b, id_b));
    let (ha, hb) = (a.handle(), b.handle());
    let (pa, pb) = tokio::join!(connected(&ha, "nas", 6), connected(&hb, "laptop", 6));
    let ids = pa.session_ids.unwrap();
    assert_eq!(pb.session_ids, Some((ids.1, ids.0)));
    let mut generations = BTreeMap::from_iter(DRIVERS.map(|driver| (driver, 1)));
    echo(&mut port_a, &mut port_b, 0).await;
    for (i, driver) in DRIVERS.into_iter().enumerate() {
        for handle in [&ha, &hb] {
            handle.sleep_driver(driver).await.unwrap();
            handle.sleep_driver(driver).await.unwrap();
            let c =
                wait_for_channel(handle, driver, |c| c.state == DriverLifecycle::Sleeping).await;
            assert!(!c.online && c.sidecar.is_none() && c.direct_addr.is_none());
        }
        // The stopped generation can own neither the carrier nor queued callbacks.
        let sockets = [left[&driver], right[&driver]].map(|addr| UdpSocket::bind(addr).unwrap());
        tokio::join!(
            probe(&ha, "nas", &right, Some(driver)),
            probe(&hb, "laptop", &left, Some(driver))
        );
        echo(&mut port_a, &mut port_b, i as u16 + 1).await;
        drop(sockets);
        *generations.get_mut(&driver).unwrap() += 1;
        for handle in [&ha, &hb] {
            handle.wake_driver(driver).await.unwrap();
            handle.wake_driver(driver).await.unwrap();
        }
        let (pa, pb) = tokio::join!(connected(&ha, "nas", 6), connected(&hb, "laptop", 6));
        assert_eq!(pa.session_ids, Some(ids));
        assert_eq!(pb.session_ids, Some((ids.1, ids.0)));
        tokio::join!(
            probe(&ha, "nas", &right, None),
            probe(&hb, "laptop", &left, None)
        );
        for (handle, addresses) in [(&ha, &left), (&hb, &right)] {
            let components = handle.components().await.unwrap();
            assert_eq!(components.len(), 6);
            for c in components {
                assert_eq!(endpoint(&c), addresses[&c.driver]);
                assert_eq!(c.generation, generations[&c.driver]);
                assert!(c.stats.tx_packets > 0 && c.stats.rx_packets > 0);
                assert_eq!(
                    (c.stats.tx_errors, c.stats.rx_errors, c.stats.poll_errors),
                    (0, 0, 0)
                );
            }
        }
    }
    // Wire duplication across carriers must never duplicate device delivery.
    assert!(timeout(Duration::from_millis(70), port_a.recv())
        .await
        .is_err());
    assert!(timeout(Duration::from_millis(70), port_b.recv())
        .await
        .is_err());
    let (a, b) = tokio::join!(a.shutdown(), b.shutdown());
    a.unwrap();
    b.unwrap();
    for addr in left.values().chain(right.values()) {
        UdpSocket::bind(addr).unwrap();
    }
    for node in ["laptop", "nas"] {
        assert!(!root.path().join(node).join("sock").exists());
    }
}

#[tokio::test]
async fn failed_start_retries_in_isolation_and_sleep_cancels_a_pending_retry() {
    let root = tempfile::tempdir().unwrap();
    let mut held = Vec::new();
    let addresses = reserve(&mut held);
    let busy = [DriverKind::Tailscale, DriverKind::Vnt];
    held.retain(|s| busy.iter().any(|d| addresses[d] == s.local_addr().unwrap()));
    let cfg = config("laptop", LAPTOP, &addresses);
    let (engine, _port) = start(root.path(), cfg, Identity::generate()).await;
    let handle = engine.handle();
    for driver in busy {
        let c = wait_for_channel(&handle, driver, |c| c.last_error.is_some()).await;
        assert_eq!(c.state, DriverLifecycle::Starting);
        assert!(!c.online && !c.restart_required);
        let info = c.sidecar.unwrap();
        assert!(info.restart_delay_ms.is_some() && info.start.is_none());
    }
    handle.sleep_driver(DriverKind::Vnt).await.unwrap();
    drop(held);
    let c = wait_for_channel(&handle, DriverKind::Tailscale, |c| c.online).await;
    assert_eq!(endpoint(&c), addresses[&DriverKind::Tailscale]);
    assert!(c.generation >= 2 && c.last_error.is_none());
    assert!(c.sidecar.unwrap().restart_count >= 1);
    let c = wait_for_channel(&handle, DriverKind::Vnt, |c| {
        c.state == DriverLifecycle::Sleeping
    })
    .await;
    assert_eq!(c.generation, 1);
    handle.wake_driver(DriverKind::Vnt).await.unwrap();
    wait_for_channel(&handle, DriverKind::Vnt, |c| c.online).await;
    for c in handle.components().await.unwrap() {
        assert_eq!(endpoint(&c), addresses[&c.driver]);
        if !busy.contains(&c.driver) {
            assert_eq!(c.generation, 1);
        }
    }
    engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn lazy_wakes_use_actual_ephemeral_endpoints_and_protect_always_on() {
    let root = tempfile::tempdir().unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let addresses = BTreeMap::from_iter(DRIVERS.map(|driver| (driver, addr)));
    let mut cfg = config("laptop", LAPTOP, &addresses);
    cfg["lazy"] = json!({"mode":"asymmetric", "idle_peer_k":0, "always_on":["netbird"],
        "probe_strategy":"off","sleep_grace":0,"rendezvous_interval":0});
    let (engine, _port) = start(root.path(), cfg, Identity::generate()).await;
    let handle = engine.handle();
    let netbird = wait_for_channel(&handle, DriverKind::Netbird, |c| c.online).await;
    assert_eq!(endpoint(&netbird).ip(), addr.ip());
    assert!(handle.sleep_driver(DriverKind::Netbird).await.is_err());
    for driver in [DriverKind::Easytier, DriverKind::Tailscale] {
        let c = wait_for_channel(&handle, driver, |c| c.state == DriverLifecycle::Sleeping).await;
        assert_eq!(c.generation, 0);
        for generation in 1..=3 {
            handle.wake_driver(driver).await.unwrap();
            let c = wait_for_channel(&handle, driver, |c| c.online).await;
            let local = endpoint(&c);
            assert_eq!(local.ip(), addr.ip());
            assert_eq!(c.generation, generation);
            handle.sleep_driver(driver).await.unwrap();
            wait_for_channel(&handle, driver, |c| c.state == DriverLifecycle::Sleeping).await;
            UdpSocket::bind(local).unwrap();
        }
    }
    assert_eq!(
        endpoint(&wait_for_channel(&handle, DriverKind::Netbird, |c| c.online).await),
        endpoint(&netbird)
    );
    engine.shutdown().await.unwrap();
}

// The real userspace engine is intentionally exercised only inside a fresh
// loopback network namespace. Neither end is given any external discovery URL.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run with only lo in an isolated network namespace"]
async fn direct_and_real_easytier_discover_exchange_and_recover_independently() {
    let interfaces = std::fs::read_to_string("/proc/self/net/dev").unwrap();
    assert_eq!(
        interfaces
            .lines()
            .skip(2)
            .map(|line| line.split(':').next().unwrap().trim())
            .collect::<Vec<_>>(),
        ["lo"]
    );
    assert!(if_addrs::get_if_addrs()
        .unwrap()
        .iter()
        .all(|i| i.ip().is_loopback()));
    let root = tempfile::tempdir().unwrap();
    let (id_a, id_b) = (Identity::generate(), Identity::generate());
    let local = UdpSocket::bind("127.0.0.1:0").unwrap();
    let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
    let carrier = UdpSocket::bind("[::1]:0").unwrap().local_addr().unwrap();
    let mut left = BTreeMap::from([(DriverKind::Direct, local.local_addr().unwrap())]);
    let mut right = BTreeMap::from([(DriverKind::Direct, remote.local_addr().unwrap())]);
    let mut a = config("laptop", LAPTOP, &left);
    let mut b = config("nas", NAS, &right);
    // Start with only Direct peer addresses. Both EasyTier paths must come
    // from the manager's authenticated peer configuration and SDK polling.
    a["peers"]["nas"] = peer(NAS, &id_b, right.clone());
    b["peers"]["laptop"] = peer(LAPTOP, &id_a, left.clone());
    let secret = format!("{:032x}", rand::random::<u128>());
    let et = |ip: &str, listeners: Value, peers: Value| {
        json!({
            "enabled":true, "listen_port":7733, "network_name":"isolated-braid-test", "ip":ip,
            "driver_config":{"network_secret":secret,"listeners":listeners,"peers":peers,"stun_servers":[]}
        })
    };
    let url = json!([format!("udp://{carrier}")]);
    a["drivers"]["easytier"] = et("10.174.0.1", url.clone(), json!([]));
    b["drivers"]["easytier"] = et("10.174.0.2", json!([]), url);
    left.insert(DriverKind::Easytier, "10.174.0.1:7733".parse().unwrap());
    right.insert(DriverKind::Easytier, "10.174.0.2:7733".parse().unwrap());
    drop((local, remote));
    let (a, mut port_a) = start(root.path(), a, id_a).await;
    let ha = a.handle();
    wait_for_channel(&ha, DriverKind::Easytier, |c| c.online).await;
    let (b, mut port_b) = start(root.path(), b, id_b).await;
    let hb = b.handle();
    let (pa, pb) = tokio::join!(connected(&ha, "nas", 2), connected(&hb, "laptop", 2));
    let ids = pa.session_ids.unwrap();
    assert_eq!(pb.session_ids, Some((ids.1, ids.0)));
    for h in [&ha, &hb] {
        let c = wait_for_channel(h, DriverKind::Easytier, |c| c.peer_count == 1).await;
        assert!(!c.mock_loopback);
    }
    echo(&mut port_a, &mut port_b, 1).await;
    for (i, driver) in [DriverKind::Direct, DriverKind::Easytier]
        .into_iter()
        .enumerate()
    {
        for h in [&ha, &hb] {
            h.sleep_driver(driver).await.unwrap();
            wait_for_channel(h, driver, |c| c.state == DriverLifecycle::Sleeping).await;
        }
        let released = UdpSocket::bind(if driver == DriverKind::Direct {
            left[&driver]
        } else {
            carrier
        })
        .unwrap();
        tokio::join!(
            probe(&ha, "nas", &right, Some(driver)),
            probe(&hb, "laptop", &left, Some(driver))
        );
        for n in 0..5 {
            echo(&mut port_a, &mut port_b, 10 * (i as u16 + 1) + n).await;
        }
        drop(released);
        for h in [&ha, &hb] {
            h.wake_driver(driver).await.unwrap();
            wait_for_channel(h, driver, |c| c.online).await;
        }
        let (pa, pb) = tokio::join!(connected(&ha, "nas", 2), connected(&hb, "laptop", 2));
        assert_eq!(pa.session_ids, Some(ids));
        assert_eq!(pb.session_ids, Some((ids.1, ids.0)));
        tokio::join!(
            probe(&ha, "nas", &right, None),
            probe(&hb, "laptop", &left, None)
        );
    }
    assert!(timeout(Duration::from_millis(100), port_a.recv())
        .await
        .is_err());
    assert!(timeout(Duration::from_millis(100), port_b.recv())
        .await
        .is_err());
    let (a, b) = tokio::join!(a.shutdown(), b.shutdown());
    a.unwrap();
    b.unwrap();
    UdpSocket::bind(carrier).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symmetric_wakes_can_rotate_ports_beyond_the_path_limit() {
    let root = tempfile::tempdir().unwrap();
    let (id_a, id_b) = (Identity::generate(), Identity::generate());
    let local = UdpSocket::bind("127.0.0.1:0").unwrap();
    let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut left = BTreeMap::from([(DriverKind::Direct, local.local_addr().unwrap())]);
    let mut right = BTreeMap::from([(DriverKind::Direct, remote.local_addr().unwrap())]);
    let mut a = config("laptop", LAPTOP, &left);
    let mut b = config("nas", NAS, &right);
    a["peers"]["nas"] = peer(NAS, &id_b, right.clone());
    b["peers"]["laptop"] = peer(LAPTOP, &id_a, left.clone());
    let driver = DriverKind::Tailscale;
    for cfg in [&mut a, &mut b] {
        cfg["drivers"][driver.as_str()] = mock(([127, 0, 0, 1], 0).into());
        cfg["lazy"] = json!({"mode":"symmetric","idle_peer_k":0,"probe_strategy":"off",
            "sleep_grace":0,"rendezvous_interval":0});
    }
    drop((local, remote));
    let ((a, _port_a), (b, _port_b)) =
        tokio::join!(start(root.path(), a, id_a), start(root.path(), b, id_b));
    let (ha, hb) = (a.handle(), b.handle());
    let ids = connected(&ha, "nas", 1).await.session_ids;
    connected(&hb, "laptop", 1).await;
    // Keep each old port busy so every authenticated wake uses a different
    // endpoint. No previous generation should consume a path slot forever.
    let mut held = Vec::new();
    for generation in 1..=18 {
        ha.wake_driver(driver).await.unwrap();
        let ca = wait_for_channel(&ha, driver, |c| c.online).await;
        let cb = wait_for_channel(&hb, driver, |c| c.online).await;
        assert_eq!(ca.generation, generation);
        assert_eq!(cb.generation, 1);
        left.insert(driver, endpoint(&ca));
        right.insert(driver, endpoint(&cb));
        let new_link = format!("{driver}/{}", left[&driver]);
        timeout(DEADLINE, async {
            while !hb.status().await.unwrap().peers["laptop"]
                .links
                .iter()
                .any(|l| l.id == new_link && l.state.is_up())
            {
                sleep(POLL).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("did not learn {new_link} after wake {generation}"));
        assert_eq!(connected(&ha, "nas", 2).await.session_ids, ids);
        tokio::join!(
            probe(&ha, "nas", &right, None),
            probe(&hb, "laptop", &left, None)
        );
        ha.sleep_driver(driver).await.unwrap();
        wait_for_channel(&ha, driver, |c| c.state == DriverLifecycle::Sleeping).await;
        held.push(UdpSocket::bind(left[&driver]).unwrap());
    }
    let (a, b) = tokio::join!(a.shutdown(), b.shutdown());
    a.unwrap();
    b.unwrap();
}
