#![cfg(unix)]

#[path = "common/packets.rs"]
#[allow(dead_code)]
mod packets;

use braid_core::admin::{self, AdminServer};
use braid_core::config::{BraidConfig, DriverKind};
use braid_core::engine::{BraidEngine, ComponentStatus, EngineOptions, EngineStatus};
use braid_core::identity::Identity;
use braid_core::lazy::DriverLifecycle;
use braid_core::link_router::LinkState;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use braid_proto::ipc::{IpcDatagram, IPC_TOKEN_LEN};
use braid_proto::rpc::{
    encode_ndjson, DriverCapabilities, EventKind, EventNotification, Notification, PeersResult,
    Request, RequestMethod, Response, StartResult, StatusResult, StopResult,
};
use braid_proto::wire::{glare_is_local_initiator, FrameType};
use packets::{icmp, LAPTOP, MTU, NAS};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UdpSocket, UnixStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const CHILD_SOCKET: &str = "BRAID_LAZY_TEST_CONTROL_SOCKET";
const DEADLINE: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);
const NODES: [&str; 2] = ["laptop", "nas"];
const DRIVERS: [DriverKind; 4] = [
    DriverKind::Tailscale,
    DriverKind::Netbird,
    DriverKind::Easytier,
    DriverKind::Vnt,
];
const PREFERENCE: &str = "[tailscale, netbird, easytier, vnt]";
const TOP_TWO: [DriverKind; 2] = [DriverKind::Tailscale, DriverKind::Netbird];
const OFF: &str = "{}";
const PARALLEL: &str = "{mode: asymmetric, probe_strategy: parallel, \
    warmup: 1s, measure: 2s, sleep_grace: 1s, running_bonus_ms: 50}";
const STAGGERED: &str = "{mode: symmetric, idle_peer_k: 2, probe_strategy: staggered, \
    warmup: 1s, measure: 1s, sleep_grace: 2s, running_bonus_ms: 50, rendezvous_interval: 0}";
const SYMMETRIC_LEADER: &str = "{mode: symmetric, idle_peer_k: 2, probe_strategy: off, \
    warmup: 1s, measure: 2s, sleep_grace: 0, replace_after: 1s, panic_after: 1s, \
    panic_duration: 8s, rendezvous_interval: 0}";
const SYMMETRIC_FOLLOWER: &str = "{mode: symmetric, idle_peer_k: 2, probe_strategy: off, \
    warmup: 1s, measure: 2s, sleep_grace: 0, replace_after: 10s, panic_after: 1s, \
    panic_duration: 8s, rendezvous_interval: 0}";

#[tokio::test]
async fn off_keeps_all_enabled_processes_resident_and_applies_go_memory_diet() {
    let lab = Lab::new().await;
    let pair = lab
        .start(
            [
                "{go_mem_diet: true, sleep_grace: 0}",
                "{mode: off, go_gc: 42, go_mem_limit_mb: 48, sleep_grace: 0}",
            ],
            [PREFERENCE; 2],
            true,
        )
        .await;
    let all_running = pair
        .wait_for(
            "every enabled sidecar stays running in off mode",
            |sample| {
                (0..2).all(|node| {
                    DRIVERS
                        .iter()
                        .all(|&driver| sample.pid(node, driver).is_some())
                })
            },
        )
        .await;

    for (node, (gc, limit)) in [("25", "32MiB"), ("42", "48MiB")].into_iter().enumerate() {
        for driver in TOP_TWO {
            assert_eq!(
                lab.go_env(node, driver),
                json!({"GOGC": gc, "GOMEMLIMIT": limit})
            );
        }
        for driver in &DRIVERS[2..] {
            assert_eq!(
                lab.go_env(node, *driver),
                json!({
                    "GOGC": std::env::var("GOGC").ok(),
                    "GOMEMLIMIT": std::env::var("GOMEMLIMIT").ok(),
                })
            );
        }
    }

    sleep(Duration::from_millis(250)).await;
    let later = pair.sample().await;
    for node in 0..2 {
        for driver in DRIVERS {
            assert_eq!(later.pid(node, driver), all_running.pid(node, driver));
            assert!(!lab.state(node, driver).join("stopped").exists());
        }
    }
    pair.shutdown().await;
}

