use braid_core::admin::{self, AdminServer};
use braid_core::config::BraidConfig;
use braid_core::engine::{BraidEngine, EngineOptions, EngineStatus, PeerStatus};
use braid_core::identity::Identity;
use braid_core::link_router::LinkState;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use braid_proto::wire::FrameType;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout, Instant};

const LAPTOP: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 20);
const NAS: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 10);
const MTU: u16 = 1200;

#[derive(Default)]
struct LinkCounters {
    blackholed: AtomicBool,
    laptop_inits: AtomicUsize,
    nas_inits: AtomicUsize,
    forwarded_data: AtomicUsize,
    dropped_data: AtomicUsize,
}

struct FaultRelay {
    counters: Arc<LinkCounters>,
    task: JoinHandle<()>,
}

impl FaultRelay {
    fn start(socket: UdpSocket, laptop: SocketAddr, nas: SocketAddr, delay: Duration) -> Self {
        let socket = Arc::new(socket);
        let counters = Arc::new(LinkCounters::default());
        let stats = counters.clone();
        let task = tokio::spawn(async move {
            let mut buffer = [0; 2048];
            let mut forwarding = JoinSet::new();
            loop {
                let (len, sender) = tokio::select! {
                    _ = forwarding.join_next(), if !forwarding.is_empty() => continue,
                    result = socket.recv_from(&mut buffer) => result.unwrap(),
                };
                let (target, inits) = if sender == laptop {
                    (nas, &stats.laptop_inits)
                } else if sender == nas {
                    (laptop, &stats.nas_inits)
                } else {
                    continue;
                };
                let bytes = &buffer[..len];
                let data = bytes.first() == Some(&(FrameType::Data as u8));
                if bytes.first() == Some(&(FrameType::HandshakeInit as u8)) {
                    inits.fetch_add(1, Ordering::Relaxed);
                    // Drop the first attempt until both endpoints have initiated.
                    if stats.laptop_inits.load(Ordering::Relaxed) == 0
                        || stats.nas_inits.load(Ordering::Relaxed) == 0
                    {
                        continue;
                    }
                }
                if stats.blackholed.load(Ordering::SeqCst) {
                    if data {
                        stats.dropped_data.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                }
                let socket = socket.clone();
                let stats = stats.clone();
                let bytes = bytes.to_vec();
                forwarding.spawn(async move {
                    sleep(delay).await;
                    if !stats.blackholed.load(Ordering::SeqCst) {
                        socket.send_to(&bytes, target).await.unwrap();
                        if data {
                            stats.forwarded_data.fetch_add(1, Ordering::Relaxed);
                        }
                    } else if data {
                        stats.dropped_data.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        Self { counters, task }
    }

    fn blackhole(&self) {
        self.counters.blackholed.store(true, Ordering::SeqCst);
    }
}

impl Drop for FaultRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_engines_preserve_source_and_duplicate_through_a_total_link_failure() {
    let (relay_1, relay_2) = tokio::join!(
        UdpSocket::bind("127.0.0.1:0"),
        UdpSocket::bind("127.0.0.1:0")
    );
    let relay_1 = relay_1.unwrap();
    let relay_2 = relay_2.unwrap();
    let endpoints = [relay_1.local_addr().unwrap(), relay_2.local_addr().unwrap()];
    let primary = format!("direct/{}", endpoints[0]);
    let backup = format!("direct/{}", endpoints[1]);

    let laptop_identity = Identity::generate();
    let nas_identity = Identity::generate();
    let laptop_config = config("laptop", LAPTOP, "nas", NAS, &nas_identity, endpoints);
    let nas_config = config("nas", NAS, "laptop", LAPTOP, &laptop_identity, endpoints);
    let (laptop_device, mut laptop_tun) = ChannelPacketDevice::new(MTU, 256);
    let (nas_device, mut nas_tun) = ChannelPacketDevice::new(MTU, 256);
    let (laptop, nas) = tokio::join!(
        BraidEngine::start(
            laptop_config,
            laptop_identity,
            Arc::new(laptop_device),
            EngineOptions::default()
        ),
        BraidEngine::start(
            nas_config,
            nas_identity,
            Arc::new(nas_device),
            EngineOptions::default()
        ),
    );
    let laptop = laptop.unwrap();
    let nas = nas.unwrap();
    let laptop_addr = laptop.direct_addr().unwrap();
    let nas_addr = nas.direct_addr().unwrap();
    let relay_1 = FaultRelay::start(relay_1, laptop_addr, nas_addr, Duration::from_millis(2));
    let relay_2 = FaultRelay::start(relay_2, laptop_addr, nas_addr, Duration::from_millis(25));

    let (laptop_peer, nas_peer) = tokio::join!(
        wait_for_route(&laptop, "nas", &primary, true),
        wait_for_route(&nas, "laptop", &primary, true),
    );
    let session = laptop_peer.session_ids.expect("laptop session");
    assert_eq!(nas_peer.session_ids, Some((session.1, session.0)));
    assert!(relay_1.counters.laptop_inits.load(Ordering::Relaxed) > 0);
    assert!(relay_1.counters.nas_inits.load(Ordering::Relaxed) > 0);

    let temp = tempfile::tempdir().unwrap();
    let socket = temp.path().join("admin.sock");
    let admin = AdminServer::start(&socket, laptop.handle()).await.unwrap();
    let status: EngineStatus = admin::call(&socket, "status", json!({})).await.unwrap();
    assert_eq!(status.overlay_ip, LAPTOP);
    let ping: Value = admin::call(&socket, "ping", json!({"peer": "nas", "count": 1}))
        .await
        .unwrap();
    assert!(ping["rounds"][0]["links"][&primary].is_number());
    assert!(ping["rounds"][0]["links"][&backup].is_number());
    assert!(ping["rounds"][0]["fused_ms"].is_number());

    let echo = icmp(LAPTOP, NAS, 1, 8);
    laptop_tun.send(echo.clone()).await.unwrap();
    assert_eq!(receive(&mut nas_tun, "ICMP echo request").await, echo);
    let reply = icmp(NAS, LAPTOP, 1, 0);
    nas_tun.send(reply.clone()).await.unwrap();
    assert_eq!(receive(&mut laptop_tun, "ICMP echo reply").await, reply);

    let syn = tcp(2, 0x02, &[2, 4, 5, 180], &[]);
    assert_eq!(tcp_checksum(&syn), 0);
    laptop_tun.send(syn).await.unwrap();
    let delivered = receive(&mut nas_tun, "TCP SYN").await;
    assert_eq!(&delivered[12..16], &LAPTOP.octets());
    assert_eq!(
        u16::from_be_bytes(delivered[42..44].try_into().unwrap()),
        1160
    );
    assert_eq!(tcp_checksum(&delivered), 0);

    // Keep sending both classes across the instant the primary blackholes, and
    // continue through the router's failure-detection window.
    let mut expected = BTreeMap::new();
    let stream_started = Instant::now();
    for index in 0..85 {
        if index == 10 {
            relay_1.blackhole();
        }
        let packets = [
            icmp(LAPTOP, NAS, 100 + index, 8),
            tcp(200 + index, 0x18, &[], &[index as u8, b'x']),
        ];
        for packet in packets {
            expected.insert(packet_id(&packet), packet.clone());
            laptop_tun.send(packet).await.unwrap();
        }
        tokio::time::sleep_until(stream_started + Duration::from_millis(u64::from(index + 1) * 10))
            .await;
    }
    timeout(Duration::from_secs(3), async {
        while !expected.is_empty() {
            let packet = nas_tun.recv().await.expect("NAS device open");
            assert_eq!(&packet[12..16], &LAPTOP.octets());
            assert_eq!(
                expected.remove(&packet_id(&packet)).as_deref(),
                Some(packet.as_slice()),
                "unexpected, duplicated, or modified packet {}",
                packet_id(&packet),
            );
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} ICMP/interactive packets lost", expected.len()));
    assert!(
        timeout(Duration::from_millis(150), nas_tun.recv())
            .await
            .is_err(),
        "duplicate reached TUN"
    );
    assert!(relay_1.counters.dropped_data.load(Ordering::Relaxed) > 0);
    assert!(relay_2.counters.forwarded_data.load(Ordering::Relaxed) > 100);

    let peer = wait_for_route(&laptop, "nas", &backup, false).await;
    let failed = peer.links.iter().find(|link| link.id == primary).unwrap();
    assert!(matches!(failed.state, LinkState::Suspect | LinkState::Down));
    assert_eq!(peer.session_ids, Some(session));
    let events = laptop.handle().events(50).await.unwrap();
    assert!(
        events.iter().any(|event| {
            event.peer == "nas"
                && event.old_link.as_deref() == Some(&primary)
                && event.new_link.as_deref() == Some(&backup)
        }),
        "no failover event in {events:?}"
    );

    let before = relay_1.counters.dropped_data.load(Ordering::Relaxed);
    for id in 400..410 {
        let bulk = tcp(id, 0x18, &[], &[0x5a; 1000]);
        laptop_tun.send(bulk.clone()).await.unwrap();
        assert_eq!(receive(&mut nas_tun, "bulk TCP packet").await, bulk);
    }
    assert_eq!(
        relay_1.counters.dropped_data.load(Ordering::Relaxed),
        before
    );
    assert!(timeout(Duration::from_millis(150), nas_tun.recv())
        .await
        .is_err());

    drop(admin);
    assert!(!socket.exists());
    let (laptop, nas) = tokio::join!(laptop.shutdown(), nas.shutdown());
    laptop.unwrap();
    nas.unwrap();
}

fn config(
    node: &str,
    ip: Ipv4Addr,
    peer: &str,
    peer_ip: Ipv4Addr,
    identity: &Identity,
    [first, second]: [SocketAddr; 2],
) -> BraidConfig {
    BraidConfig::from_yaml(&format!(
        r#"
node: {node}
overlay:
  cidr: 10.173.0.0/16
  ip: {ip}
drivers:
  direct:
    enabled: true
    listen: "127.0.0.1:0"
peers:
  {peer}:
    ip: {peer_ip}
    pubkey: "{}"
    static_direct: ["{first}", "{second}"]
"#,
        identity.public_key_string(),
    ))
    .unwrap()
}

async fn wait_for_route(
    engine: &BraidEngine,
    name: &str,
    primary: &str,
    both_up: bool,
) -> PeerStatus {
    let handle = engine.handle();
    timeout(Duration::from_secs(8), async {
        loop {
            let mut status = handle.status().await.unwrap();
            let peer = status.peers.remove(name).expect("known peer");
            if peer
                .links
                .iter()
                .any(|link| link.primary && link.id == primary)
                && (!both_up
                    || (peer.links.len() == 2
                        && peer.links.iter().all(|link| {
                            matches!(link.state, LinkState::Up { .. }) && link.rtt_ms.is_some()
                        })))
            {
                return peer;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} did not select {primary}"))
}

async fn receive(port: &mut ChannelPacketPort, description: &str) -> Vec<u8> {
    timeout(Duration::from_secs(2), port.recv())
        .await
        .unwrap_or_else(|_| panic!("{description} timed out"))
        .expect("device closed")
}

fn packet_id(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[4], packet[5]])
}

fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, id: u16, protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![0; 20];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
    packet[4..6].copy_from_slice(&id.to_be_bytes());
    packet[6] = 0x40;
    packet[8] = 64;
    packet[9] = protocol;
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());
    let sum = checksum(&packet);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

fn icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, kind: u8) -> Vec<u8> {
    let mut echo = [
        kind, 0, 0, 0, 0xab, 0xcd, 0, 0, b'b', b'r', b'a', b'i', b'd',
    ];
    echo[6..8].copy_from_slice(&id.to_be_bytes());
    let sum = checksum(&echo);
    echo[2..4].copy_from_slice(&sum.to_be_bytes());
    ipv4(src, dst, id, 1, &echo)
}

fn tcp(id: u16, flags: u8, options: &[u8], data: &[u8]) -> Vec<u8> {
    let mut segment = vec![0; 20];
    segment[..4].copy_from_slice(&[0x12, 0x34, 0, 22]);
    segment[4..8].copy_from_slice(&u32::from(id).to_be_bytes());
    segment[12] = (((20 + options.len()) / 4) as u8) << 4;
    segment[13] = flags;
    segment[14..16].copy_from_slice(&4096_u16.to_be_bytes());
    segment.extend_from_slice(options);
    segment.extend_from_slice(data);
    let mut packet = ipv4(LAPTOP, NAS, id, 6, &segment);
    let sum = tcp_checksum(&packet);
    packet[36..38].copy_from_slice(&sum.to_be_bytes());
    packet
}

fn tcp_checksum(packet: &[u8]) -> u16 {
    let mut input = packet[12..20].to_vec();
    input.extend_from_slice(&[0, 6]);
    input.extend_from_slice(&((packet.len() - 20) as u16).to_be_bytes());
    input.extend_from_slice(&packet[20..]);
    checksum(&input)
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = bytes
        .chunks(2)
        .map(|word| {
            u32::from(u16::from_be_bytes([
                word[0],
                word.get(1).copied().unwrap_or(0),
            ]))
        })
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
