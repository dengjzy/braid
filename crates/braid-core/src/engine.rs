//! Coordinates packet I/O, authenticated peer sessions, and per-link routing.

use crate::config::{
    valid_node_name, BraidConfig, DriverKind, ExitMode, ExitNodeConfig, LazyMode, PeerConfig,
    DEFAULT_EXIT_PROXY_PORT,
};
use crate::crypto::{unix_time_ms, PeerCrypto};
use crate::exit_node::ExitRouteManager;
use crate::exit_proxy::{ExitProxyServer, LocalExitForwarder};
use crate::identity::{format_public_key, Identity};
use crate::lazy::{
    wake_window, DriverInput, DriverLifecycle, LazyController, LazySnapshot, PeerInput,
};
use crate::link_router::{LinkAction, LinkRouter, LinkState, LinkStatus, RouterEvent};
use crate::sync::{
    is_meta_newer, normalize_meta, ControlMessage, SignedExitCap, SignedMeta, SignedPeer,
    MAX_SYNCED_PEERS,
};
use crate::transport::{DirectTransport, SidecarOptions, SidecarSnapshot, SidecarSupervisor};
use crate::tun::{clamp_packet_mss, PacketDevice};
use anyhow::{ensure, Context, Result};
use braid_proto::control::{ControlMessage as LazyControlMessage, CONTROL_VERSION};
use braid_proto::ipc::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK};
use braid_proto::packet::{classify_ipv4_packet, PacketClass};
use braid_proto::rpc::{EventKind, NotificationMethod, PathKind, PeerEndpoint};
use braid_proto::wire::{
    glare_is_local_initiator, EncryptedHeader, FrameType, HandshakeInit, HandshakeResp,
    ProbePayload, ENCRYPTED_HEADER_LEN,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// A peer that roams (or whose kernel picks a different source address) may appear on
/// addresses we never configured; keep the list bounded.
const MAX_PATHS_PER_PEER: usize = 16;

const TICK: Duration = Duration::from_millis(25);
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const EXIT_CHECK_INTERVAL: Duration = Duration::from_secs(3);
const SYNC_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const ADMIN_PROBE_BIT: u64 = 1 << 63;
const QUEUE_CAPACITY: usize = 256;

#[derive(Default)]
pub struct EngineOptions {
    /// OS interface managed by the packet device, absent for in-memory devices.
    pub tun_name: Option<String>,
    /// Identifies a local sidecar from the configured driver name.
    pub sidecars: BTreeMap<DriverKind, SidecarOptions>,
    /// Optional path to `braid.yaml` so synced notes/tags and peers persist automatically.
    pub config_path: Option<PathBuf>,
}

impl EngineOptions {
    /// Resolve sidecar executables, credentials, and state relative to the configuration.
    pub fn from_config(config: &BraidConfig, base: &FsPath) -> Result<Self> {
        let mut options = Self::default();
        for (driver, sidecar) in config.drivers.sidecars() {
            let binary = sidecar.binary.as_ref().map_or_else(
                || base.join("bin").join(driver.binary_name()),
                |path| base.join(path),
            );
            options.sidecars.insert(
                driver,
                SidecarOptions {
                    binary,
                    sha256: sidecar.sha256.clone(),
                    socket_dir: base.join("sock"),
                    node_name: config.node.clone(),
                    state_dir: base.join("state").join(driver.as_str()),
                    listen_port: sidecar.listen_port,
                    driver_config: config.drivers.driver_options(driver, base)?,
                    env: config.lazy.sidecar_env(driver),
                },
            );
        }
        Ok(options)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EngineStatus {
    pub node: String,
    pub overlay_ip: Ipv4Addr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub meta_updated_ms: u64,
    #[serde(default)]
    pub exit_node: ExitNodeStatus,
    pub peers: BTreeMap<String, PeerStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lazy: Option<LazySnapshot>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExitNodeStatus {
    #[serde(flatten)]
    pub config: ExitNodeConfig,
    pub os_route_active: bool,
    pub os_route_error: Option<String>,
    pub proxy_active: bool,
    /// Actual local forwarder socket, including any automatically selected port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_proxy_bound: Option<SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerStatus {
    pub ip: Ipv4Addr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub meta_updated_ms: u64,
    #[serde(default)]
    pub can_exit: bool,
    #[serde(default = "default_exit_proxy_port")]
    pub exit_proxy_port: u16,
    #[serde(default)]
    pub exit_cap_updated_ms: u64,
    /// The receiver session IDs for this node and the remote node, respectively.
    pub session_ids: Option<(u32, u32)>,
    pub links: Vec<LinkStatus>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeMetaSnapshot {
    pub node: String,
    pub note: Option<String>,
    pub tags: Vec<String>,
    pub meta_updated_ms: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PingRound {
    pub links: BTreeMap<String, Option<f64>>,
    pub fused_ms: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ComponentStatus {
    pub driver: DriverKind,
    pub binary: Option<PathBuf>,
    pub direct_addr: Option<SocketAddr>,
    pub sidecar: Option<SidecarSnapshot>,
    #[serde(default = "running_state")]
    pub state: DriverLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_by: Vec<String>,
}

fn running_state() -> DriverLifecycle {
    DriverLifecycle::Running
}

#[derive(Clone)]
pub struct EngineHandle {
    shutdown: watch::Sender<bool>,
    commands: mpsc::Sender<Command>,
}

impl EngineHandle {
    /// Stop packet I/O and wait until the actor has torn down its routes and listeners.
    pub async fn shutdown(&self) -> Result<()> {
        self.shutdown.send_replace(true);
        self.commands.closed().await;
        Ok(())
    }

    pub async fn status(&self) -> Result<EngineStatus> {
        self.request(Command::Status).await
    }

    pub async fn events(&self, limit: usize) -> Result<Vec<RouterEvent>> {
        self.request(|reply| Command::Events(limit, reply)).await
    }

    pub async fn components(&self) -> Result<Vec<ComponentStatus>> {
        self.request(Command::Components).await
    }

    pub async fn ping(&self, peer: &str) -> Result<PingRound> {
        self.request(|reply| Command::Ping(peer.to_owned(), reply))
            .await?
    }

    pub async fn update_exit_node(&self, cfg: ExitNodeConfig) -> Result<ExitNodeStatus> {
        self.request(|reply| Command::UpdateExitNode(cfg, reply))
            .await?
    }

    pub async fn update_node_meta(
        &self,
        name: String,
        note: Option<String>,
        tags: Vec<String>,
    ) -> Result<NodeMetaSnapshot> {
        self.request(|reply| Command::UpdateNodeMeta {
            name,
            note,
            tags,
            reply,
        })
        .await?
    }

    pub async fn hot_add_peer(&self, name: String, peer: PeerConfig) -> Result<()> {
        self.request(|reply| Command::HotAddPeer {
            name,
            peer: Box::new(peer),
            reply,
        })
        .await?
    }

    pub async fn trigger_probe_all(&self) -> Result<()> {
        self.request(Command::ProbeAll).await?
    }

    pub async fn wake_driver(&self, driver: DriverKind) -> Result<()> {
        self.request(|reply| Command::Wake(driver, reply)).await?
    }

    pub async fn sleep_driver(&self, driver: DriverKind) -> Result<()> {
        self.request(|reply| Command::Sleep(driver, reply)).await?
    }

    async fn request<T>(&self, command: impl FnOnce(oneshot::Sender<T>) -> Command) -> Result<T> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| anyhow::anyhow!("Braid engine has stopped"))?;
        response.await.context("Braid engine closed the request")
    }
}

pub struct BraidEngine {
    handle: EngineHandle,
    direct_addr: Option<SocketAddr>,
    tasks: Vec<JoinHandle<()>>,
    actor: Option<JoinHandle<Result<()>>>,
}

impl BraidEngine {
    pub async fn start(
        config: BraidConfig,
        identity: Identity,
        device: Arc<dyn PacketDevice>,
        mut options: EngineOptions,
    ) -> Result<Self> {
        config.validate()?;
        ensure!(
            device.mtu() == config.overlay.mtu,
            "packet device MTU differs from overlay MTU"
        );
        ensure!(
            config
                .peers
                .values()
                .all(|peer| peer.pubkey != identity.public_key()),
            "a peer has the local node's public key"
        );
        let (shutdown, stop) = watch::channel(false);
        let (input_tx, input) = mpsc::channel(QUEUE_CAPACITY);
        let (command_tx, commands) = mpsc::channel(32);
        let (tun_tx, tun_rx) = mpsc::channel(QUEUE_CAPACITY);
        let direct = if config.drivers.direct.enabled {
            Some(Arc::new(
                DirectTransport::bind(config.drivers.direct.listen)
                    .await
                    .with_context(|| {
                        format!("bind direct UDP at {}", config.drivers.direct.listen)
                    })?,
            ))
        } else {
            None
        };
        let direct_addr = direct
            .as_ref()
            .map(|transport| transport.local_addr())
            .transpose()?;

        for (&driver, sidecar_options) in &mut options.sidecars {
            ensure!(
                driver != DriverKind::Direct,
                "Direct uses its own UDP transport"
            );
            sidecar_options.env.extend(config.lazy.sidecar_env(driver));
        }

        let local_exit_cap = SignedExitCap::sign(
            &identity,
            config.exit_node.advertise,
            config.exit_node.exit_proxy_port,
            unix_time_ms(),
        )?;
        let started = Instant::now();
        let lazy = LazyController::new(
            config.lazy.clone(),
            options.sidecars.keys().copied().collect(),
            Vec::new(),
            started,
        );
        let mut actor = EngineActor {
            exit_routes: ExitRouteManager::new(options.tun_name, direct.clone()),
            _device: device.clone(),
            local_exit_cap,
            exit_proxies: ExitProxies::default(),
            underlay_ips: BTreeSet::new(),
            direct_ips: BTreeSet::new(),
            next_exit_check: Instant::now() + EXIT_CHECK_INTERVAL,
            router: LinkRouter::new(
                config.routing.hysteresis,
                config.routing.dup_rate_limit_bytes_per_sec as usize,
                Duration::from_millis(config.routing.dup_max_rtt_diff_ms),
            ),
            config_path: options.config_path,
            config,
            identity,
            peers: BTreeMap::new(),
            overlay_peers: HashMap::new(),
            public_peers: HashMap::new(),
            direct,
            direct_addr,
            sidecar_options: options.sidecars,
            sidecars: BTreeMap::new(),
            next_generation: 0,
            start_retry: BTreeMap::new(),
            sidecar_online: BTreeMap::new(),
            sidecar_endpoints: BTreeMap::new(),
            expiries: BTreeMap::new(),
            lazy,
            pinned_by: BTreeMap::new(),
            probe_active: BTreeSet::new(),
            wake_acks: BTreeMap::new(),
            input_tx: input_tx.clone(),
            tun_tx,
            started,
            pings: Vec::new(),
            next_ping_seq: ADMIN_PROBE_BIT,
            meta_records: HashMap::new(),
            meta_signers: HashMap::new(),
            peer_announces: HashMap::new(),
            sync_generation: 1,
            peer_synced_gen: HashMap::new(),
            next_sync_check: Instant::now() + SYNC_CHECK_INTERVAL,
        };
        actor.configure_peers();
        actor.init_sync_records();
        if actor.config.lazy.mode == LazyMode::Off {
            let drivers: Vec<_> = actor.sidecar_options.keys().copied().collect();
            for driver in drivers {
                if let Err(error) = actor.start_sidecar(driver, started).await {
                    let _ = actor.stop_sidecars().await;
                    return Err(error);
                }
            }
        }
        actor.reconcile_exit_node().await;

        let mut tasks = vec![
            tokio::spawn(read_device(device.clone(), input_tx.clone(), stop.clone())),
            tokio::spawn(write_device(device, tun_rx, input_tx.clone(), stop.clone())),
        ];
        if let Some(transport) = &actor.direct {
            tasks.push(tokio::spawn(read_direct(
                transport.clone(),
                input_tx.clone(),
                stop.clone(),
            )));
        }
        let actor = tokio::spawn(actor.run(input, commands, stop));
        Ok(Self {
            handle: EngineHandle {
                commands: command_tx,
                shutdown,
            },
            direct_addr,
            tasks,
            actor: Some(actor),
        })
    }

    pub fn handle(&self) -> EngineHandle {
        self.handle.clone()
    }

    pub fn direct_addr(&self) -> Option<SocketAddr> {
        self.direct_addr
    }

    pub async fn wait(&mut self) -> Result<()> {
        let Some(actor) = &mut self.actor else {
            return Ok(());
        };
        let result = actor.await;
        self.actor = None;
        result.context("engine actor failed")?
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.handle.shutdown.send_replace(true);
        let actor = self.wait().await;
        for task in &mut self.tasks {
            let _ = task.await;
        }
        actor
    }
}

impl Drop for BraidEngine {
    fn drop(&mut self) {
        self.handle.shutdown.send_replace(true);
        for task in &self.tasks {
            task.abort();
        }
        if let Some(actor) = &self.actor {
            actor.abort();
        }
    }
}

enum Command {
    Status(oneshot::Sender<EngineStatus>),
    UpdateExitNode(ExitNodeConfig, oneshot::Sender<Result<ExitNodeStatus>>),
    Events(usize, oneshot::Sender<Vec<RouterEvent>>),
    Components(oneshot::Sender<Vec<ComponentStatus>>),
    Ping(String, oneshot::Sender<Result<PingRound>>),
    UpdateNodeMeta {
        name: String,
        note: Option<String>,
        tags: Vec<String>,
        reply: oneshot::Sender<Result<NodeMetaSnapshot>>,
    },
    HotAddPeer {
        name: String,
        peer: Box<PeerConfig>,
        reply: oneshot::Sender<Result<()>>,
    },
    ProbeAll(oneshot::Sender<Result<()>>),
    Wake(DriverKind, oneshot::Sender<Result<()>>),
    Sleep(DriverKind, oneshot::Sender<Result<()>>),
}

enum Input {
    Packet(Vec<u8>),
    Underlay(Path, u8, Vec<u8>),
    Sidecar(DriverKind, u64, SidecarInput),
    DeviceError(std::io::Error),
}

enum SidecarInput {
    Underlay(SocketAddr, u8, Vec<u8>),
    Online(bool),
    Expiry(Option<String>),
    Peers(Vec<PeerEndpoint>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Path {
    driver: DriverKind,
    addr: SocketAddr,
}

impl Path {
    fn new(driver: DriverKind, addr: SocketAddr) -> Self {
        let addr = match addr {
            SocketAddr::V6(v6) if driver == DriverKind::Direct => v6
                .ip()
                .to_ipv4_mapped()
                .map_or(addr, |ip| SocketAddr::from((ip, v6.port()))),
            _ => addr,
        };
        Self { driver, addr }
    }

    fn id(self) -> String {
        format!("{}/{}", self.driver, self.addr)
    }
}

struct Peer {
    // The verified record is also the source of truth for status and full sync.
    exit_cap: Option<SignedExitCap>,
    ip: Ipv4Addr,
    crypto: PeerCrypto,
    paths: BTreeMap<String, Path>,
    next_rekey_attempt: Instant,
    control_session: Option<u32>,
    primary: Option<String>,
    link_epoch: u32,
}

struct Forwarder {
    preferred_listen: SocketAddr,
    target: watch::Sender<Option<SocketAddr>>,
    listener: LocalExitForwarder,
}

#[derive(Default)]
struct ExitProxies {
    server: Option<ExitProxyServer>,
    forwarder: Option<Forwarder>,
    error: Option<String>,
}

impl ExitProxies {
    async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.listener.shutdown().await;
        }
    }

    async fn reconcile(
        &mut self,
        server_addr: Option<SocketAddr>,
        allowed_cidr: ipnet::Ipv4Net,
        listen: Option<SocketAddr>,
        target: Option<SocketAddr>,
    ) -> Result<()> {
        if self.server.as_ref().map(ExitProxyServer::local_addr) != server_addr {
            if let Some(server) = self.server.take() {
                server.shutdown().await;
            }
        }
        if self.forwarder.as_ref().map(|f| f.preferred_listen) != listen {
            if let Some(forwarder) = self.forwarder.take() {
                forwarder.listener.shutdown().await;
            }
        }
        if let Some(addr) = server_addr {
            if self.server.is_none() {
                self.server = Some(
                    ExitProxyServer::bind(addr, allowed_cidr)
                        .await
                        .with_context(|| format!("bind exit proxy at {addr}"))?,
                );
            }
        }
        if let Some(addr) = listen {
            match &self.forwarder {
                Some(forwarder) => {
                    forwarder.target.send_replace(target);
                }
                None => {
                    let (tx, rx) = watch::channel(target);
                    let listener = LocalExitForwarder::bind(addr, rx)
                        .await
                        .with_context(|| format!("bind local exit forwarder at {addr}"))?;
                    self.forwarder = Some(Forwarder {
                        preferred_listen: addr,
                        target: tx,
                        listener,
                    });
                }
            }
        }
        Ok(())
    }
}

struct PendingPing {
    peer: String,
    started: Instant,
    awaiting: HashMap<u64, Option<String>>,
    result: PingRound,
    reply: oneshot::Sender<Result<PingRound>>,
}

struct RunningSidecar {
    generation: u64,
    supervisor: Arc<SidecarSupervisor>,
    stop: watch::Sender<bool>,
    tasks: [JoinHandle<()>; 2],
    stopping: Option<JoinHandle<Result<()>>>,
}

impl RunningSidecar {
    fn stop(&mut self) {
        self.stop.send_replace(true);
        for task in &self.tasks {
            task.abort();
        }
        if self.stopping.is_none() {
            let supervisor = Arc::clone(&self.supervisor);
            self.stopping = Some(tokio::spawn(async move { supervisor.stop().await }));
        }
    }
}

impl Drop for RunningSidecar {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct PendingWakeAck {
    nonce: u64,
    expires: Instant,
}

struct EngineActor {
    exit_routes: ExitRouteManager,
    // Keep the TUN alive through route cleanup, even if the packet I/O tasks stop first.
    _device: Arc<dyn PacketDevice>,
    exit_proxies: ExitProxies,
    local_exit_cap: SignedExitCap,
    next_exit_check: Instant,
    underlay_ips: BTreeSet<Ipv4Addr>,
    direct_ips: BTreeSet<Ipv4Addr>,
    config: BraidConfig,
    config_path: Option<PathBuf>,
    identity: Identity,
    router: LinkRouter,
    peers: BTreeMap<String, Peer>,
    overlay_peers: HashMap<Ipv4Addr, String>,
    public_peers: HashMap<[u8; 32], String>,
    direct: Option<Arc<DirectTransport>>,
    direct_addr: Option<SocketAddr>,
    sidecar_options: BTreeMap<DriverKind, SidecarOptions>,
    sidecars: BTreeMap<DriverKind, RunningSidecar>,
    next_generation: u64,
    start_retry: BTreeMap<DriverKind, Instant>,
    sidecar_online: BTreeMap<DriverKind, bool>,
    sidecar_endpoints: BTreeMap<DriverKind, Vec<PeerEndpoint>>,
    expiries: BTreeMap<DriverKind, Option<String>>,
    lazy: LazyController,
    pinned_by: BTreeMap<DriverKind, Vec<String>>,
    probe_active: BTreeSet<DriverKind>,
    wake_acks: BTreeMap<(String, DriverKind), PendingWakeAck>,
    input_tx: mpsc::Sender<Input>,
    tun_tx: mpsc::Sender<Vec<u8>>,
    started: Instant,
    pings: Vec<PendingPing>,
    next_ping_seq: u64,
    /// Latest verified signed metadata per node Ed25519 pubkey bytes.
    meta_records: HashMap<[u8; 32], SignedMeta>,
    /// Signer pubkey bytes for tie-breaking equal LWW timestamps.
    meta_signers: HashMap<[u8; 32], [u8; 32]>,
    /// Latest verified peer announcement per peer Ed25519 pubkey bytes.
    peer_announces: HashMap<[u8; 32], SignedPeer>,
    sync_generation: u64,
    peer_synced_gen: HashMap<String, u64>,
    next_sync_check: Instant,
}

impl EngineActor {
    fn configure_peers(&mut self) {
        let initial: Vec<(String, PeerConfig)> = self
            .config
            .peers
            .iter()
            .map(|(name, peer)| (name.clone(), peer.clone()))
            .collect();
        for (name, peer) in initial {
            self.register_peer_runtime(name, &peer, self.started);
        }
    }

    fn register_peer_runtime(&mut self, name: String, peer: &PeerConfig, now: Instant) {
        if self.config.lazy.mode != LazyMode::Off {
            self.router.add_peer(&name, now);
        }
        self.overlay_peers.insert(peer.ip, name.clone());
        self.public_peers
            .insert(peer.pubkey.to_bytes(), name.clone());
        self.peers.insert(
            name.clone(),
            Peer {
                exit_cap: None,
                ip: peer.ip,
                crypto: PeerCrypto::new(peer.pubkey),
                paths: BTreeMap::new(),
                next_rekey_attempt: now,
                control_session: None,
                primary: None,
                link_epoch: 0,
            },
        );
        if let Some(preference) = self.config.routing.prefer.get(&name) {
            self.router
                .set_preference(&name, preference.iter().map(ToString::to_string).collect());
        }
        let static_direct = peer
            .static_direct
            .iter()
            .map(|&addr| (DriverKind::Direct, addr));
        let underlay = peer
            .underlay
            .iter()
            .flat_map(|(&driver, addresses)| addresses.iter().map(move |&addr| (driver, addr)));
        for (driver, addr) in static_direct.chain(underlay) {
            self.attach_peer_endpoint(&name, driver, addr, now);
        }
        // Replay any already-discovered sidecar endpoints for this hostname.
        let cached: Vec<(DriverKind, Vec<PeerEndpoint>)> = self
            .sidecar_endpoints
            .iter()
            .map(|(&driver, list)| (driver, list.clone()))
            .collect();
        for (driver, endpoints) in cached {
            self.apply_sidecar_endpoints_for_peer(&name, driver, &endpoints, now);
        }
    }

    fn attach_peer_endpoint(
        &mut self,
        name: &str,
        driver: DriverKind,
        addr: SocketAddr,
        now: Instant,
    ) -> bool {
        self.remember_endpoint(Path::new(driver, addr));
        let usable = if driver == DriverKind::Direct {
            self.direct.is_some()
        } else {
            self.sidecar_options.contains_key(&driver)
        };
        if !usable {
            return false;
        }
        let path = Path::new(driver, addr);
        let link = path.id();
        let Some(remote) = self.peers.get_mut(name) else {
            return false;
        };
        if remote.paths.contains_key(&link) || remote.paths.len() >= MAX_PATHS_PER_PEER {
            return false;
        }
        remote.paths.insert(link.clone(), path);
        self.router.add_link(name, &link, false, false, now);
        if driver != DriverKind::Direct {
            self.update_sidecar_link(name, &link, driver, true, now);
        }
        if self.probe_active.contains(&driver) {
            self.router.set_probe_active(name, &link, true, now);
        }
        true
    }

    fn remember_endpoint(&mut self, path: Path) {
        let ip = match path.addr.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                Some(ip) => ip,
                None => return,
            },
        };
        self.underlay_ips.insert(ip);
        if path.driver == DriverKind::Direct {
            self.direct_ips.insert(ip);
        }
    }

    fn init_sync_records(&mut self) {
        let local_key = self.identity.public_key();
        let local_ts = if self.config.meta_updated_ms > 0 {
            self.config.meta_updated_ms
        } else if self.config.note.is_some() || !self.config.tags.is_empty() {
            1
        } else {
            0
        };
        if local_ts > 0 {
            self.config.meta_updated_ms = local_ts;
            if let Ok(signed) = SignedMeta::sign(
                &self.identity,
                local_key,
                self.config.note.as_deref(),
                &self.config.tags,
                local_ts,
            ) {
                self.meta_records.insert(local_key.to_bytes(), signed);
                self.meta_signers
                    .insert(local_key.to_bytes(), local_key.to_bytes());
            }
        }
        let peers: Vec<(String, PeerConfig)> = self
            .config
            .peers
            .iter()
            .map(|(n, p)| (n.clone(), p.clone()))
            .collect();
        for (name, peer) in peers {
            let pbytes = peer.pubkey.to_bytes();
            let pts = if peer.meta_updated_ms > 0 {
                peer.meta_updated_ms
            } else if peer.note.is_some() || !peer.tags.is_empty() {
                1
            } else {
                0
            };
            if pts > 0 {
                if let Some(cfg_peer) = self.config.peers.get_mut(&name) {
                    cfg_peer.meta_updated_ms = pts;
                }
                if let Ok(signed) = SignedMeta::sign(
                    &self.identity,
                    peer.pubkey,
                    peer.note.as_deref(),
                    &peer.tags,
                    pts,
                ) {
                    self.meta_records.insert(pbytes, signed);
                    self.meta_signers.insert(pbytes, local_key.to_bytes());
                }
            }
            if let Some(announce) = self.build_signed_peer(&name) {
                self.peer_announces.insert(pbytes, announce);
            }
        }
    }

    fn build_signed_peer(&self, name: &str) -> Option<SignedPeer> {
        let cfg = self.config.peers.get(name)?;
        let mut static_direct = cfg.static_direct.clone();
        let mut underlay = cfg.underlay.clone();
        if let Some(runtime) = self.peers.get(name) {
            for path in runtime.paths.values() {
                if path.driver == DriverKind::Direct {
                    if !static_direct.contains(&path.addr) {
                        static_direct.push(path.addr);
                    }
                } else {
                    let list = underlay.entry(path.driver).or_default();
                    if !list.contains(&path.addr) {
                        list.push(path.addr);
                    }
                }
            }
        }
        let updated_ms = cfg.meta_updated_ms.max(1);
        SignedPeer::sign(
            &self.identity,
            name.to_owned(),
            cfg.ip,
            cfg.pubkey,
            static_direct,
            underlay,
            cfg.note.as_deref(),
            &cfg.tags,
            updated_ms,
        )
        .ok()
    }

    async fn start_sidecar(&mut self, driver: DriverKind, now: Instant) -> Result<()> {
        let supervisor = Arc::new(
            SidecarSupervisor::spawn(self.sidecar_options[&driver].clone())
                .await
                .with_context(|| format!("set up {driver} supervisor"))?,
        );
        self.next_generation += 1;
        let generation = self.next_generation;
        let (stop, stopped) = watch::channel(false);
        let endpoint = SidecarEvents {
            driver,
            generation,
            input: self.input_tx.clone(),
        };
        let tasks = [
            tokio::spawn(read_sidecar(
                supervisor.clone(),
                endpoint.clone(),
                stopped.clone(),
            )),
            tokio::spawn(poll_sidecar(supervisor.clone(), endpoint, stopped)),
        ];
        self.sidecars.insert(
            driver,
            RunningSidecar {
                generation,
                supervisor,
                stop,
                tasks,
                stopping: None,
            },
        );
        for (name, peer) in &self.peers {
            for (link, path) in &peer.paths {
                if path.driver == driver {
                    self.router.mark_waking(name, link, now);
                    if self.probe_active.contains(&driver) {
                        self.router.set_probe_active(name, link, true, now);
                    }
                }
            }
        }
        Ok(())
    }

    fn begin_sleep(&mut self, driver: DriverKind, now: Instant) {
        self.sidecars
            .get_mut(&driver)
            .expect("running driver")
            .stop();
        self.sidecar_online.remove(&driver);
        self.expiries.remove(&driver);
        for (name, peer) in &self.peers {
            for (link, path) in &peer.paths {
                if path.driver == driver {
                    self.router.mark_sleeping(name, link, now);
                }
            }
        }
    }

    async fn stop_sidecars(&mut self) -> Result<()> {
        let tasks: Vec<_> = std::mem::take(&mut self.sidecars)
            .into_values()
            .map(|mut sidecar| {
                sidecar.stop();
                sidecar.stopping.take().expect("stop task started")
            })
            .collect();
        let mut outcome = Ok(());
        for task in tasks {
            if let Err(error) = task
                .await
                .context("sidecar stop task failed")
                .and_then(|result| result)
            {
                outcome = Err(error);
            }
        }
        outcome
    }

    async fn run(
        mut self,
        mut input: mpsc::Receiver<Input>,
        mut commands: mpsc::Receiver<Command>,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut timer = tokio::time::interval(TICK);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                _ = stop.changed() => break Ok(()),
                _ = timer.tick() => self.tick(Instant::now()).await,
                Some(command) = commands.recv() => self.command(command).await,
                Some(message) = input.recv() => match message {
                    Input::Packet(packet) => self.outbound(packet, Instant::now()).await,
                    Input::Underlay(path, flags, bytes) => self.inbound(path, flags, &bytes, Instant::now()).await,
                    Input::Sidecar(driver, generation, message) => {
                        if self.sidecars.get(&driver).is_some_and(|sidecar| {
                            sidecar.generation == generation && sidecar.stopping.is_none()
                        }) {
                            let now = Instant::now();
                            match message {
                                SidecarInput::Underlay(addr, flags, bytes) => {
                                    self.inbound(Path::new(driver, addr), flags, &bytes, now).await;
                                }
                                SidecarInput::Online(online) => self.sidecar_online(driver, online, now),
                                SidecarInput::Expiry(expiry) => { self.expiries.insert(driver, expiry); }
                                SidecarInput::Peers(peers) => self.sidecar_peers(driver, peers, now),
                            }
                        }
                    }
                    Input::DeviceError(error) => break Err(error).context("packet device I/O"),
                },
            }
        };
        self.exit_routes.disable();
        self.exit_proxies.stop().await;
        let result = result.and(self.stop_sidecars().await);
        if let Some(error) = &self.exit_routes.os_route_error {
            return result.and(Err(anyhow::anyhow!("exit route cleanup: {error}")));
        }
        result
    }

    async fn tick(&mut self, now: Instant) {
        self.complete_pings(now);
        for action in self.router.tick(now) {
            match action {
                LinkAction::Handshake { peer, link } => {
                    let remote = &mut self.peers.get_mut(&peer).expect("router peer");
                    if !remote.crypto.has_session() {
                        if let Some(frame) =
                            remote
                                .crypto
                                .begin_handshake(&self.identity, now, unix_time_ms())
                        {
                            self.send(remote_path(&self.peers, &peer, &link), &frame)
                                .await;
                        }
                    }
                }
                LinkAction::Probe {
                    peer,
                    link,
                    sequence,
                } => {
                    let payload = self.probe_payload(sequence, now).encode();
                    if let Some(frame) = self.encrypt(&peer, FrameType::ProbeReq, &payload) {
                        self.send(remote_path(&self.peers, &peer, &link), &frame)
                            .await;
                    }
                }
            }
        }
        let local = self.identity.public_key().to_bytes();
        let mut rekeys = Vec::new();
        for (name, remote) in &mut self.peers {
            let public = self.config.peers[name].pubkey.to_bytes();
            if remote.crypto.has_session()
                && remote.crypto.needs_handshake(now)
                && glare_is_local_initiator(&local, &public)
                && now >= remote.next_rekey_attempt
            {
                remote.next_rekey_attempt = now + Duration::from_secs(1);
                if let Some(frame) =
                    remote
                        .crypto
                        .begin_handshake(&self.identity, now, unix_time_ms())
                {
                    rekeys.push((remote.paths.values().copied().collect::<Vec<_>>(), frame));
                }
            }
        }
        for (paths, frame) in rekeys {
            for path in paths {
                self.send(path, &frame).await;
            }
        }
        if now >= self.next_exit_check {
            self.next_exit_check = now + EXIT_CHECK_INTERVAL;
            self.exit_routes.reconcile_macos_interface(
                &self.config.exit_node,
                self.config.overlay.cidr,
                &self.direct_ips,
            );
            if self.exit_proxies.error.is_some() {
                self.reconcile_exit_proxies().await;
            }
        }
        if now >= self.next_sync_check {
            self.next_sync_check = now + SYNC_CHECK_INTERVAL;
            self.sync_outdated_peers().await;
        }
        if self.config.lazy.mode != LazyMode::Off {
            self.tick_lazy(now).await;
        }
    }

    fn lazy_peer(&self, name: &str, now: Instant) -> PeerInput {
        let mut links: BTreeMap<DriverKind, DriverInput> = BTreeMap::new();
        let remote = &self.peers[name];
        for status in self.router.links(name) {
            let driver = remote.paths[&status.id].driver;
            let entry = links.entry(driver).or_insert(DriverInput {
                up: false,
                cost: None,
            });
            entry.up |= status.state.is_up();
            if let Some(cost) = self.router.link_cost(name, &status.id) {
                entry.cost = Some(entry.cost.map_or(cost, |previous| previous.min(cost)));
            }
        }
        PeerInput {
            name: name.to_owned(),
            active: self.router.peer_is_active(name, now),
            local_is_leader: glare_is_local_initiator(
                &self.identity.public_key().to_bytes(),
                &self.config.peers[name].pubkey.to_bytes(),
            ),
            reachable: links.values().any(|link| link.up),
            preference: self
                .config
                .routing
                .prefer
                .get(name)
                .cloned()
                .unwrap_or_default(),
            links,
        }
    }

    async fn tick_lazy(&mut self, now: Instant) {
        let stopped: Vec<_> = self
            .sidecars
            .iter()
            .filter(|(_, sidecar)| {
                sidecar
                    .stopping
                    .as_ref()
                    .is_some_and(JoinHandle::is_finished)
            })
            .map(|(&driver, _)| driver)
            .collect();
        for driver in stopped {
            let stopping = self
                .sidecars
                .remove(&driver)
                .and_then(|mut sidecar| sidecar.stopping.take());
            if let Some(task) = stopping {
                if let Err(error) = task
                    .await
                    .context("sidecar stop task failed")
                    .and_then(|result| result)
                {
                    tracing::warn!(%driver, %error, "stopping lazy sidecar");
                }
            }
        }

        let peers: Vec<_> = self
            .peers
            .keys()
            .map(|name| self.lazy_peer(name, now))
            .collect();
        let running = self.sidecars.keys().copied().collect();
        let plan = self.lazy.tick(&peers, &running, now, unix_time_ms() / 1000);
        self.pinned_by = plan.desired;
        for (name, peer) in &self.peers {
            for (link, path) in &peer.paths {
                let active = plan.probe_active.contains(&path.driver);
                if active != self.probe_active.contains(&path.driver) {
                    self.router.set_probe_active(name, link, active, now);
                }
                if plan.reset_metrics.contains(&path.driver) {
                    self.router.reset_metrics_for_probe(name, link, now);
                }
            }
        }
        self.probe_active = plan.probe_active;

        for driver in running {
            if !self.pinned_by.contains_key(&driver) && self.sidecars[&driver].stopping.is_none() {
                self.begin_sleep(driver, now);
            }
        }
        let starting: Vec<_> = self
            .pinned_by
            .keys()
            .copied()
            .filter(|driver| {
                !self.sidecars.contains_key(driver)
                    && self
                        .start_retry
                        .get(driver)
                        .is_none_or(|&retry| now >= retry)
            })
            .collect();
        for driver in starting {
            if let Err(error) = self.start_sidecar(driver, now).await {
                tracing::warn!(%driver, %error, "starting lazy sidecar");
                self.start_retry
                    .insert(driver, now + Duration::from_secs(1));
            } else {
                self.start_retry.remove(&driver);
            }
        }
        for (peer, message) in plan.messages {
            self.send_lazy_control(&peer, &message).await;
        }
        self.flush_wake_acks(now).await;
    }

    async fn send_lazy_control(&mut self, peer: &str, message: &LazyControlMessage) -> bool {
        let paths: Vec<_> = self
            .router
            .links(peer)
            .into_iter()
            .filter(|link| link.state.is_up())
            .map(|link| remote_path(&self.peers, peer, &link.id))
            .collect();
        if paths.is_empty() {
            return false;
        }
        let Some(frame) = message
            .encode()
            .ok()
            .and_then(|bytes| self.encrypt(peer, FrameType::Control, &bytes))
        else {
            return false;
        };
        for path in paths {
            self.send(path, &frame).await;
        }
        true
    }

    async fn flush_wake_acks(&mut self, now: Instant) {
        for ((peer, driver), ack) in std::mem::take(&mut self.wake_acks) {
            if now >= ack.expires {
                continue;
            }
            if let Some(addr) = self.ready_sidecar_addr(driver) {
                let message = LazyControlMessage::WakeAck {
                    nonce: ack.nonce,
                    driver: driver.into(),
                    addrs: vec![addr],
                };
                if self.send_lazy_control(&peer, &message).await {
                    continue;
                }
            }
            self.wake_acks.insert((peer, driver), ack);
        }
    }

    fn ready_sidecar_addr(&self, driver: DriverKind) -> Option<SocketAddr> {
        let sidecar = self.sidecars.get(&driver)?;
        if sidecar.stopping.is_some()
            || !self
                .sidecar_online
                .get(&driver)
                .copied()
                .unwrap_or_default()
        {
            return None;
        }
        let start = sidecar.supervisor.snapshot().start?;
        (!start.self_underlay_ip.is_unspecified() && start.listen_port != 0)
            .then(|| SocketAddr::new(start.self_underlay_ip, start.listen_port))
    }

    fn receive_lazy_control(&mut self, name: &str, session: u32, payload: &[u8], now: Instant) {
        if self.config.lazy.mode != LazyMode::Symmetric {
            return;
        }
        let Ok(Some(message)) = LazyControlMessage::decode(payload) else {
            return;
        };
        let remote = self.peers.get_mut(name).expect("authenticated peer");
        if !remote
            .crypto
            .session_ids()
            .is_some_and(|(current, _)| session == current)
        {
            return;
        }
        if remote.control_session.replace(session) != Some(session) {
            self.lazy.reset_remote_epoch(name);
        }
        let peer = self.lazy_peer(name, now);
        if !self.lazy.receive(&peer, &message, now) {
            return;
        }
        match message {
            LazyControlMessage::Wake { nonce, drivers, .. }
            | LazyControlMessage::ProbeSync { nonce, drivers, .. } => {
                let hold = wake_window(&self.config.lazy);
                for driver in drivers.into_iter().map(DriverKind::from) {
                    if self.sidecar_options.contains_key(&driver) {
                        self.wake_acks.insert(
                            (name.to_owned(), driver),
                            PendingWakeAck {
                                nonce,
                                expires: now + hold,
                            },
                        );
                    }
                }
            }
            LazyControlMessage::WakeAck { driver, addrs, .. } => {
                let driver = DriverKind::from(driver);
                for addr in addrs {
                    if !addr.ip().is_unspecified() && addr.port() != 0 {
                        self.adopt_path(name, &Path::new(driver, addr), now);
                    }
                }
            }
            _ => {}
        }
    }

    async fn outbound(&mut self, mut packet: Vec<u8>, now: Instant) {
        if packet.len() > usize::from(self.config.overlay.mtu) {
            return;
        }
        let Some((summary, class)) =
            classify_ipv4_packet(&packet, self.config.routing.dup_small_bytes)
        else {
            return;
        };
        let exit = &self.config.exit_node;
        let peer = if let Some(peer) = self.overlay_peers.get(&summary.dst) {
            if summary.src != self.config.overlay.ip && !exit.advertise {
                return;
            }
            peer.clone()
        } else {
            let Some(peer) = &exit.use_node else { return };
            // Classification above verified the complete IPv4 header, including TTL.
            if exit.advertise
                || exit.mode != ExitMode::Tun
                || summary.src != self.config.overlay.ip
                || packet[8] <= 1
                || self.config.overlay.cidr.contains(&summary.dst)
                || !valid_exit_destination(summary.dst)
                || (exit.allow_lan && is_private_lan(summary.dst))
                || self.underlay_ips.contains(&summary.dst)
            {
                return;
            }
            peer.clone()
        };
        let links = self.router.plan(&peer, class, packet.len(), now);
        if links.is_empty() {
            return;
        }
        clamp_packet_mss(&mut packet, self.config.overlay.mtu);
        if let Some(frame) = self.encrypt(&peer, FrameType::Data, &packet) {
            for link in links {
                self.send(remote_path(&self.peers, &peer, &link), &frame)
                    .await;
            }
        }
    }

    /// Adopt an address a configured peer is speaking from but we never listed.
    ///
    /// A host with two interfaces on one subnet sends from whichever the kernel prefers,
    /// which is often not the address the peer configured, and that link would otherwise
    /// stay down forever. The handshake still has to verify the peer's long-term key, so
    /// only an authenticated peer can extend its own path list.
    fn adopt_path(&mut self, name: &str, path: &Path, now: Instant) -> bool {
        let link = path.id();
        let Some(remote) = self.peers.get(name) else {
            return false;
        };
        if remote.paths.contains_key(&link) {
            return true;
        }
        if remote.paths.len() >= MAX_PATHS_PER_PEER {
            return false;
        }
        let path = *path;
        if let Some(remote) = self.peers.get_mut(name) {
            remote.paths.insert(link.clone(), path);
        }
        self.remember_endpoint(path);
        self.router.add_link(name, &link, false, false, now);
        if path.driver != DriverKind::Direct && self.config.lazy.mode != LazyMode::Off {
            if self
                .sidecars
                .get(&path.driver)
                .is_none_or(|sidecar| sidecar.stopping.is_some())
            {
                self.router.mark_sleeping(name, &link, now);
            } else if !self
                .sidecar_online
                .get(&path.driver)
                .copied()
                .unwrap_or_default()
            {
                self.router.mark_offline(name, &link, now);
            }
        }
        if self.probe_active.contains(&path.driver) {
            self.router.set_probe_active(name, &link, true, now);
        }
        tracing::debug!(peer = name, link = %link, "adopted an unconfigured peer address");
        true
    }

    async fn inbound(&mut self, path: Path, flags: u8, bytes: &[u8], now: Instant) {
        let Some(kind) = bytes
            .first()
            .and_then(|&byte| FrameType::try_from(byte).ok())
        else {
            return;
        };
        let link = path.id();
        match kind {
            FrameType::HandshakeInit => {
                let now_ms = unix_time_ms();
                let Ok(frame) = HandshakeInit::decode_at(bytes, now_ms) else {
                    return;
                };
                let Some(name) = self
                    .public_peers
                    .get(&frame.initiator_ed25519_pubkey)
                    .cloned()
                else {
                    return;
                };
                let remote = self.peers.get_mut(&name).expect("configured peer");
                if let Some(response) =
                    remote
                        .crypto
                        .receive_init(&self.identity, frame, now, now_ms)
                {
                    if !self.adopt_path(&name, &path, now) {
                        return;
                    }
                    self.path_flags(&name, &link, path, flags, now);
                    self.send(path, &response).await;
                }
            }
            FrameType::HandshakeResp => {
                let Ok(frame) = HandshakeResp::decode(bytes) else {
                    return;
                };
                let Some(name) = self
                    .public_peers
                    .get(&frame.responder_ed25519_pubkey)
                    .cloned()
                else {
                    return;
                };
                let remote = self.peers.get_mut(&name).expect("configured peer");
                if remote.crypto.receive_response(frame, now) && self.adopt_path(&name, &path, now)
                {
                    self.path_flags(&name, &link, path, flags, now);
                    self.router.mark_established(&name, &link, now);
                    self.peer_synced_gen.remove(&name);
                    self.send_control_on(&name, path, &ControlMessage::SyncReq)
                        .await;
                    self.send_full_sync(&name, Some(path)).await;
                }
            }
            _ => {
                // A peer whose sidecar has no discovery API learns the waker's address
                // from its first authenticated probe on the newly announced path.
                let discover = self.config.lazy.mode == LazyMode::Symmetric
                    && kind == FrameType::ProbeReq
                    && path.driver != DriverKind::Direct;
                let discovery_session = if discover {
                    bytes
                        .get(..ENCRYPTED_HEADER_LEN)
                        .and_then(|bytes| EncryptedHeader::decode(bytes).ok())
                        .map(|header| header.session_id)
                } else {
                    None
                };
                let frame = self.peers.iter_mut().find_map(|(name, remote)| {
                    if !remote.paths.contains_key(&link)
                        && !discovery_session
                            .is_some_and(|id| remote.crypto.accepts_session(id, now))
                    {
                        return None;
                    }
                    let (header, payload) = remote.crypto.decrypt(bytes, now).ok()?;
                    Some((name.clone(), header, payload))
                });
                let Some((name, header, mut payload)) = frame else {
                    return;
                };
                if !self.adopt_path(&name, &path, now) {
                    return;
                }
                self.path_flags(&name, &link, path, flags, now);
                match kind {
                    FrameType::Data => {
                        if payload.len() > usize::from(self.config.overlay.mtu) {
                            return;
                        }
                        if classify_ipv4_packet(&payload, self.config.routing.dup_small_bytes)
                            .is_some_and(|(ip, _)| {
                                self.accept_data(&name, ip.src, ip.dst, payload[8])
                            })
                        {
                            self.router.note_traffic(&name, now);
                            clamp_packet_mss(&mut payload, self.config.overlay.mtu);
                            if self.tun_tx.try_send(payload).is_err() {
                                tracing::debug!(peer = name, "packet device queue unavailable");
                            }
                        }
                    }
                    FrameType::ProbeReq if ProbePayload::decode(&payload).is_ok() => {
                        if let Some(frame) = self.encrypt(&name, FrameType::ProbeResp, &payload) {
                            self.send(path, &frame).await;
                        }
                    }
                    FrameType::ProbeResp => {
                        if let Ok(payload) = ProbePayload::decode(&payload) {
                            if payload.probe_seq & ADMIN_PROBE_BIT != 0 {
                                self.ping_ack(&name, &link, payload, now);
                            } else {
                                self.router.probe_ack(&name, &link, payload.probe_seq, now);
                            }
                        }
                    }
                    FrameType::Control => match payload.first() {
                        Some(b'{') => self.handle_control(&name, path, &payload, now).await,
                        Some(&CONTROL_VERSION) => {
                            self.receive_lazy_control(&name, header.session_id, &payload, now);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }

    fn accept_data(&self, peer: &str, src: Ipv4Addr, dst: Ipv4Addr, ttl: u8) -> bool {
        let overlay = &self.config.overlay;
        let exit = &self.config.exit_node;
        if src == self.peers[peer].ip {
            return dst == overlay.ip
                || (exit.advertise
                    && ttl > 1
                    && !overlay.cidr.contains(&dst)
                    && valid_exit_destination(dst));
        }
        !exit.advertise
            && exit.mode == ExitMode::Tun
            && exit.use_node.as_deref() == Some(peer)
            && dst == overlay.ip
            && !overlay.cidr.contains(&src)
    }

    fn encrypt(&mut self, peer: &str, kind: FrameType, bytes: &[u8]) -> Option<Vec<u8>> {
        let primary = self.router.primary(peer);
        let remote = self.peers.get_mut(peer)?;
        if remote.primary.as_deref() != primary {
            remote.primary = primary.map(str::to_owned);
            remote.link_epoch = (remote.link_epoch + 1) & 0xFF_FFFF;
        }
        remote.crypto.encrypt(kind, remote.link_epoch, bytes).ok()
    }

    async fn send(&self, path: Path, bytes: &[u8]) {
        let result = if path.driver == DriverKind::Direct {
            match &self.direct {
                Some(transport) => transport
                    .send_to(bytes, path.addr)
                    .await
                    .map_err(Into::into),
                None => return,
            }
        } else {
            match self.sidecars.get(&path.driver) {
                Some(sidecar) if sidecar.stopping.is_none() => {
                    sidecar.supervisor.send_to(bytes, path.addr, 0).await
                }
                _ => return,
            }
        };
        if let Err(error) = result {
            tracing::debug!(link = %path.id(), %error, "underlay send failed");
        }
    }

    fn path_flags(&mut self, peer: &str, link: &str, path: Path, flags: u8, now: Instant) {
        if path.driver != DriverKind::Direct {
            // Relay flags are positive hints. A missing flag leaves the control
            // plane's path classification in place.
            self.router.set_link_hints(
                peer,
                link,
                flags & FLAG_RELAY_PATH != 0,
                flags & FLAG_TCP_FALLBACK != 0,
                now,
            );
        }
    }

    fn sidecar_online(&mut self, driver: DriverKind, online: bool, now: Instant) {
        let online = online
            && self
                .sidecars
                .get(&driver)
                .is_some_and(|sidecar| sidecar.supervisor.snapshot().start.is_some());
        if self.sidecar_online.insert(driver, online) == Some(online) {
            return;
        }
        for (name, peer) in &self.peers {
            for (link, path) in &peer.paths {
                if path.driver == driver {
                    if online {
                        self.router.mark_online(name, link, now);
                    } else {
                        self.router.mark_offline(name, link, now);
                    }
                }
            }
        }
    }

    fn sidecar_peers(&mut self, driver: DriverKind, endpoints: Vec<PeerEndpoint>, now: Instant) {
        self.sidecar_endpoints.insert(driver, endpoints.clone());
        let names: Vec<String> = self.peers.keys().cloned().collect();
        for name in names {
            self.apply_sidecar_endpoints_for_peer(&name, driver, &endpoints, now);
        }
    }

    fn apply_sidecar_endpoints_for_peer(
        &mut self,
        name: &str,
        driver: DriverKind,
        endpoints: &[PeerEndpoint],
        now: Instant,
    ) {
        for endpoint in endpoints {
            let path = Path {
                driver,
                addr: SocketAddr::new(endpoint.underlay_ip, endpoint.port),
            };
            let link = path.id();
            let Some(peer) = self.peers.get_mut(name) else {
                continue;
            };
            let is_configured = peer.paths.contains_key(&link);
            if !is_configured && name != endpoint.hostname {
                continue;
            }
            let relay = endpoint.path == PathKind::Relay;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                peer.paths.entry(link.clone())
            {
                self.router.add_link(name, &link, relay, false, now);
                if self.probe_active.contains(&driver) {
                    self.router.set_probe_active(name, &link, true, now);
                }
                entry.insert(path);
            }
            if endpoint.path != PathKind::Unknown {
                self.router.set_link_path(name, &link, relay, false, now);
            }
            self.update_sidecar_link(name, &link, driver, endpoint.online, now);
            self.remember_endpoint(path);
        }
    }

    fn update_sidecar_link(
        &mut self,
        peer: &str,
        link: &str,
        driver: DriverKind,
        endpoint_online: bool,
        now: Instant,
    ) {
        if self.config.lazy.mode != LazyMode::Off
            && self
                .sidecars
                .get(&driver)
                .is_none_or(|sidecar| sidecar.stopping.is_some())
        {
            self.router.mark_sleeping(peer, link, now);
        } else if endpoint_online && self.sidecar_online.get(&driver).copied().unwrap_or(false) {
            self.router.mark_online(peer, link, now);
        } else {
            self.router.mark_offline(peer, link, now);
        }
    }

    async fn send_control_on(&mut self, peer: &str, path: Path, msg: &ControlMessage) {
        let Ok(payload) = msg.encode() else {
            return;
        };
        if let Some(frame) = self.encrypt(peer, FrameType::Control, &payload) {
            self.send(path, &frame).await;
        }
    }

    fn control_path_for(&self, peer: &str) -> Option<Path> {
        let remote = self.peers.get(peer)?;
        if let Some(primary) = self.router.primary(peer) {
            if let Some(&path) = remote.paths.get(primary) {
                return Some(path);
            }
        }
        if self.config.lazy.mode == LazyMode::Off {
            remote.paths.values().next().copied()
        } else {
            self.router
                .links(peer)
                .into_iter()
                .find(|link| link.state.is_up())
                .and_then(|link| remote.paths.get(&link.id).copied())
        }
    }

    async fn send_control(&mut self, peer: &str, msg: &ControlMessage) {
        let Some(path) = self.control_path_for(peer) else {
            return;
        };
        self.send_control_on(peer, path, msg).await;
    }

    async fn broadcast_control(&mut self, exclude: Option<&str>, msg: &ControlMessage) {
        let targets: Vec<String> = self
            .peers
            .iter()
            .filter(|(name, remote)| remote.crypto.has_session() && exclude != Some(name.as_str()))
            .map(|(name, _)| name.clone())
            .collect();
        for target in targets {
            self.send_control(&target, msg).await;
        }
    }

    async fn send_full_sync(&mut self, peer: &str, preferred_path: Option<Path>) {
        if !self.peers.get(peer).is_some_and(|p| p.crypto.has_session()) {
            return;
        }
        let Some(path) = preferred_path.or_else(|| self.control_path_for(peer)) else {
            return;
        };
        if self.config.mesh.sync_peers {
            // Refresh announcements for our configured peers with live endpoints so newcomers connect fast.
            let peer_names: Vec<String> = self.config.peers.keys().cloned().collect();
            for name in peer_names {
                if name == peer {
                    continue;
                }
                if let Some(cfg) = self.config.peers.get(&name) {
                    let key_bytes = cfg.pubkey.to_bytes();
                    let msg = self
                        .build_signed_peer(&name)
                        .or_else(|| self.peer_announces.get(&key_bytes).cloned());
                    if let Some(announce) = msg {
                        self.send_control_on(peer, path, &ControlMessage::PeerAnnounce(announce))
                            .await;
                    }
                }
            }
        }
        if self.config.mesh.sync_metadata {
            let metas: Vec<SignedMeta> = self.meta_records.values().cloned().collect();
            for meta in metas {
                self.send_control_on(peer, path, &ControlMessage::MetaUpdate(meta))
                    .await;
            }
        }
        self.send_control_on(
            peer,
            path,
            &ControlMessage::ExitCap(self.local_exit_cap.clone()),
        )
        .await;
        let caps: Vec<_> = self
            .peers
            .iter()
            .filter(|(name, _)| name.as_str() != peer)
            .filter_map(|(_, p)| p.exit_cap.clone())
            .collect();
        for cap in caps {
            self.send_control_on(peer, path, &ControlMessage::ExitCap(cap))
                .await;
        }
        self.peer_synced_gen
            .insert(peer.to_owned(), self.sync_generation);
    }

    async fn sync_outdated_peers(&mut self) {
        let targets: Vec<String> = self
            .peers
            .iter()
            .filter(|(name, remote)| {
                remote.crypto.has_session()
                    && self.peer_synced_gen.get(*name) != Some(&self.sync_generation)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for peer in targets {
            self.send_full_sync(&peer, None).await;
        }
    }

    async fn handle_control(&mut self, sender: &str, path: Path, payload: &[u8], now: Instant) {
        let Ok(msg) = ControlMessage::decode(payload) else {
            tracing::debug!(peer = sender, "ignored malformed control frame");
            return;
        };
        match msg {
            ControlMessage::ExitCap(cap) => self.apply_exit_cap(sender, cap).await,
            ControlMessage::SyncReq => {
                self.send_full_sync(sender, Some(path)).await;
            }
            ControlMessage::MetaUpdate(signed) => {
                if !self.config.mesh.sync_metadata {
                    return;
                }
                self.apply_incoming_meta(sender, signed).await;
            }
            ControlMessage::PeerAnnounce(signed) => {
                if !self.config.mesh.sync_peers {
                    return;
                }
                self.apply_incoming_peer(sender, signed, now).await;
            }
        }
    }

    async fn apply_exit_cap(&mut self, sender: &str, cap: SignedExitCap) {
        // A mesh peer may relay the record. Only the configured owner of its
        // node_pubkey can sign it, and our own state never comes from the wire.
        let Ok(key) = cap.verify() else { return };
        let Some(name) = self.public_peers.get(key.as_bytes()) else {
            return;
        };
        let peer = self.peers.get_mut(name).expect("configured peer");
        if peer
            .exit_cap
            .as_ref()
            .is_some_and(|old| old.updated_ms >= cap.updated_ms)
        {
            return;
        }
        peer.exit_cap = Some(cap.clone());
        self.sync_generation += 1;
        if self.config.exit_node.use_node.as_ref() == Some(name) {
            self.update_proxy_target();
        }
        self.broadcast_control(Some(sender), &ControlMessage::ExitCap(cap))
            .await;
    }

    async fn apply_incoming_meta(&mut self, sender: &str, signed: SignedMeta) {
        let Ok((target_key, signer_key)) = signed.verify() else {
            tracing::warn!(peer = sender, "rejected metadata update with bad signature");
            return;
        };
        let signer_bytes = signer_key.to_bytes();
        let local_bytes = self.identity.public_key().to_bytes();
        if signer_bytes != local_bytes && !self.public_peers.contains_key(&signer_bytes) {
            tracing::debug!(peer = sender, "ignored metadata signed by untrusted key");
            return;
        }
        let target_bytes = target_key.to_bytes();
        let target_name = if target_bytes == local_bytes {
            self.config.node.clone()
        } else if let Some(name) = self.public_peers.get(&target_bytes) {
            name.clone()
        } else {
            return;
        };

        let current_ms = if target_bytes == local_bytes {
            self.config.meta_updated_ms
        } else {
            self.config
                .peers
                .get(&target_name)
                .map(|p| p.meta_updated_ms)
                .unwrap_or(0)
        };
        let current_signer = self.meta_signers.get(&target_bytes);
        if !is_meta_newer(signed.updated_ms, &signer_bytes, current_ms, current_signer) {
            return;
        }

        let note = signed.note_option();
        let tags = signed.tags.clone();
        if target_bytes == local_bytes {
            self.config.note = note.clone();
            self.config.tags = tags.clone();
            self.config.meta_updated_ms = signed.updated_ms;
        } else if let Some(peer) = self.config.peers.get_mut(&target_name) {
            peer.note = note.clone();
            peer.tags = tags.clone();
            peer.meta_updated_ms = signed.updated_ms;
        }
        self.meta_records.insert(target_bytes, signed.clone());
        self.meta_signers.insert(target_bytes, signer_bytes);
        self.sync_generation += 1;

        if let Some(config_path) = &self.config_path {
            if let Err(error) = BraidConfig::apply_node_meta(
                config_path,
                &target_name,
                note.as_deref(),
                &tags,
                signed.updated_ms,
            ) {
                tracing::warn!(node = %target_name, %error, "failed to persist synced node metadata");
            }
        }
        self.broadcast_control(Some(sender), &ControlMessage::MetaUpdate(signed))
            .await;
    }

    async fn apply_incoming_peer(&mut self, sender: &str, signed: SignedPeer, now: Instant) {
        let Ok((peer_key, signer_key)) = signed.verify() else {
            tracing::warn!(
                peer = sender,
                "rejected peer announcement with bad signature"
            );
            return;
        };
        let signer_bytes = signer_key.to_bytes();
        let local_bytes = self.identity.public_key().to_bytes();
        // Only trust peer introductions signed by an already-authenticated peer.
        if signer_bytes != local_bytes && !self.public_peers.contains_key(&signer_bytes) {
            tracing::debug!(
                peer = sender,
                "ignored peer announcement from untrusted signer"
            );
            return;
        }
        let peer_bytes = peer_key.to_bytes();
        if peer_bytes == local_bytes {
            return;
        }
        if !valid_node_name(&signed.name)
            || signed.name.eq_ignore_ascii_case(&self.config.node)
            || signed.ip == self.config.overlay.ip
            || !self.config.overlay.cidr.contains(&signed.ip)
        {
            return;
        }

        let mut changed = false;
        if let Some(existing_name) = self.public_peers.get(&peer_bytes).cloned() {
            // Known peer by pubkey: merge any newly discovered endpoints & newer metadata.
            for &addr in &signed.static_direct {
                if self.attach_peer_endpoint(&existing_name, DriverKind::Direct, addr, now) {
                    changed = true;
                }
                if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                    if !cfg.static_direct.contains(&addr) {
                        cfg.static_direct.push(addr);
                    }
                }
            }
            for (&driver, addrs) in &signed.underlay {
                for &addr in addrs {
                    if self.attach_peer_endpoint(&existing_name, driver, addr, now) {
                        changed = true;
                    }
                    if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                        let list = cfg.underlay.entry(driver).or_default();
                        if !list.contains(&addr) {
                            list.push(addr);
                        }
                    }
                }
            }
            if self.config.mesh.sync_metadata {
                let current_ms = self
                    .config
                    .peers
                    .get(&existing_name)
                    .map(|p| p.meta_updated_ms)
                    .unwrap_or(0);
                let current_signer = self.meta_signers.get(&peer_bytes);
                if signed.updated_ms > 0
                    && is_meta_newer(signed.updated_ms, &signer_bytes, current_ms, current_signer)
                    && (!signed.note.is_empty() || !signed.tags.is_empty())
                {
                    if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                        cfg.note = signed.note_option();
                        cfg.tags = signed.tags.clone();
                        cfg.meta_updated_ms = signed.updated_ms;
                    }
                    changed = true;
                }
            }
            if changed {
                if let Some(config_path) = &self.config_path {
                    if let Err(error) = BraidConfig::upsert_synced_peer(config_path, &signed) {
                        tracing::warn!(peer = %existing_name, %error, "failed to persist synced peer update");
                    }
                }
                self.peer_announces.insert(peer_bytes, signed.clone());
                self.sync_generation += 1;
                self.broadcast_control(Some(sender), &ControlMessage::PeerAnnounce(signed))
                    .await;
            }
            return;
        }

        // Brand-new peer: enforce bounds and conflict checks.
        if self.peers.len() >= MAX_SYNCED_PEERS
            || self.peers.contains_key(&signed.name)
            || self.overlay_peers.contains_key(&signed.ip)
        {
            tracing::warn!(
                peer = sender,
                announced = %signed.name,
                ip = %signed.ip,
                "rejected conflicting or excess synced peer"
            );
            return;
        }

        let peer_cfg = PeerConfig {
            ip: signed.ip,
            pubkey: peer_key,
            static_direct: signed.static_direct.clone(),
            underlay: signed.underlay.clone(),
            note: signed.note_option(),
            tags: signed.tags.clone(),
            meta_updated_ms: signed.updated_ms,
        };
        if let Some(config_path) = &self.config_path {
            if let Err(error) = BraidConfig::upsert_synced_peer(config_path, &signed) {
                tracing::warn!(announced = %signed.name, %error, "failed to persist newly synced peer");
            }
        }
        self.config
            .peers
            .insert(signed.name.clone(), peer_cfg.clone());
        self.register_peer_runtime(signed.name.clone(), &peer_cfg, now);
        self.peer_announces.insert(peer_bytes, signed.clone());
        self.sync_generation += 1;
        tracing::info!(
            introducer = sender,
            new_peer = %signed.name,
            ip = %signed.ip,
            "hot-added peer via encrypted mesh sync"
        );
        self.broadcast_control(Some(sender), &ControlMessage::PeerAnnounce(signed))
            .await;
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Status(reply) => {
                let peers = self
                    .peers
                    .iter()
                    .map(|(name, peer)| {
                        let cfg = self.config.peers.get(name);
                        (
                            name.clone(),
                            PeerStatus {
                                ip: peer.ip,
                                note: cfg.and_then(|c| c.note.clone()),
                                tags: cfg.map(|c| c.tags.clone()).unwrap_or_default(),
                                meta_updated_ms: cfg.map(|c| c.meta_updated_ms).unwrap_or(0),
                                can_exit: peer.exit_cap.as_ref().is_some_and(|cap| cap.advertise),
                                exit_proxy_port: peer
                                    .exit_cap
                                    .as_ref()
                                    .map_or_else(default_exit_proxy_port, |cap| {
                                        cap.exit_proxy_port
                                    }),
                                exit_cap_updated_ms: peer
                                    .exit_cap
                                    .as_ref()
                                    .map_or(0, |cap| cap.updated_ms),
                                session_ids: peer.crypto.session_ids(),
                                links: self.router.links(name),
                            },
                        )
                    })
                    .collect();
                let _ = reply.send(EngineStatus {
                    node: self.config.node.clone(),
                    overlay_ip: self.config.overlay.ip,
                    exit_node: self.exit_status(),
                    note: self.config.note.clone(),
                    tags: self.config.tags.clone(),
                    meta_updated_ms: self.config.meta_updated_ms,
                    peers,
                    lazy: (self.config.lazy.mode != LazyMode::Off).then(|| self.lazy.snapshot()),
                });
            }
            Command::UpdateExitNode(cfg, reply) => {
                let result = self.update_exit_node(cfg).await;
                let _ = reply.send(result);
            }
            Command::Events(limit, reply) => {
                let _ = reply.send(self.router.events(limit));
            }
            Command::Components(reply) => {
                let mut components = Vec::new();
                if self.direct.is_some() {
                    components.push(ComponentStatus {
                        driver: DriverKind::Direct,
                        binary: None,
                        direct_addr: self.direct_addr,
                        sidecar: None,
                        state: DriverLifecycle::Running,
                        rss_bytes: None,
                        pinned_by: Vec::new(),
                    });
                }
                for (&driver, options) in &self.sidecar_options {
                    let mut state = DriverLifecycle::Sleeping;
                    let sidecar = self.sidecars.get(&driver).map(|sidecar| {
                        let mut snapshot = sidecar.supervisor.snapshot();
                        snapshot.key_expiry = self.expiries.get(&driver).cloned().flatten();
                        state = if sidecar.stopping.is_some() {
                            DriverLifecycle::Stopping
                        } else if snapshot.start.is_some() {
                            DriverLifecycle::Running
                        } else {
                            DriverLifecycle::Starting
                        };
                        snapshot
                    });
                    components.push(ComponentStatus {
                        driver,
                        binary: Some(options.binary.clone()),
                        direct_addr: None,
                        rss_bytes: sidecar
                            .as_ref()
                            .and_then(|snapshot| snapshot.pid)
                            .and_then(process_rss),
                        sidecar,
                        state,
                        pinned_by: self.pinned_by.get(&driver).cloned().unwrap_or_default(),
                    });
                }
                let _ = reply.send(components);
            }
            Command::Ping(name, reply) => self.start_ping(name, reply, Instant::now()).await,
            Command::UpdateNodeMeta {
                name,
                note,
                tags,
                reply,
            } => {
                let result = self.handle_local_meta_update(name, note, tags).await;
                let _ = reply.send(result);
            }
            Command::HotAddPeer { name, peer, reply } => {
                let result = self
                    .handle_local_hot_add_peer(name, *peer, Instant::now())
                    .await;
                let _ = reply.send(result);
            }
            Command::ProbeAll(reply) => {
                let _ = reply.send(self.lazy.trigger_probe_all());
            }
            Command::Wake(driver, reply) => {
                let _ = reply.send(self.lazy.wake_driver(driver));
            }
            Command::Sleep(driver, reply) => {
                let _ = reply.send(self.lazy.sleep_driver(driver));
            }
        }
    }

    fn exit_status(&self) -> ExitNodeStatus {
        ExitNodeStatus {
            config: self.config.exit_node.clone(),
            os_route_active: self.exit_routes.os_route_active,
            os_route_error: self.exit_routes.os_route_error.clone(),
            proxy_active: self.exit_proxies.server.is_some()
                || self
                    .exit_proxies
                    .forwarder
                    .as_ref()
                    .is_some_and(|f| f.target.borrow().is_some()),
            local_proxy_bound: self
                .exit_proxies
                .forwarder
                .as_ref()
                .map(|f| f.listener.local_addr()),
            proxy_error: self.exit_proxies.error.clone(),
        }
    }

    fn exit_proxy_target(&self) -> Option<SocketAddr> {
        let peer = self.peers.get(self.config.exit_node.use_node.as_ref()?)?;
        let cap = peer.exit_cap.as_ref()?;
        cap.advertise
            .then(|| SocketAddr::from((peer.ip, cap.exit_proxy_port)))
    }

    fn update_proxy_target(&self) {
        if let Some(forwarder) = &self.exit_proxies.forwarder {
            forwarder.target.send_replace(self.exit_proxy_target());
        }
    }

    async fn reconcile_exit_proxies(&mut self) {
        let cfg = &self.config.exit_node;
        let server = cfg
            .advertise
            .then(|| SocketAddr::from((self.config.overlay.ip, cfg.exit_proxy_port)));
        let listen = cfg.use_node.as_ref().and(cfg.local_proxy_listen);
        let target = self.exit_proxy_target();
        let result = self
            .exit_proxies
            .reconcile(server, self.config.overlay.cidr, listen, target)
            .await;
        let error = result.err().map(|e| format!("{e:#}"));
        if error != self.exit_proxies.error {
            if let Some(message) = error.as_deref() {
                tracing::warn!(%message, "exit proxy unavailable");
            }
            self.exit_proxies.error = error;
        }
    }

    async fn reconcile_exit_node(&mut self) {
        self.exit_routes.reconcile(
            &self.config.exit_node,
            self.config.overlay.cidr,
            &self.direct_ips,
        );
        self.reconcile_exit_proxies().await;
    }

    async fn update_exit_node(&mut self, cfg: ExitNodeConfig) -> Result<ExitNodeStatus> {
        cfg.validate(&self.config)?;
        let changed = cfg.advertise != self.local_exit_cap.advertise
            || cfg.exit_proxy_port != self.local_exit_cap.exit_proxy_port;
        if changed {
            self.local_exit_cap = SignedExitCap::sign(
                &self.identity,
                cfg.advertise,
                cfg.exit_proxy_port,
                unix_time_ms().max(self.local_exit_cap.updated_ms.saturating_add(1)),
            )?;
        }
        self.config.exit_node = cfg;
        self.reconcile_exit_node().await;
        if changed {
            self.sync_generation += 1;
            self.broadcast_control(None, &ControlMessage::ExitCap(self.local_exit_cap.clone()))
                .await;
        }
        Ok(self.exit_status())
    }

    async fn handle_local_meta_update(
        &mut self,
        name: String,
        note: Option<String>,
        tags: Vec<String>,
    ) -> Result<NodeMetaSnapshot> {
        let (clean_note, clean_tags) = normalize_meta(note.as_deref(), &tags)?;
        let (target_key, prev_ms) = if name == self.config.node {
            (self.identity.public_key(), self.config.meta_updated_ms)
        } else {
            let peer = self
                .config
                .peers
                .get(&name)
                .ok_or_else(|| anyhow::anyhow!("unknown node {name}"))?;
            (peer.pubkey, peer.meta_updated_ms)
        };
        let updated_ms = unix_time_ms().max(prev_ms.saturating_add(1));
        let signed = SignedMeta::sign(
            &self.identity,
            target_key,
            clean_note.as_deref(),
            &clean_tags,
            updated_ms,
        )?;
        if let Some(config_path) = &self.config_path {
            BraidConfig::apply_node_meta(
                config_path,
                &name,
                clean_note.as_deref(),
                &clean_tags,
                updated_ms,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        if name == self.config.node {
            self.config.note = clean_note.clone();
            self.config.tags = clean_tags.clone();
            self.config.meta_updated_ms = updated_ms;
        } else if let Some(peer) = self.config.peers.get_mut(&name) {
            peer.note = clean_note.clone();
            peer.tags = clean_tags.clone();
            peer.meta_updated_ms = updated_ms;
        }
        let target_bytes = target_key.to_bytes();
        self.meta_records.insert(target_bytes, signed.clone());
        self.meta_signers
            .insert(target_bytes, self.identity.public_key().to_bytes());
        self.sync_generation += 1;

        if self.config.mesh.sync_metadata {
            self.broadcast_control(None, &ControlMessage::MetaUpdate(signed))
                .await;
        }
        let _ = format_public_key(&target_key);
        Ok(NodeMetaSnapshot {
            node: name,
            note: clean_note,
            tags: clean_tags,
            meta_updated_ms: updated_ms,
        })
    }

    async fn handle_local_hot_add_peer(
        &mut self,
        name: String,
        peer: PeerConfig,
        now: Instant,
    ) -> Result<()> {
        ensure!(
            valid_node_name(&name) && !name.eq_ignore_ascii_case(&self.config.node),
            "invalid node name {name:?}"
        );
        ensure!(
            self.config.overlay.cidr.contains(&peer.ip) && peer.ip != self.config.overlay.ip,
            "peer overlay IP {} is invalid for {}",
            peer.ip,
            self.config.overlay.cidr
        );
        ensure!(
            peer.pubkey != self.identity.public_key(),
            "peer shares the local node's public key"
        );
        let pbytes = peer.pubkey.to_bytes();
        if let Some(existing_name) = self.public_peers.get(&pbytes).cloned() {
            // Already known: merge any newly added static endpoints.
            for &addr in &peer.static_direct {
                self.attach_peer_endpoint(&existing_name, DriverKind::Direct, addr, now);
                if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                    if !cfg.static_direct.contains(&addr) {
                        cfg.static_direct.push(addr);
                    }
                }
            }
            for (&driver, addrs) in &peer.underlay {
                for &addr in addrs {
                    self.attach_peer_endpoint(&existing_name, driver, addr, now);
                    if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                        let list = cfg.underlay.entry(driver).or_default();
                        if !list.contains(&addr) {
                            list.push(addr);
                        }
                    }
                }
            }
        } else {
            ensure!(
                !self.peers.contains_key(&name),
                "a different node named {name:?} already exists"
            );
            ensure!(
                !self.overlay_peers.contains_key(&peer.ip),
                "overlay IP {} is already assigned",
                peer.ip
            );
            self.config.peers.insert(name.clone(), peer.clone());
            self.register_peer_runtime(name.clone(), &peer, now);
        }
        if let Some(announce) = self.build_signed_peer(&name) {
            self.peer_announces.insert(pbytes, announce.clone());
            self.sync_generation += 1;
            if self.config.mesh.sync_peers {
                self.broadcast_control(Some(&name), &ControlMessage::PeerAnnounce(announce))
                    .await;
            }
        }
        Ok(())
    }

    async fn start_ping(
        &mut self,
        name: String,
        reply: oneshot::Sender<Result<PingRound>>,
        now: Instant,
    ) {
        let Some(peer) = self.peers.get(&name) else {
            let _ = reply.send(Err(anyhow::anyhow!("unknown peer {name}")));
            return;
        };
        let paths = peer.paths.clone();
        let sleeping: BTreeSet<_> = self
            .router
            .links(&name)
            .into_iter()
            .filter(|link| link.state == LinkState::Sleeping)
            .map(|link| link.id)
            .collect();
        let mut pending = PendingPing {
            peer: name.clone(),
            started: now,
            awaiting: HashMap::new(),
            result: PingRound {
                links: paths.keys().map(|name| (name.clone(), None)).collect(),
                fused_ms: None,
            },
            reply,
        };
        for (link, path) in &paths {
            if sleeping.contains(link) {
                continue;
            }
            if let Some((sequence, frame)) = self.admin_probe(&name, now) {
                pending.awaiting.insert(sequence, Some(link.clone()));
                self.send(*path, &frame).await;
            }
        }
        let fused = self.router.plan(&name, PacketClass::Icmp, 0, now);
        if !fused.is_empty() {
            if let Some((sequence, frame)) = self.admin_probe(&name, now) {
                pending.awaiting.insert(sequence, None);
                for link in fused {
                    self.send(paths[&link], &frame).await;
                }
            }
        }
        self.pings.push(pending);
        self.complete_pings(Instant::now());
    }

    fn admin_probe(&mut self, peer: &str, now: Instant) -> Option<(u64, Vec<u8>)> {
        let sequence = self.next_ping_seq;
        self.next_ping_seq = sequence.wrapping_add(1) | ADMIN_PROBE_BIT;
        let payload = self.probe_payload(sequence, now).encode();
        self.encrypt(peer, FrameType::ProbeReq, &payload)
            .map(|frame| (sequence, frame))
    }

    fn probe_payload(&self, sequence: u64, now: Instant) -> ProbePayload {
        ProbePayload {
            probe_seq: sequence,
            sent_time_us: (now - self.started).as_micros() as u64,
        }
    }

    fn ping_ack(&mut self, peer: &str, link: &str, payload: ProbePayload, now: Instant) {
        for pending in self.pings.iter_mut().filter(|pending| pending.peer == peer) {
            let Some(expected_link) = pending.awaiting.get(&payload.probe_seq) else {
                continue;
            };
            if expected_link
                .as_deref()
                .is_some_and(|expected| expected != link)
                || payload.sent_time_us != (pending.started - self.started).as_micros() as u64
            {
                continue;
            }
            let rtt = (now - pending.started).as_secs_f64() * 1000.0;
            match expected_link {
                Some(link) => {
                    pending.result.links.insert(link.clone(), Some(rtt));
                }
                None => pending.result.fused_ms = Some(rtt),
            }
            pending.awaiting.remove(&payload.probe_seq);
            break;
        }
        self.complete_pings(now);
    }

    fn complete_pings(&mut self, now: Instant) {
        let mut index = 0;
        while index < self.pings.len() {
            let pending = &self.pings[index];
            if pending.awaiting.is_empty()
                || now - pending.started >= PING_TIMEOUT
                || pending.reply.is_closed()
            {
                let pending = self.pings.swap_remove(index);
                let _ = pending.reply.send(Ok(pending.result));
            } else {
                index += 1;
            }
        }
    }
}

fn default_exit_proxy_port() -> u16 {
    DEFAULT_EXIT_PROXY_PORT
}

fn is_private_lan(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private() || (a == 100 && (64..=127).contains(&b))
}

fn valid_exit_destination(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_link_local()
}

#[cfg(target_os = "linux")]
fn process_rss(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let mut fields = value.split_whitespace();
    let kib: u64 = fields.next()?.parse().ok()?;
    (fields.next()? == "kB").then(|| kib.saturating_mul(1024))
}

#[cfg(windows)]
fn process_rss(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: OpenProcess returns an owned handle on success.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    // SAFETY: The non-null handle came from OpenProcess and has no other owner.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    // SAFETY: The process handle is live, and counters is writable for cb bytes.
    let ok =
        unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), &mut counters, counters.cb) };
    (ok != 0).then_some(counters.WorkingSetSize as u64)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn process_rss(_: u32) -> Option<u64> {
    None
}

fn remote_path(peers: &BTreeMap<String, Peer>, peer: &str, link: &str) -> Path {
    peers[peer].paths[link]
}

async fn read_device(
    device: Arc<dyn PacketDevice>,
    input: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    let mut buffer = vec![0; usize::from(device.mtu()) + 1];
    loop {
        let message = tokio::select! {
            _ = stop.changed() => return,
            result = device.read_packet(&mut buffer) => match result {
                Ok(0) => Input::DeviceError(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
                Ok(n) => Input::Packet(buffer[..n].to_vec()),
                Err(error) => Input::DeviceError(error),
            },
        };
        let failed = matches!(message, Input::DeviceError(_));
        if input.send(message).await.is_err() || failed {
            return;
        }
    }
}

async fn write_device(
    device: Arc<dyn PacketDevice>,
    mut packets: mpsc::Receiver<Vec<u8>>,
    input: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let packet = tokio::select! {
            _ = stop.changed() => return,
            Some(packet) = packets.recv() => packet,
            else => return,
        };
        let result = tokio::select! {
            _ = stop.changed() => return,
            result = device.write_packet(&packet) => result,
        };
        if let Err(error) = result {
            let _ = input.send(Input::DeviceError(error)).await;
            return;
        }
    }
}

async fn read_direct(
    transport: Arc<DirectTransport>,
    input: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    let mut buffer = [0; 2048];
    loop {
        let result = tokio::select! {
            _ = stop.changed() => return,
            result = transport.recv_from(&mut buffer) => result,
        };
        match result {
            Ok((size, addr)) => {
                let path = Path {
                    driver: DriverKind::Direct,
                    addr,
                };
                if input
                    .send(Input::Underlay(path, 0, buffer[..size].to_vec()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Err(error) => {
                tracing::debug!(%error, "direct UDP receive failed");
                tokio::time::sleep(TICK).await;
            }
        }
    }
}

#[derive(Clone)]
struct SidecarEvents {
    driver: DriverKind,
    generation: u64,
    input: mpsc::Sender<Input>,
}

impl SidecarEvents {
    async fn send(&self, message: SidecarInput) -> Result<(), mpsc::error::SendError<Input>> {
        self.input
            .send(Input::Sidecar(self.driver, self.generation, message))
            .await
    }
}

async fn read_sidecar(
    supervisor: Arc<SidecarSupervisor>,
    events: SidecarEvents,
    mut stop: watch::Receiver<bool>,
) {
    let driver = events.driver;
    loop {
        let message = tokio::select! {
            _ = stop.changed() => return,
            result = supervisor.recv() => match result {
                Ok(packet) => Some(SidecarInput::Underlay(packet.peer_addr, packet.flags, packet.payload)),
                Err(error) => {
                    tracing::debug!(%driver, %error, "sidecar receive failed");
                    tokio::time::sleep(TICK).await;
                    None
                }
            },
            notification = supervisor.recv_notification() => {
                let Some(notification) = notification else { return };
                match notification.method {
                    NotificationMethod::Event(event) => {
                        let online = match event.kind {
                            EventKind::Offline => Some(false),
                            EventKind::Ready | EventKind::Online => Some(true),
                            _ => None,
                        };
                        if let Some(online) = online {
                            if events.send(SidecarInput::Online(online)).await.is_err() {
                                return;
                            }
                        }
                        Some(SidecarInput::Peers(event.peers))
                    }
                    NotificationMethod::Log(log) => {
                        tracing::debug!(%driver, level = log.level, "{}", log.message);
                        None
                    }
                }
            }
        };
        if let Some(message) = message {
            if events.send(message).await.is_err() {
                return;
            }
        }
    }
}

async fn poll_sidecar(
    supervisor: Arc<SidecarSupervisor>,
    events: SidecarEvents,
    mut stop: watch::Receiver<bool>,
) {
    let mut timer = tokio::time::interval(Duration::from_secs(2));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            _ = timer.tick() => {}
        }
        let poll = async {
            if let Ok(status) = supervisor.status().await {
                events.send(SidecarInput::Expiry(status.key_expiry)).await?;
                events.send(SidecarInput::Online(status.online)).await?;
                if status.online {
                    if let Ok(peers) = supervisor.peers().await {
                        events.send(SidecarInput::Peers(peers.peers)).await?;
                    }
                }
            }
            Ok::<_, mpsc::error::SendError<Input>>(())
        };
        tokio::select! {
            _ = stop.changed() => return,
            result = poll => if result.is_err() { return; },
        }
    }
}