#[tokio::test]
async fn asymmetric_parallel_probe_returns_to_top_two_and_stops_surplus_children() {
    let lab = Lab::new().await;
    let mut pair = lab.start([PARALLEL, OFF], [PREFERENCE; 2], true).await;
    pair.wait_for("one resident sidecar for an idle peer", |sample| {
        let first = BTreeSet::from([DriverKind::Tailscale]);
        sample.up(0) == first && sample.resident(0) == first
    })
    .await;
    pair.deliver(1).await;
    pair.wait_for("first packet promotes the peer to Top-2", |sample| {
        sample.up(0) == BTreeSet::from(TOP_TWO) && sample.resident(0) == BTreeSet::from(TOP_TWO)
    })
    .await;

    let socket = lab.root.path().join("admin.sock");
    let _admin = AdminServer::start(&socket, pair.engines[0].handle())
        .await
        .unwrap();
    let accepted: Value = admin::call(&socket, "probe_all", json!({})).await.unwrap();
    assert_eq!(accepted, json!({"ok": true}));

    let probed = pair
        .wait_for("both parallel challengers running", |sample| {
            DRIVERS
                .iter()
                .all(|&driver| sample.pid(0, driver).is_some())
        })
        .await;
    pair.wait_for("surplus sidecars gracefully asleep", |sample| {
        sample.up(0) == BTreeSet::from(TOP_TWO)
            && DRIVERS[2..].iter().all(|&driver| {
                sample.component(0, driver).state == DriverLifecycle::Sleeping
                    && sample.sleeping(0, driver)
            })
    })
    .await;
    for driver in &DRIVERS[2..] {
        let stopped = fs::read_to_string(lab.state(0, *driver).join("stopped")).unwrap();
        let pid = probed.pid(0, *driver).unwrap();
        assert_eq!(stopped, pid.to_string());
        #[cfg(target_os = "linux")]
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }

    let _: Value = admin::call(&socket, "wake", json!({"driver": "vnt"}))
        .await
        .unwrap();
    pair.wait_for("manual wake starts a new child", |sample| {
        sample.pid(0, DriverKind::Vnt).is_some()
    })
    .await;
    let _: Value = admin::call(&socket, "sleep", json!({"driver": "vnt"}))
        .await
        .unwrap();
    pair.wait_for("manual sleep releases the wake hold", |sample| {
        sample.component(0, DriverKind::Vnt).state == DriverLifecycle::Sleeping
    })
    .await;
    pair.shutdown().await;
}

