#![cfg(all(unix, not(feature = "embedded")))]

#[path = "common/packets.rs"]
mod packets;
#[path = "go_sidecar_interop/rpc.rs"]
mod rpc;

use braid_core::config::{BraidConfig, DriverKind};
use braid_core::engine::{BraidEngine, EngineOptions, PeerStatus};
use braid_core::identity::Identity;
use braid_core::link_router::{LinkState, SwitchReason};
use braid_core::transport::SidecarSnapshot;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use braid_proto::wire::FrameType;
use packets::{icmp, packet_id, tcp, tcp_checksum, LAPTOP, MTU, NAS};
use rpc::{mock_sidecar_options, mock_sidecar_tempdir};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::{sleep, sleep_until, timeout, Instant};

const DEADLINE: Duration = Duration::from_secs(8);
const DRIVERS: [DriverKind; 2] = [DriverKind::Tailscale, DriverKind::Netbird];
const STREAM_LENGTH: u16 = 85;
const KILL_AT: u16 = 10;
const SYN_ID: u16 = 300;
const BULK_START: u16 = 400;
const BULK_COUNT: u16 = 10;

#[tokio::test]
async fn go_sidecars_rpc_and_udp_ipc_interop() {
    rpc::verify_rpc_and_udp_ipc_interop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_rust_engines_failover_across_real_go_sidecars() {
    let root = mock_sidecar_tempdir();
    let ts_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let nb_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoints = [
        ts_socket.local_addr().unwrap(),
        nb_socket.local_addr().unwrap(),
    ];
    let [primary, backup] = std::array::from_fn(|i| format!("{}/{}", DRIVERS[i], endpoints[i]));

    let laptop_identity = Identity::generate();
    let nas_identity = Identity::generate();
    let laptop_config = config("laptop", LAPTOP, "nas", NAS, &nas_identity, endpoints);
    let nas_config = config("nas", NAS, "laptop", LAPTOP, &laptop_identity, endpoints);
    let dup_max_rtt_diff_ms = laptop_config.routing.dup_max_rtt_diff_ms as f64;
    let (laptop_device, mut laptop_tun) = ChannelPacketDevice::new(MTU, 256);
    let (nas_device, mut nas_tun) = ChannelPacketDevice::new(MTU, 256);
    let (laptop, nas) = tokio::join!(
        BraidEngine::start(
            laptop_config,
            laptop_identity,
            Arc::new(laptop_device),
            engine_options(root.path(), "laptop"),
        ),
        BraidEngine::start(
            nas_config,
            nas_identity,
            Arc::new(nas_device),
            engine_options(root.path(), "nas"),
        ),
    );
    let laptop = laptop.unwrap();
    let nas = nas.unwrap();
    assert!(laptop.direct_addr().is_none() && nas.direct_addr().is_none());

    let ([laptop_ts, laptop_nb], [nas_ts, nas_nb]) =
        tokio::join!(wait_for_sidecars(&laptop), wait_for_sidecars(&nas));
    let pid = laptop_ts.pid.unwrap();
    // Establish Tailscale as primary while the NetBird relay discards probes.
    let ts_link = Relay::start(ts_socket, [&laptop_ts, &nas_ts], true);
    let nb_link = Relay::start(nb_socket, [&laptop_nb, &nas_nb], false);
    tokio::join!(
        wait_for_peer(&laptop, "nas", &primary, None),
        wait_for_peer(&nas, "laptop", &primary, None),
    );

    let request = icmp(LAPTOP, NAS, 1, 8);
    laptop_tun.send(request.clone()).await.unwrap();
    assert_eq!(receive(&mut nas_tun, "ICMP echo request").await, request);
    let reply = icmp(NAS, LAPTOP, 1, 0);
    nas_tun.send(reply.clone()).await.unwrap();
    assert_eq!(receive(&mut laptop_tun, "ICMP echo reply").await, reply);

    nb_link.enable();
    let (laptop_peer, nas_peer) = tokio::join!(
        wait_for_peer(&laptop, "nas", &primary, Some(dup_max_rtt_diff_ms)),
        wait_for_peer(&nas, "laptop", &primary, Some(dup_max_rtt_diff_ms)),
    );
    let session = laptop_peer
        .session_ids
        .expect("laptop negotiated a session");
    assert_eq!(nas_peer.session_ids, Some((session.1, session.0)));

    tokio::join!(
        send_during_failure(&mut laptop_tun, pid, &ts_link, &nb_link),
        verify_stream(&mut nas_tun),
    );

    let peer = wait_for_peer(&laptop, "nas", &backup, None).await;
    let failed = peer.links.iter().find(|link| link.id == primary).unwrap();
    assert!(!matches!(failed.state, LinkState::Up { .. }));
    assert_eq!(peer.session_ids, Some(session));
    let events = laptop.handle().events(50).await.unwrap();
    assert!(
        events.iter().any(|event| {
            event.peer == "nas"
                && event.old_link.as_deref() == Some(&primary)
                && event.new_link.as_deref() == Some(&backup)
                && event.reason == SwitchReason::SidecarOffline
        }),
        "missing sidecar-driven failover from {primary} to {backup}: {events:?}",
    );

    let before_ts = ts_link.data_count();
    let before_nb = nb_link.data_count();
    for id in BULK_START..BULK_START + BULK_COUNT {
        let bulk = tcp(id, 0x18, &[], &[0x5a; 1000]);
        laptop_tun.send(bulk.clone()).await.unwrap();
        assert_eq!(receive(&mut nas_tun, "bulk TCP over NetBird").await, bulk);
    }
    assert_eq!(ts_link.data_count(), before_ts);
    assert_eq!(nb_link.data_count(), before_nb + usize::from(BULK_COUNT));
    assert!(
        timeout(Duration::from_millis(150), nas_tun.recv())
            .await
            .is_err(),
        "unexpected additional NAS TUN delivery",
    );
    assert!(
        timeout(Duration::from_millis(150), laptop_tun.recv())
            .await
            .is_err(),
        "unexpected additional laptop TUN delivery",
    );

    let (laptop, nas) = tokio::join!(laptop.shutdown(), nas.shutdown());
    laptop.unwrap();
    nas.unwrap();
}

async fn send_during_failure(
    tun: &mut ChannelPacketPort,
    pid: u32,
    primary: &Relay,
    backup: &Relay,
) {
    let stream_frames_before_kill = usize::from(KILL_AT) * 2;
    let expected_primary = primary.data_count() + stream_frames_before_kill;
    let expected_backup = backup.data_count() + stream_frames_before_kill;
    let started = Instant::now();
    for index in 0..STREAM_LENGTH {
        if index == KILL_AT {
            timeout(Duration::from_secs(2), async {
                while primary.data_count() < expected_primary
                    || backup.data_count() < expected_backup
                {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("expected both paths to carry each ICMP and TCP frame before failure");
            let kill = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status()
                .await
                .expect("send SIGKILL to the supervised laptop Tailscale child");
            assert!(kill.success(), "could not kill laptop braid-ts PID {pid}");

            let syn = tcp(SYN_ID, 0x02, &[2, 4, 5, 180], &[]);
            assert_eq!(tcp_checksum(&syn), 0);
            tun.send(syn).await.unwrap();
        }
        for packet in stream_packets(index) {
            tun.send(packet).await.unwrap();
        }
        sleep_until(started + Duration::from_millis(u64::from(index + 1) * 10)).await;
    }
}

async fn verify_stream(tun: &mut ChannelPacketPort) {
    let mut expected: BTreeMap<_, _> = (0..STREAM_LENGTH)
        .flat_map(stream_packets)
        .map(|packet| (packet_id(&packet), packet))
        .collect();
    let expected_syn = tcp(SYN_ID, 0x02, &[2, 4, 4, 136], &[]);
    let mut got_syn = false;
    timeout(DEADLINE, async {
        while !expected.is_empty() || !got_syn {
            let packet = tun.recv().await.expect("NAS TUN closed");
            assert_eq!(&packet[12..16], &LAPTOP.octets());
            let id = packet_id(&packet);
            if id == SYN_ID {
                assert!(!got_syn, "duplicate SYN delivery");
                assert_eq!(u16::from_be_bytes([packet[42], packet[43]]), 1160);
                assert_eq!(tcp_checksum(&packet), 0);
                assert_eq!(packet, expected_syn);
                got_syn = true;
            } else {
                assert_eq!(
                    expected.remove(&id).as_deref(),
                    Some(packet.as_slice()),
                    "unexpected, duplicated, or modified IPv4 packet {id}",
                );
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        let lost_icmp = expected.keys().filter(|&&id| id < 200).count();
        panic!(
            "lost {lost_icmp} ICMP packets and {} small TCP packets, received SYN: {got_syn}, missing IDs: {:?}",
            expected.len() - lost_icmp,
            expected.keys().collect::<Vec<_>>(),
        );
    });
}

fn stream_packets(index: u16) -> [Vec<u8>; 2] {
    [
        icmp(LAPTOP, NAS, 100 + index, 8),
        tcp(200 + index, 0x18, &[], &[index as u8, b'x']),
    ]
}

async fn receive(tun: &mut ChannelPacketPort, description: &str) -> Vec<u8> {
    timeout(DEADLINE, tun.recv())
        .await
        .unwrap_or_else(|_| panic!("{description} timed out"))
        .expect("TUN closed")
}

fn config(
    node: &str,
    ip: Ipv4Addr,
    peer: &str,
    peer_ip: Ipv4Addr,
    peer_identity: &Identity,
    [ts, nb]: [SocketAddr; 2],
) -> BraidConfig {
    // Ignore relative RTT changes so the test exercises a failure-driven switch.
    BraidConfig::from_yaml(&format!(
        r#"
node: {node}
overlay:
  cidr: 10.173.0.0/16
  ip: {ip}
  mtu: {MTU}
drivers:
  direct:
    enabled: false
  tailscale:
    enabled: true
  netbird:
    enabled: true
routing:
  hysteresis: 1.0
peers:
  {peer}:
    ip: {peer_ip}
    pubkey: "{}"
    underlay:
      tailscale: "{ts}"
      netbird: "{nb}"
"#,
        peer_identity.public_key_string(),
    ))
    .unwrap()
}

fn engine_options(root: &Path, node: &str) -> EngineOptions {
    let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    EngineOptions {
        sidecars: DRIVERS
            .into_iter()
            .map(|driver| (driver, mock_sidecar_options(driver, root, node, bind_addr)))
            .collect(),
        config_path: None,
        ..EngineOptions::default()
    }
}

async fn wait_for_sidecars(engine: &BraidEngine) -> [SidecarSnapshot; 2] {
    let handle = engine.handle();
    let mut last = Vec::new();
    timeout(DEADLINE, async {
        loop {
            last = handle.components().await.unwrap();
            let running = |driver| {
                last.iter()
                    .find(|component| component.driver == driver)
                    .and_then(|component| component.sidecar.as_ref())
                    .filter(|sidecar| sidecar.pid.is_some() && sidecar.start.is_some())
                    .cloned()
            };
            if let (Some(ts), Some(nb)) = (running(DRIVERS[0]), running(DRIVERS[1])) {
                return [ts, nb];
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Go sidecars failed to start: {last:?}"))
}

async fn wait_for_peer(
    engine: &BraidEngine,
    name: &str,
    primary: &str,
    dup_max_rtt_diff_ms: Option<f64>,
) -> PeerStatus {
    let handle = engine.handle();
    let mut last = None;
    timeout(DEADLINE, async {
        loop {
            let peer = handle.status().await.unwrap().peers.remove(name).unwrap();
            let primary_link = peer
                .links
                .iter()
                .find(|link| link.primary && link.id == primary);
            let ready = primary_link.is_some_and(|link| {
                dup_max_rtt_diff_ms.is_none_or(|max_diff| {
                    peer.links.iter().any(|backup| {
                        backup.backup
                            && backup.loss_rate < 0.2
                            && backup.rtt_ms.zip(link.rtt_ms).is_some_and(
                                |(backup_rtt, primary_rtt)| backup_rtt - primary_rtt < max_diff,
                            )
                    })
                })
            });
            if ready && peer.session_ids.is_some() {
                return peer;
            }
            last = Some(peer);
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} did not select {primary}: {last:?}"))
}

/// Exposes a stable UDP address to each engine and forwards between the two
/// mock Go underlays. Only the original children belong to the tested link.
struct Relay {
    task: JoinHandle<()>,
    enabled: Arc<AtomicBool>,
    laptop_data: Arc<AtomicUsize>,
}

impl Relay {
    fn start(socket: UdpSocket, [laptop, nas]: [&SidecarSnapshot; 2], enabled: bool) -> Self {
        let address = |sidecar: &SidecarSnapshot| {
            let start = sidecar.start.as_ref().unwrap();
            SocketAddr::new(start.self_underlay_ip, start.listen_port)
        };
        let laptop = address(laptop);
        let nas = address(nas);
        let enabled = Arc::new(AtomicBool::new(enabled));
        let forward = Arc::clone(&enabled);
        let laptop_data = Arc::new(AtomicUsize::new(0));
        let data = Arc::clone(&laptop_data);
        let task = tokio::spawn(async move {
            let mut buffer = [0; 2048];
            loop {
                let (size, sender) = socket.recv_from(&mut buffer).await.unwrap();
                if !forward.load(Ordering::Relaxed) {
                    continue;
                }
                let destination = if sender == laptop {
                    if buffer[..size].first() == Some(&(FrameType::Data as u8)) {
                        data.fetch_add(1, Ordering::Relaxed);
                    }
                    nas
                } else if sender == nas {
                    laptop
                } else {
                    continue;
                };
                socket.send_to(&buffer[..size], destination).await.unwrap();
            }
        });
        Self {
            task,
            enabled,
            laptop_data,
        }
    }

    fn enable(&self) {
        self.enabled.store(true, Ordering::Relaxed);
    }

    fn data_count(&self) -> usize {
        self.laptop_data.load(Ordering::Relaxed)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}