#[tokio::test]
async fn symmetric_agrees_on_lease_and_recovers_by_proactive_wake_then_panic() {
    let lab = Lab::new().await;
    let mut pair = lab
        .start(
            [SYMMETRIC_LEADER, SYMMETRIC_FOLLOWER],
            [PREFERENCE, "[netbird, vnt, tailscale, easytier]"],
            false,
        )
        .await;
    pair.wait_for(
        "canonical leader and follower agree on the same resident pair",
        |sample| {
            (0..2).all(|node| {
                sample.up(node) == BTreeSet::from(TOP_TWO)
                    && sample.resident(node) == BTreeSet::from(TOP_TWO)
            }) && sample
                .component(1, DriverKind::Tailscale)
                .pinned_by
                .iter()
                .any(|reason| reason.contains("lease"))
        },
    )
    .await;
    pair.deliver(2).await;

    let survivor = DriverKind::Netbird;
    let challenger = DriverKind::Easytier;
    let controls = lab.relays[&survivor].control_frames();
    // Only the canonical leader observes its process going offline immediately.
    // The follower is configured to delay local proactive replacement for 10 s.
    lab.offline(0, DriverKind::Tailscale);
    let replacement = pair
        .wait_for_within(
            Duration::from_secs(7),
            "proactive #3 path through Wake/WakeAck",
            |sample| (0..2).all(|node| sample.up(node).contains(&challenger)),
        )
        .await;
    assert!(lab.relays[&survivor].control_frames() > controls);
    for node in 0..2 {
        assert!(replacement.up(node).contains(&survivor));
        // No static EasyTier address and an empty peers RPC: the authenticated
        // wake acknowledgement is how the initiator discovers the new path.
        assert!(replacement.pid(node, challenger).is_some());
    }
    pair.deliver(3).await;

    let reserve = DriverKind::Vnt;
    assert!(!pair.sample().await.resident(0).contains(&reserve));
    lab.relays[&reserve].set_enabled(false);
    for node in 0..2 {
        for driver in [DriverKind::Tailscale, survivor, challenger] {
            lab.offline(node, driver);
        }
    }
    pair.wait_for(
        "both isolated peers independently enter the panic window",
        |sample| {
            (0..2).all(|node| {
                sample.up(node).is_empty()
                    && sample.panic(node)
                    && sample.pid(node, reserve).is_some()
            })
        },
    )
    .await;
    lab.relays[&reserve].set_enabled(true);
    pair.wait_for(
        "traffic route rebuilt over the last sleeping sidecar",
        |sample| {
            (0..2).all(|node| sample.up(node) == BTreeSet::from([reserve]) && !sample.panic(node))
        },
    )
    .await;
    pair.deliver(4).await;
    pair.shutdown().await;
}

#[tokio::test]
async fn mesh_metadata_and_lazy_wake_share_an_encrypted_peer_session() {
    let lab = Lab::new().await;
    let pair = lab
        .start(
            [SYMMETRIC_LEADER, SYMMETRIC_FOLLOWER],
            [PREFERENCE; 2],
            false,
        )
        .await;
    let selected = BTreeSet::from(TOP_TWO);
    let before = pair
        .wait_for("bilateral sessions with the incumbent pair", |sample| {
            (0..2).all(|node| {
                sample.status[node].peers[NODES[1 - node]]
                    .session_ids
                    .is_some()
                    && sample.up(node) == selected
                    && sample.resident(node) == selected
            }) && sample
                .component(1, DriverKind::Tailscale)
                .pinned_by
                .iter()
                .any(|reason| reason == "lease:laptop")
        })
        .await;

    let challenger = DriverKind::Easytier;
    let note = "Mesh metadata during a Lazy wake";
    let tag = "coexistence";
    let leader = pair.engines[0].handle();
    let (metadata, wake) = tokio::join!(
        leader.update_node_meta(NODES[0].into(), Some(note.into()), vec![tag.into()]),
        leader.wake_driver(challenger),
    );
    metadata.unwrap();
    wake.unwrap();

    let after = pair
        .wait_for(
            "the follower applies mesh metadata and a remote wake",
            |sample| {
                let peer = &sample.status[1].peers[NODES[0]];
                peer.note.as_deref() == Some(note)
                    && peer.tags == [tag]
                    && sample.up(1).contains(&challenger)
                    && sample
                        .component(1, challenger)
                        .pinned_by
                        .iter()
                        .any(|reason| reason == "wake:laptop")
            },
        )
        .await;
    for (node, peer) in NODES.iter().rev().enumerate() {
        assert_eq!(
            after.status[node].peers[*peer].session_ids,
            before.status[node].peers[*peer].session_ids,
        );
    }
    pair.shutdown().await;
}

#[tokio::test]
async fn staggered_probe_coordinates_each_challenger_within_k_plus_one() {
    let lab = Lab::new().await;
    let mut pair = lab.start([STAGGERED; 2], [PREFERENCE; 2], true).await;
    pair.wait_for("incumbent pair on both nodes", |sample| {
        (0..2).all(|node| sample.up(node) == BTreeSet::from(TOP_TWO))
    })
    .await;
    pair.deliver(5).await;
    pair.engines[0].handle().trigger_probe_all().await.unwrap();

    let completed = pair
        .wait_for(
            "both staggered challengers complete on both nodes",
            |sample| {
                for (node, name) in NODES.iter().enumerate() {
                    assert!(
                        sample.resident(node).len() <= 3,
                        "more than K+1 resident sidecars on {name}: {sample:?}",
                    );
                }
                (0..2).all(|node| {
                    sample.resident(node) == BTreeSet::from(TOP_TWO)
                        && DRIVERS[2..]
                            .iter()
                            .all(|&driver| lab.state(node, driver).join("stopped").is_file())
                })
            },
        )
        .await;
    for node in 0..2 {
        assert_eq!(completed.up(node), BTreeSet::from(TOP_TWO));
        assert_eq!(lab.peak_children(node), 3);
    }
    pair.shutdown().await;
}

#[derive(Debug)]
struct Sample {
    status: [EngineStatus; 2],
    components: [Vec<ComponentStatus>; 2],
}

impl Sample {
    fn up(&self, node: usize) -> BTreeSet<DriverKind> {
        let peer = &self.status[node].peers[NODES[1 - node]];
        DRIVERS
            .into_iter()
            .filter(|driver| {
                peer.links.iter().any(|link| {
                    is_driver(&link.id, *driver) && matches!(link.state, LinkState::Up { .. })
                })
            })
            .collect()
    }

    fn sleeping(&self, node: usize, driver: DriverKind) -> bool {
        self.status[node].peers[NODES[1 - node]]
            .links
            .iter()
            .any(|link| is_driver(&link.id, driver) && link.state == LinkState::Sleeping)
    }

    fn panic(&self, node: usize) -> bool {
        self.status[node]
            .lazy
            .as_ref()
            .is_some_and(|lazy| lazy.panic_peers.iter().any(|peer| peer == NODES[1 - node]))
    }

    fn resident(&self, node: usize) -> BTreeSet<DriverKind> {
        self.components[node]
            .iter()
            .filter(|component| {
                matches!(
                    component.state,
                    DriverLifecycle::Starting
                        | DriverLifecycle::Running
                        | DriverLifecycle::Stopping
                ) && component.driver != DriverKind::Direct
            })
            .map(|component| component.driver)
            .collect()
    }

    fn component(&self, node: usize, driver: DriverKind) -> &ComponentStatus {
        self.components[node]
            .iter()
            .find(|component| component.driver == driver)
            .unwrap()
    }

    fn pid(&self, node: usize, driver: DriverKind) -> Option<u32> {
        let component = self.component(node, driver);
        component
            .sidecar
            .as_ref()
            .filter(|_| component.state == DriverLifecycle::Running)?
            .pid
    }
}

fn is_driver(id: &str, driver: DriverKind) -> bool {
    id.split_once('/')
        .is_some_and(|(kind, _)| kind == driver.as_str())
}

struct Pair {
    engines: [BraidEngine; 2],
    ports: [ChannelPacketPort; 2],
}

impl Pair {
    async fn sample(&self) -> Sample {
        let [laptop, nas] = self.engines.each_ref().map(BraidEngine::handle);
        let (a, b, c, d) = tokio::join!(
            laptop.status(),
            nas.status(),
            laptop.components(),
            nas.components()
        );
        Sample {
            status: [a.unwrap(), b.unwrap()],
            components: [c.unwrap(), d.unwrap()],
        }
    }

    async fn wait_for(&self, description: &str, condition: impl Fn(&Sample) -> bool) -> Sample {
        self.wait_for_within(DEADLINE, description, condition).await
    }

    async fn wait_for_within(
        &self,
        budget: Duration,
        description: &str,
        condition: impl Fn(&Sample) -> bool,
    ) -> Sample {
        let mut last = None;
        timeout(budget, async {
            loop {
                let sample = self.sample().await;
                if condition(&sample) {
                    return sample;
                }
                last = Some(sample);
                sleep(POLL).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {description}: {last:#?}"))
    }

    async fn deliver(&mut self, id: u16) {
        let packet = icmp(LAPTOP, NAS, id, 8);
        self.ports[0].send(packet.clone()).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), self.ports[1].recv())
                .await
                .unwrap(),
            Some(packet)
        );
    }

    async fn shutdown(self) {
        let [laptop, nas] = self.engines;
        let (laptop, nas) = tokio::join!(laptop.shutdown(), nas.shutdown());
        laptop.unwrap();
        nas.unwrap();
    }
}

struct Lab {
    root: TempDir,
    relays: BTreeMap<DriverKind, Relay>,
    identities: [Identity; 2],
}

impl Lab {
    async fn new() -> Self {
        // Keep socket paths short and mock state inside the worktree.
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        fs::create_dir_all(&scratch).unwrap();
        let root = tempfile::Builder::new()
            .prefix(".lc-")
            .tempdir_in(scratch.canonicalize().unwrap())
            .unwrap();
        let wrapper = root.path().join("mock");
        let harness = std::env::current_exe().unwrap();
        let harness = harness.to_str().unwrap().replace('\'', "'\\''");
        fs::write(
            &wrapper,
            format!("#!/bin/sh\n[ \"$1\" = --control-sock ] || exit 2\n{CHILD_SOCKET}=\"$2\" exec '{harness}' --exact mock_sidecar_process\n"),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();

        let mut identities = [Identity::generate(), Identity::generate()];
        if !glare_is_local_initiator(
            &identities[0].public_key().to_bytes(),
            &identities[1].public_key().to_bytes(),
        ) {
            identities.swap(0, 1);
        }
        let mut lab = Self {
            root,
            relays: BTreeMap::new(),
            identities,
        };
        for driver in DRIVERS {
            let endpoint_files = [0, 1].map(|node| lab.state(node, driver).join("addr"));
            lab.relays
                .insert(driver, Relay::start(endpoint_files).await);
        }
        lab
    }

    fn node_dir(&self, node: usize) -> PathBuf {
        self.root.path().join(if node == 0 { "a" } else { "b" })
    }

    fn state(&self, node: usize, driver: DriverKind) -> PathBuf {
        self.node_dir(node).join("state").join(driver.as_str())
    }

    fn go_env(&self, node: usize, driver: DriverKind) -> Value {
        serde_json::from_slice(&fs::read(self.state(node, driver).join("go-env.json")).unwrap())
            .unwrap()
    }

    fn offline(&self, node: usize, driver: DriverKind) {
        let path = self.state(node, driver);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("offline"), []).unwrap();
    }

    fn peak_children(&self, node: usize) -> usize {
        let journal = fs::read_to_string(self.node_dir(node).join("children")).unwrap();
        let mut live = BTreeSet::new();
        let mut peak = 0;
        for event in journal.lines() {
            let (action, pid) = event.split_once(' ').unwrap();
            match action {
                "start" => assert!(live.insert(pid)),
                "stop" => assert!(live.remove(pid)),
                action => panic!("unexpected child event {action}"),
            }
            peak = peak.max(live.len());
        }
        peak
    }

    async fn start(&self, lazy: [&str; 2], prefer: [&str; 2], static_easytier: bool) -> Pair {
        let (laptop, nas) = tokio::join!(
            self.start_node(0, lazy[0], prefer[0], static_easytier),
            self.start_node(1, lazy[1], prefer[1], static_easytier),
        );
        let (laptop, laptop_port) = laptop;
        let (nas, nas_port) = nas;
        Pair {
            engines: [laptop, nas],
            ports: [laptop_port, nas_port],
        }
    }

    async fn start_node(
        &self,
        node: usize,
        lazy: &str,
        prefer: &str,
        static_easytier: bool,
    ) -> (BraidEngine, ChannelPacketPort) {
        let name = NODES[node];
        let peer = NODES[1 - node];
        let ips = [LAPTOP, NAS];
        let ip = ips[node];
        let peer_ip = ips[1 - node];
        let pubkey = self.identities[1 - node].public_key_string();
        let base = self.node_dir(node);
        fs::create_dir_all(base.join("bin")).unwrap();
        let mut drivers = String::new();
        let mut underlay = String::new();
        for driver in DRIVERS {
            std::os::unix::fs::symlink("../../mock", base.join("bin").join(driver.binary_name()))
                .unwrap();
            drivers.push_str(&format!(
                "  {driver}:\n    enabled: true\n    driver_config: {{mock_loopback: true, driver: {driver}}}\n"
            ));
            if static_easytier || driver != DriverKind::Easytier {
                underlay.push_str(&format!(
                    "      {driver}: \"{}\"\n",
                    self.relays[&driver].addr
                ));
            }
        }
        let config = BraidConfig::from_yaml(&format!(
            "node: {name}\noverlay: {{cidr: 10.173.0.0/16, ip: {ip}, mtu: {MTU}}}\n\
             lazy: {lazy}\ndrivers:\n  direct: {{enabled: false}}\n{drivers}\
             routing:\n  prefer:\n    {peer}: {prefer}\n\
             peers:\n  {peer}:\n    ip: {peer_ip}\n    pubkey: \"{pubkey}\"\n    underlay:\n{underlay}"
        ))
        .unwrap();
        let options = EngineOptions::from_config(&config, &base).unwrap();
        let (device, port) = ChannelPacketDevice::new(MTU, 32);
        let engine = BraidEngine::start(
            config,
            self.identities[node].clone(),
            Arc::new(device),
            options,
        )
        .await
        .unwrap();
        (engine, port)
    }
}

struct Relay {
    addr: SocketAddr,
    enabled: Arc<AtomicBool>,
    control: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Relay {
    async fn start(endpoint_files: [PathBuf; 2]) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let enabled = Arc::new(AtomicBool::new(true));
        let control = Arc::new(AtomicUsize::new(0));
        let (forwarding, counter) = (enabled.clone(), control.clone());
        let task = tokio::spawn(async move {
            let mut buffer = [0; 2048];
            loop {
                let (len, sender) = socket.recv_from(&mut buffer).await.unwrap();
                if !forwarding.load(Ordering::Relaxed) {
                    continue;
                }
                let endpoints = endpoint_files.each_ref().map(|path| {
                    fs::read_to_string(path)
                        .ok()
                        .and_then(|addr| addr.parse::<SocketAddr>().ok())
                });
                let Some(index) = endpoints
                    .iter()
                    .position(|address| *address == Some(sender))
                else {
                    continue;
                };
                if let Some(target) = endpoints[1 - index] {
                    if buffer[..len].first() == Some(&(FrameType::Control as u8)) {
                        counter.fetch_add(1, Ordering::Relaxed);
                    }
                    socket.send_to(&buffer[..len], target).await.unwrap();
                }
            }
        });
        Self {
            addr,
            enabled,
            control,
            task,
        }
    }

    fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    fn control_frames(&self) -> usize {
        self.control.load(Ordering::Relaxed)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// The supervisor launches the test executable again via the generated wrapper.
// A separate process implements the same control RPC and authenticated IPC as a sidecar.
#[tokio::test]
async fn mock_sidecar_process() {
    let Some(path) = std::env::var_os(CHILD_SOCKET) else {
        return;
    };
    let (reader, mut writer) = UnixStream::connect(path).await.unwrap().into_split();
    let mut requests = BufReader::new(reader).lines();
    let request: Request =
        serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
    let RequestMethod::Start(params) = request.method else {
        panic!("expected start request");
    };
    assert_eq!(params.driver_config["mock_loopback"], true);
    let driver = params.driver_config["driver"].as_str().unwrap();
    let token: [u8; IPC_TOKEN_LEN] = hex::decode(&params.ipc_token_hex)
        .unwrap()
        .try_into()
        .unwrap();
    let state = PathBuf::from(&params.state_dir);
    let pid = std::process::id();
    let underlay = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let data = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let underlay_addr = underlay.local_addr().unwrap();
    let data_addr = data.local_addr().unwrap();
    let temporary_address = state.join("addr.tmp");
    fs::write(&temporary_address, underlay_addr.to_string()).unwrap();
    fs::rename(&temporary_address, state.join("addr")).unwrap();
    fs::write(
        state.join("go-env.json"),
        json!({
            "GOGC": std::env::var("GOGC").ok(),
            "GOMEMLIMIT": std::env::var("GOMEMLIMIT").ok(),
        })
        .to_string(),
    )
    .unwrap();
    let mut journal = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(state.join("../../children"))
        .unwrap();
    journal
        .write_all(format!("start {pid}\n").as_bytes())
        .unwrap();
    write_message(
        &mut writer,
        &Response::success(
            request.id,
            StartResult {
                driver: driver.into(),
                version: "mock".into(),
                sidecar_data_addr: data_addr,
                self_underlay_ip: underlay_addr.ip(),
                listen_port: underlay_addr.port(),
                capabilities: DriverCapabilities {
                    udp: true,
                    tcp_fallback: false,
                    userspace_no_tun: true,
                },
            },
        ),
    )
    .await;

    let mut online = !state.join("offline").is_file();
    report_online(&mut writer, online).await;
    let mut changes = tokio::time::interval(POLL);
    let (mut outbound, mut inbound) = ([0; 2048], [0; 2048]);
    loop {
        tokio::select! {
            line = requests.next_line() => {
                let Some(line) = line.unwrap() else { break; };
                let request: Request = serde_json::from_str(&line).unwrap();
                match request.method {
                    RequestMethod::Status(_) => {
                        let status = StatusResult {
                            online,
                            self_underlay_ip: underlay_addr.ip(),
                            sidecar_data_addr: data_addr,
                            version: "mock".into(),
                            detail: "loopback".into(),
                            key_expiry: None,
                        };
                        write_message(&mut writer, &Response::success(request.id, status)).await;
                    }
                    RequestMethod::Peers(_) => {
                        let peers = PeersResult { peers: vec![] };
                        write_message(&mut writer, &Response::success(request.id, peers)).await;
                    }
                    RequestMethod::Stop(_) => {
                        fs::write(state.join("stopped"), pid.to_string()).unwrap();
                        journal.write_all(format!("stop {pid}\n").as_bytes()).unwrap();
                        write_message(&mut writer, &Response::success(request.id, StopResult {ok: true})).await;
                        return;
                    }
                    RequestMethod::Start(_) => panic!("duplicate start"),
                }
            }
            _ = changes.tick() => {
                let new_online = !state.join("offline").is_file();
                if new_online != online {
                    online = new_online;
                    report_online(&mut writer, online).await;
                }
            }
            message = data.recv_from(&mut outbound) => {
                let (len, sender) = message.unwrap();
                if online && sender == params.core_data_addr {
                    let frame = IpcDatagram::decode_with_token(&outbound[..len], &token).unwrap();
                    underlay.send_to(&frame.payload, frame.peer_addr).await.unwrap();
                }
            }
            message = underlay.recv_from(&mut inbound) => {
                let (len, peer_addr) = message.unwrap();
                if online {
                    let frame = IpcDatagram { token, flags: 0, peer_addr, payload: inbound[..len].to_vec() };
                    data.send_to(&frame.encode().unwrap(), params.core_data_addr).await.unwrap();
                }
            }
        }
    }
}

async fn report_online(writer: &mut (impl AsyncWrite + Unpin), online: bool) {
    let kind = if online {
        EventKind::Online
    } else {
        EventKind::Offline
    };
    write_message(
        writer,
        &Notification::event(EventNotification {
            kind,
            message: "mock link state".into(),
            peers: vec![],
        }),
    )
    .await;
}

async fn write_message(writer: &mut (impl AsyncWrite + Unpin), value: &impl serde::Serialize) {
    writer
        .write_all(&encode_ndjson(value).unwrap())
        .await
        .unwrap();
}
