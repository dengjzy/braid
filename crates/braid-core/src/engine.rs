//! Coordinates packet I/O, authenticated peer sessions, and per-link routing.

mod backlog;
mod bridge;
mod channel;
#[cfg(target_os="linux")]
mod interfaces;
mod lan;
mod membership;
mod nat;
mod updates;
pub use channel::ChannelStats;
use channel::{Channel, Event as ChannelEvent};

pub use updates::{ApplyUpdateResult, AvailableRelease, ComponentUpdateStatus, UpdatesStatus};
use updates::{ReleaseDiscovery, UpdateManager, UpdateRequest};

use crate::config::{
    valid_node_name, BraidConfig, DriverKind, ExitMode, ExitNodeConfig, LazyMode, PeerConfig,
    UpdateConfig, DEFAULT_EXIT_PROXY_PORT, MAX_SYNCED_STATIC_DIRECT, MAX_SYNCED_UNDERLAY,
};
use crate::crypto::{unix_time_ms, PeerCrypto};
use crate::diagnostics::{Event as LogEvent, Log};
use crate::exit_node::ExitRouteManager;
use crate::exit_proxy::{ExitProxyServer, LocalExitForwarder};
use crate::identity::{format_public_key, Identity};
use crate::lazy::{
    wake_window, DriverInput, DriverLifecycle, LazyController, LazySnapshot, PeerInput,
};
use crate::link_router::{
    LinkAction, LinkRouter, LinkState, LinkStatus, RouteExplanation, RouterEvent,
};
use crate::sync::{
    is_meta_newer, normalize_meta, ControlMessage, ReleaseOffer, SignedExitCap, SignedMeta,
    SignedPeer, MAX_SYNCED_PEERS,
};
use crate::transport::{DirectTransport, ChannelOptions, ChannelSnapshot};
use crate::tun::{clamp_packet_mss, PacketDevice};
use crate::update::ComponentKind;
use anyhow::{ensure, Context, Result};
use braid_proto::channel::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK};
use braid_proto::control::{ControlMessage as LazyControlMessage, CONTROL_VERSION};
use braid_proto::packet::{classify_ipv4_packet, Ipv4Summary, PacketClass};
use braid_proto::rpc::{PathKind, PeerEndpoint};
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
pub(crate) const MAX_PATHS_PER_PEER: usize = 16;
const MAX_REMEMBERED_IPS: usize = 256;

const TICK: Duration = Duration::from_millis(25);
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const EXIT_CHECK_INTERVAL: Duration = Duration::from_secs(3);
const SYNC_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const SYNC_RETRY_COOLDOWN: Duration = Duration::from_millis(500);
const SYNC_REQ_COOLDOWN: Duration = Duration::from_secs(2);
const ADMIN_PROBE_BIT: u64 = 1 << 63;
const QUEUE_CAPACITY: usize = 256;

#[derive(Default)]
pub struct EngineOptions {
    /// OS interface managed by the packet device, absent for in-memory devices.
    pub tun_name: Option<String>,
    /// Configuration for enabled channel libraries.
    pub libraries: BTreeMap<DriverKind, ChannelOptions>,
    /// Optional path to `braid.yaml` so synced notes/tags and peers persist automatically.
    pub config_path: Option<PathBuf>,
    /// Root for release artifacts, installed component state and default binary paths.
    pub base_dir: Option<PathBuf>,
    /// Loopback-only listener override for an in-memory test mesh.
    pub update_bind_addr: Option<SocketAddr>,
}

impl EngineOptions {
    /// Resolve credentials and state relative to the configuration directory.
    pub fn from_config(config: &BraidConfig, base: &FsPath) -> Result<Self> {
        config.drivers.validate_embedded()?;
        let mut options = Self {
            base_dir: Some(base.to_path_buf()),
            ..Self::default()
        };
        for (driver, sidecar) in config.drivers.enabled_libraries() {
            options.libraries.insert(
                driver,
                ChannelOptions {
                    sha256: sidecar.sha256.clone(),
                    node_name: config.node.clone(),
                    state_dir: base.join("state").join(driver.as_str()),
                    listen_port: sidecar.listen_port,
                    driver_config: config.drivers.driver_options(driver, base)?,
                },
            );
        }
        Ok(options)
    }

    fn prepare(&mut self, config: &BraidConfig) -> Result<()> {
        // Programmatic callers must not silently omit a configured channel
        // or enable an unconfigured one via stale options.

        for (driver, _) in config.drivers.enabled_libraries() {
            ensure!(
                self.libraries.contains_key(&driver),
                "missing {driver} settings. Resolve the node with EngineOptions::from_config"
            );
        }
        for (&driver, options) in &mut self.libraries {
            ensure!(
                driver != DriverKind::Direct,
                "Direct uses its own UDP transport"
            );

            {
                ensure!(
                    config
                        .drivers
                        .enabled_libraries()
                        .any(|(enabled, _)| enabled == driver),
                    "unexpected settings for disabled channel {driver}"
                );
                ensure!(
                    options.sha256.is_none(),
                    crate::config::IncompatiblePin(driver)
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EngineStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun_mapped: Option<bool>,
    /// PID and resident memory refer to this node process as a whole.
    #[serde(default)]
    pub embedded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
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
    /// System interface, absent when running without an OS TUN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tun_name: Option<String>,
    pub os_route_active: bool,
    pub os_route_error: Option<String>,
    /// Server listening, or a local forwarder with a reachable, advertising peer.
    /// This does not establish an end-to-end connection to an upstream service.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<RouteExplanation>,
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
    /// Paths (or "fused") for which no probe was sent. Other null samples timed out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ComponentStatus {
    #[serde(default)]
    pub embedded: bool,
    #[serde(default)]
    pub mock_loopback: bool,
    /// Non-secret state description from the in-process SDK, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub restart_required: bool,
    #[serde(default)]
    pub peer_count: usize,
    #[serde(default)]
    pub stats: ChannelStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub driver: DriverKind,
    pub binary: Option<PathBuf>,
    pub direct_addr: Option<SocketAddr>,
    pub sidecar: Option<ChannelSnapshot>,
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
    pub(crate) log: Log,
    pub(crate) public_key: [u8; 32],
    pub(crate) direct_addr: Option<SocketAddr>,
    shutdown: watch::Sender<bool>,
    commands: mpsc::Sender<Command>,
    updates: mpsc::Sender<UpdateRequest>,
}

impl EngineHandle {
    /// Stop packet I/O and wait until the actor has torn down its routes and listeners.
    pub async fn shutdown(&self) -> Result<()> {
        self.shutdown.send_replace(true);
        self.commands.closed().await;
        Ok(())
    }

    /// Authorized local administration. Never exposed through the read-only API.
    pub async fn membership(&self, params: serde_json::Value) -> Result<serde_json::Value> {
        self.request(|reply| Command::Membership(params, reply)).await?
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

    pub async fn updates_status(&self) -> Result<UpdatesStatus> {
        self.update_request(UpdateRequest::Status).await
    }

    pub async fn update_config(&self, cfg: UpdateConfig) -> Result<UpdatesStatus> {
        self.update_request(|reply| UpdateRequest::Configure(cfg, reply))
            .await
    }

    pub async fn scan_updates(&self) -> Result<UpdatesStatus> {
        self.update_request(UpdateRequest::Scan).await
    }

    pub async fn apply_update(
        &self,
        component: ComponentKind,
        sha256: Option<String>,
        config_path: Option<PathBuf>,
        core_exe_override: Option<PathBuf>,
    ) -> Result<ApplyUpdateResult> {
        component.require_independent_update()?;
        self.update_request(|reply| UpdateRequest::Apply {
            component,
            sha256,
            config_path,
            core_exe_override,
            reply,
        })
        .await
    }

    async fn update_request<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> UpdateRequest,
    ) -> Result<T> {
        let (reply, response) = oneshot::channel();
        self.updates
            .send(build(reply))
            .await
            .map_err(|_| anyhow::anyhow!("update manager stopped"))?;
        response
            .await
            .context("update manager closed the request")?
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

    pub(crate) async fn accept_mobile(
        &self,
        path: std::path::PathBuf,
        card: String,
        remote: Option<crate::pairing::Remote>,
    ) -> Result<()> {
        self.request(|reply| Command::AcceptMobile {
            path,
            card,
            remote,
            reply,
        })
        .await?
    }

    pub async fn network_changed(&self) -> Result<()> {
        self.request(Command::NetworkChanged).await?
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
    update_task: Option<JoinHandle<()>>,
}

impl BraidEngine {
    pub async fn start(
        config: BraidConfig,
        identity: Identity,
        device: Arc<dyn PacketDevice>,
        mut options: EngineOptions,
    ) -> Result<Self> {
        config.validate()?;
        if let Some(roster) = config.membership.as_ref().filter(|r| !r.closed) {
            ensure!(roster.by_name(&config.node).is_some_and(|m| m.public_key == identity.public_key_string()),
                "local identity does not match the managed network");
        }
        options.prepare(&config)?;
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

        let local_exit_cap = SignedExitCap::sign(
            &identity,
            config.exit_node.advertise,
            config.exit_node.exit_proxy_port,
            unix_time_ms(),
        )?;
        let started = Instant::now();
        let lazy = LazyController::new(
            config.lazy.clone(),
            options.libraries.keys().copied().collect(),
            Vec::new(),
            started,
        );
        let (update_tx, update_rx) = mpsc::channel(64);
        let log_base = options.base_dir.as_deref()
            .or_else(|| options.config_path.as_deref()?.parent());
        let handle = EngineHandle {
            log: Log::open(log_base, &config.logging),
            public_key: identity.public_key().to_bytes(),
            direct_addr,
            commands: command_tx,
            shutdown,
            updates: update_tx,
        };
        let updater = UpdateManager::new(&config, &options, handle.clone())?;
        let mut channels: BTreeMap<_, _> = options
            .libraries
            .into_iter()
            .map(|(driver, settings)| {
                (
                    driver,
                    Channel::new(
                        driver,
                        Some(settings),
                        None,
                        config.lazy.mode == LazyMode::Off,
                    ),
                )
            })
            .collect();
        if let Some(addr) = direct_addr {
            channels.insert(
                DriverKind::Direct,
                Channel::new(DriverKind::Direct, None, Some(addr), true),
            );
        }
        let mut actor = EngineActor {
            bridge: None,
            pools: HashMap::new(),
            mailboxes: HashMap::new(),
            destinations: HashMap::new(),
            nat: direct_addr.and_then(|_| nat::Nat::configured(&config.drivers.direct)),
            #[cfg(target_os="linux")]
            interfaces: interfaces::Interfaces::new(direct.as_ref()),
            lan: direct_addr.and_then(|a| lan::Discovery::open(a).ok()),
            exit_routes: ExitRouteManager::new(options.tun_name, direct.clone()),
            _device: device.clone(),
            release_discovery: updater.discovery.clone(),
            local_offers: Vec::new(),

            local_exit_cap,
            exit_proxies: ExitProxies::default(),
            underlay_ips: BTreeSet::new(),
            direct_ips: BTreeSet::new(),
            backlog: backlog::Backlog::default(),
            tailscale_passive_until: Instant::now(),
            next_exit_check: Instant::now() + EXIT_CHECK_INTERVAL,
            router: LinkRouter::new(
                config.routing.hysteresis,
                config.routing.dup_rate_limit_bytes_per_sec as usize,
                Duration::from_millis(config.routing.dup_max_rtt_diff_ms),
            ).fast_direct(config.lazy.mode == LazyMode::Off),
            config_path: options.config_path,
            config,
            identity,
            peers: BTreeMap::new(),
            overlay_peers: HashMap::new(),
            public_peers: HashMap::new(),
            channels,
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
            membership: Default::default(),
            next_sync_check: Instant::now() + SYNC_CHECK_INTERVAL,
        };
        actor.router.log = handle.log.clone();
        for channel in actor.channels.values_mut() {
            channel.log = handle.log.clone();
        }
        // Bind Direct before making the address public. Library login and packet
        // I/O each run independently of the actor from this point on.
        for channel in actor.channels.values_mut().filter(|c| c.desired) {
            if let Err(error) = channel.start(&input_tx, direct.clone()).await {
                let _ = actor.stop_channels().await;
                return Err(error);
            }
        }
        drop(direct);
        actor.configure_peers();
        let routes = actor
            .config
            .drivers
            .direct
            .relays()
            .cloned()
            .collect::<Vec<_>>();
        let startup = (|| -> Result<()> {
            if actor.config.drivers.direct.enabled && !routes.is_empty() {
                for route in routes {
                    actor.start_derp(route)?;
                }
            } else if let Some(file) = std::env::var_os("BRAID_RELAY_FILE") {
                actor.start_bridge(serde_json::from_slice(&std::fs::read(file)?)?)?;
            }
            Ok(())
        })();
        if let Err(error) = startup {
            let _ = actor.stop_channels().await;
            return Err(error);
        }
        actor.init_sync_records();
        actor.reconcile_exit_node().await;
        let exit_status = actor.exit_status();
        handle.log.record(LogEvent::EngineStarted);
        if exit_status.os_route_error.is_some() || exit_status.proxy_error.is_some() {
            handle.log.record(LogEvent::ExitFailed);
        }
        tracing::info!(
            node = %actor.config.node,
            overlay_ip = %actor.config.overlay.ip,
            peers = actor.peers.len(),
            lazy = ?actor.config.lazy.mode,
            exit_advertise = actor.config.exit_node.advertise,
            exit_use = ?actor.config.exit_node.use_node,
            exit_os_route_active = exit_status.os_route_active,
            exit_proxy_active = exit_status.proxy_active,
            "braid engine started"
        );

        let tasks = vec![
            tokio::spawn(read_device(device.clone(), input_tx.clone(), stop.clone())),
            tokio::spawn(write_device(device, tun_rx, input_tx.clone(), stop.clone())),
        ];
        let update_task = tokio::spawn(updater.run(update_rx, stop.clone()));
        let actor = tokio::spawn(actor.run(input, commands, stop));
        Ok(Self {
            handle,
            update_task: Some(update_task),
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
        let result = match &mut self.actor {
            Some(actor) => actor.await.context("engine actor failed"),
            None => Ok(Ok(())),
        };
        self.actor = None;
        self.handle.shutdown.send_replace(true);
        if let Some(task) = &mut self.update_task {
            task.await.context("update manager failed")?;
            self.update_task = None;
        }
        result?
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
        // The detached actor observes shutdown and closes its channels and
        // route guards. Aborting it would skip asynchronous bridge teardown.
    }
}

enum Command {
    PublishReleases {
        offers: Vec<ReleaseOffer>,
        force: bool,
        request_sync: bool,
        reply: oneshot::Sender<()>,
    },

    Membership(serde_json::Value, oneshot::Sender<Result<serde_json::Value>>),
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
    AcceptMobile {
        path: std::path::PathBuf,
        card: String,
        remote: Option<crate::pairing::Remote>,
        reply: oneshot::Sender<Result<()>>,
    },
    NetworkChanged(oneshot::Sender<Result<()>>),
    ProbeAll(oneshot::Sender<Result<()>>),
    Wake(DriverKind, oneshot::Sender<Result<()>>),
    Sleep(DriverKind, oneshot::Sender<Result<()>>),
}

pub(crate) enum Input {
    Relay(Vec<u8>),
    Derp(SocketAddr, Vec<u8>),
    Packet(Vec<u8>),
    Channel(DriverKind, u64, ChannelEvent),
    DeviceError(std::io::Error),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Path {
    driver: DriverKind,
    addr: SocketAddr,
}

/// Count IPv4 and its mapped IPv6 representation as the same Direct endpoint.
pub(crate) fn canonical_direct(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => v6
            .ip()
            .to_ipv4_mapped()
            .map_or(addr, |ip| SocketAddr::from((ip, v6.port()))),
        _ => addr,
    }
}

impl Path {
    fn new(driver: DriverKind, addr: SocketAddr) -> Self {
        let addr = if driver == DriverKind::Direct {
            canonical_direct(addr)
        } else {
            addr
        };
        Self { driver, addr }
    }

    fn id(self) -> String {
        if self.driver == DriverKind::Direct
            && self.addr.port() == 0
            && self.addr.ip().is_loopback()
        {
            return "direct/tcp-relay".into();
        }
        format!("{}/{}", self.driver, self.addr)
    }
}

struct Peer {
    // The verified record is also the source of truth for status and full sync.
    exit_cap: Option<SignedExitCap>,
    ip: Ipv4Addr,
    crypto: PeerCrypto,
    paths: BTreeMap<String, Path>,
    // Lazy-only endpoints may change port on every wake. Retain the authenticated
    // session and sequence so an older in-flight probe cannot revert a move.
    lazy_endpoints: BTreeMap<String, (u32, u64)>,
    next_rekey_attempt: Instant,
    control_session: Option<u32>,
    sync: PeerSync,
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

struct PendingWakeAck {
    nonce: u64,
    expires: Instant,
}

#[derive(Default)]
struct PeerSync {
    generation: Option<u64>,
    retry_after: Option<Instant>,
    // The cooldown is per peer, including across reconnects.
    last_reply: Option<(u32, Instant)>,
    pending: Option<(u32, Path)>,
}

impl PeerSync {
    fn accept_request(&mut self, session: u32, path: Path, now: Instant) -> bool {
        if let Some((previous, until)) = self.last_reply {
            if now < until {
                // A restarted peer cannot have received the previous session's
                // reply. Keep only the latest authenticated return path.
                if previous != session {
                    self.pending = Some((session, path));
                    self.generation = None;
                    self.retry_after = Some(self.retry_after.map_or(until, |at| at.max(until)));
                }
                return false;
            }
        }
        self.pending = None;
        self.last_reply = Some((session, now + SYNC_REQ_COOLDOWN));
        true
    }

    fn retry_ready(&self, now: Instant) -> bool {
        self.retry_after.is_none_or(|at| now >= at)
    }
}

struct EngineActor {
    bridge: Option<bridge::Bridge>,
    pools: HashMap<String, bridge::Pool>,
    mailboxes: HashMap<String, Vec<SocketAddr>>,
    destinations: HashMap<SocketAddr, bridge::Destination>,
    nat: Option<nat::Nat>,
    #[cfg(target_os="linux")]
    interfaces: interfaces::Interfaces,
    lan: Option<lan::Discovery>,
    release_discovery: Arc<std::sync::Mutex<ReleaseDiscovery>>,
    local_offers: Vec<ReleaseOffer>,

    exit_routes: ExitRouteManager,
    // Keep the TUN alive through route cleanup, even if the packet I/O tasks stop first.
    _device: Arc<dyn PacketDevice>,
    exit_proxies: ExitProxies,
    local_exit_cap: SignedExitCap,
    backlog: backlog::Backlog,
    tailscale_passive_until: Instant,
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
    channels: BTreeMap<DriverKind, Channel>,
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
    next_sync_check: Instant,
    membership: membership::State,
}

// Run allocator scans off the routing thread, once per batch of completed stops.
fn release_idle_pages() {
    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    tokio::task::spawn_blocking(|| {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            unsafe extern "C" {
                fn malloc_trim(pad: usize) -> std::ffi::c_int;
            }
            // SAFETY: glibc accepts zero padding and synchronizes its arenas.
            unsafe { malloc_trim(0) };
        }
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
            }
            // SAFETY: Darwin defines null as all zones and zero as no byte limit.
            unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
        }
    });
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
            // Local operator-configured underlay endpoints still participate in
            // exit-loop protection even when their optional channel is disabled.
            for (&driver, addresses) in &peer.underlay {
                for &addr in addresses {
                    if self.synced_endpoint_allowed(driver, addr) {
                        self.remember_underlay_ip(addr.ip());
                    }
                }
            }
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
                lazy_endpoints: BTreeMap::new(),
                next_rekey_attempt: now,
                control_session: None,
                sync: PeerSync::default(),
                primary: None,
                link_epoch: 0,
            },
        );
        if let Some(preference) = self.config.routing.prefer.get(&name) {
            self.router
                .set_preference(&name, preference.iter().map(ToString::to_string).collect());
        }
        // Take one usable address per channel per round. Old addresses on an
        // earlier channel must not crowd a later channel out of the path budget.
        let mut queues: Vec<_> = self
            .channels
            .keys()
            .map(|&driver| {
                let direct = (driver == DriverKind::Direct).then_some(&peer.static_direct);
                let addresses = direct
                    .into_iter()
                    .chain(peer.underlay.get(&driver))
                    .flatten();
                (driver, addresses)
            })
            .collect();
        while !queues.is_empty() {
            queues.retain_mut(|(driver, addresses)| {
                self.peers[&name].paths.len() < MAX_PATHS_PER_PEER
                    && addresses
                        .any(|&addr| self.attach_configured_endpoint(&name, *driver, addr, now))
            });
        }
        // Replay endpoints already discovered for this hostname.
        let cached: Vec<_> = self
            .channels
            .iter()
            .filter(|(_, channel)| !channel.endpoints.is_empty())
            .map(|(&driver, channel)| (driver, channel.endpoints.clone()))
            .collect();
        for (driver, endpoints) in cached {
            self.apply_channel_endpoints_for_peer(&name, driver, &endpoints, now);
        }
    }

    fn attach_configured_endpoint(
        &mut self,
        name: &str,
        driver: DriverKind,
        addr: SocketAddr,
        now: Instant,
    ) -> bool {
        // Never let a configured/synced endpoint impersonate the internal
        // bridge sentinel (127.0.0.1:0) or another port-0 placeholder.
        if addr.port() == 0 || (driver == DriverKind::Direct && addr == bridge::ADDR) {
            return false;
        }
        self.attach_peer_endpoint(name, driver, addr, now)
    }

    fn attach_peer_endpoint(
        &mut self,
        name: &str,
        driver: DriverKind,
        addr: SocketAddr,
        now: Instant,
    ) -> bool {
        if !self.attachable_endpoint(driver, addr) {
            return false;
        }
        if !self.channels.contains_key(&driver) {
            return false;
        }
        let path = Path::new(driver, addr);
        let link = self.path_id(&path);
        let class =
            crate::scoring::classify_path(driver, PathKind::Unknown, 0, self.direct_kind(path));
        let Some(remote) = self.peers.get_mut(name) else {
            return false;
        };
        if remote.paths.contains_key(&link) || remote.paths.len() >= MAX_PATHS_PER_PEER {
            return false;
        }
        // An explicit configuration or a signed peer record takes precedence.
        remote.lazy_endpoints.remove(&link);
        remote.paths.insert(link.clone(), path);
        self.router
            .add_link(name, &link, class.relay, class.tcp, now);
        self.update_channel_link(name, &link, driver, true, now);
        if self.probe_active.contains(&driver) {
            self.router.set_probe_active(name, &link, true, now);
        }
        self.remember_endpoint(path);
        true
    }

    fn attachable_endpoint(&self, driver: DriverKind, addr: SocketAddr) -> bool {
        let path = Path::new(driver, addr);
        let addr = path.addr;
        let internal = driver == DriverKind::Direct
            && (addr == bridge::ADDR || self.destinations.contains_key(&addr));
        if addr.port() == 0 && !internal {
            return false;
        }
        let allow_loopback = internal || self.config.drivers.direct.listen.ip().is_loopback();
        valid_endpoint_ip(addr.ip(), self.config.overlay.cidr, allow_loopback)
    }

    fn synced_endpoint_allowed(&self, driver: DriverKind, addr: SocketAddr) -> bool {
        if addr.port() == 0 || (driver == DriverKind::Direct && addr == bridge::ADDR) {
            return false;
        }
        let path = Path::new(driver, addr);
        let allow_loopback = self.config.drivers.direct.listen.ip().is_loopback();
        valid_endpoint_ip(path.addr.ip(), self.config.overlay.cidr, allow_loopback)
    }

    fn remember_underlay_ip(&mut self, ip: IpAddr) {
        let ip = match ip {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                Some(ip) => ip,
                None => return,
            },
        };
        if self.underlay_ips.len() < MAX_REMEMBERED_IPS || self.underlay_ips.contains(&ip) {
            self.underlay_ips.insert(ip);
        }
    }

    fn remember_endpoint(&mut self, path: Path) {
        self.remember_underlay_ip(path.addr.ip());
        let ip = match path.addr.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                Some(ip) => ip,
                None => return,
            },
        };
        if path.driver == DriverKind::Direct
            && (self.direct_ips.len() < MAX_REMEMBERED_IPS || self.direct_ips.contains(&ip))
        {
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
                    if path.addr.port() != 0 && !static_direct.contains(&path.addr) {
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
        // A membership-only announcement carries no metadata version, even
        // when the local address book has a private annotation for this peer.
        let (note, tags, updated_ms) = if self.config.mesh.sync_metadata {
            (
                cfg.note.as_deref(),
                cfg.tags.as_slice(),
                cfg.meta_updated_ms,
            )
        } else {
            (None, &[][..], 0)
        };
        SignedPeer::sign(
            &self.identity,
            name.to_owned(),
            cfg.ip,
            cfg.pubkey,
            static_direct,
            underlay,
            note,
            tags,
            updated_ms,
        )
        .ok()
    }

    fn mark_channel(&mut self, driver: DriverKind, now: Instant) {
        let channel = &self.channels[&driver];
        for (name, peer) in &self.peers {
            for (link, path) in &peer.paths {
                if path.driver != driver {
                    continue;
                }
                if channel.sleeping() {
                    self.router.mark_sleeping(name, link, now);
                } else {
                    self.router.mark_waking(name, link, now);
                    if channel.online {
                        self.router.mark_online(name, link, now);
                    } else {
                        self.router.mark_offline(name, link, now);
                    }
                    if self.probe_active.contains(&driver) {
                        self.router.set_probe_active(name, link, true, now);
                    }
                }
            }
        }
        self.update_proxy_target();
    }

    async fn maintain_channels(&mut self, now: Instant) {
        let mut changed = Vec::new();
        let mut released = false;
        for (&driver, channel) in &mut self.channels {
            let mut refresh = channel.reap(now).await;
            released |= refresh && !channel.desired && channel.state == DriverLifecycle::Sleeping;
            if !channel.desired && !channel.sleeping() {
                channel.stop(now);
                refresh = true;
            }
            if channel.needs_start(now) {
                if let Err(error) = channel.start(&self.input_tx, None).await {
                    channel.retry(error, now);
                }
                #[cfg(target_os="linux")]
                if driver == DriverKind::Direct {
                    self.interfaces.socket = channel.direct_socket.clone();
                }
                refresh = true;
            }
            if refresh {
                changed.push(driver);
            }
        }
        if released {
            release_idle_pages();
        }
        for driver in changed {
            self.mark_channel(driver, now);
        }
    }

    async fn stop_channels(&mut self) -> Result<()> {
        let now = Instant::now();
        for channel in self.channels.values_mut() {
            channel.stop(now);
        }
        let mut result = Ok(());
        for (&driver, channel) in &mut self.channels {
            if let Err(error) = channel.finish().await {
                tracing::error!(%driver, %error, "channel stop failed");
                result = Err(error.context(format!("stop {driver}")));
            }
        }
        result
    }

    async fn channel_event(&mut self, driver: DriverKind, generation: u64, event: ChannelEvent) {
        let Some(channel) = self
            .channels
            .get_mut(&driver)
            .filter(|c| c.accepts(generation))
        else {
            return;
        };
        let now = Instant::now();
        match event {
            ChannelEvent::Packet(packet) => {
                self.inbound(
                    Path::new(driver, packet.peer_addr),
                    packet.flags,
                    &packet.payload,
                    now,
                )
                .await;
            }

            ChannelEvent::Ready(start) => channel.ready(start),
            ChannelEvent::Status(status) => {
                let online = status.online;
                channel.status(status);
                self.channel_online(driver, online, now);
            }

            ChannelEvent::StatusUnavailable => {
                channel.status_unavailable();
                self.channel_online(driver, false, now);
            }

            ChannelEvent::Peers(peers) => self.channel_peers(driver, peers, now),
        }
    }

    async fn run(
        mut self,
        mut input: mpsc::Receiver<Input>,
        mut commands: mpsc::Receiver<Command>,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut timer = tokio::time::interval(TICK);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sample_timer = tokio::time::interval(Duration::from_secs(10));
        sample_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                _ = sample_timer.tick() => {
                    if self.router.log.sampling() {
                        for c in self.channels.values() {
                            self.router.log.sample(&c.component(Vec::new()));
                        }
                    }
                }
                _ = stop.changed() => break Ok(()),
                _ = timer.tick() => self.tick(Instant::now()).await,
                Some(command) = commands.recv() => self.command(command).await,
                Some(message) = input.recv() => match message {
                    Input::Derp(addr,b)=>self.inbound(Path::new(DriverKind::Direct,addr),FLAG_TCP_FALLBACK|FLAG_RELAY_PATH,&b,Instant::now()).await,
                    Input::Relay(b)=>self.inbound(Path::new(DriverKind::Direct,bridge::ADDR),FLAG_TCP_FALLBACK|FLAG_RELAY_PATH,&b,Instant::now()).await,
                    Input::Packet(packet) => self.outbound(packet, Instant::now()).await,
                    Input::Channel(driver, generation, event) => {
                        self.channel_event(driver, generation, event).await;
                    }
                    Input::DeviceError(error) => break Err(error).context("packet device I/O"),
                },
            }
        };
        self.exit_routes.disable();
        self.exit_proxies.stop().await;
        let result = result.and(self.stop_channels().await);
        self.router.log.record(if result.is_err() || self.exit_routes.os_route_error.is_some() {
            LogEvent::EngineFailed
        } else {
            LogEvent::EngineStopped
        });
        if let Some(error) = &self.exit_routes.os_route_error {
            return result.and(Err(anyhow::anyhow!("exit route cleanup: {error}")));
        }
        result
    }

    async fn tick(&mut self, now: Instant) {
        self.stun_tick(now);
        self.lan_tick(now).await;
        self.complete_pings(now);
        let local = self.identity.public_key().to_bytes();
        for action in self.router.tick(now) {
            // ts_tunnel 0.7 can deadlock on simultaneous initiation. Let the
            // elected peer start first, but keep a fallback for one-sided links.
            if now < self.tailscale_passive_until {
                let (peer, link) = match &action {
                    LinkAction::Handshake { peer, link } | LinkAction::Probe { peer, link, .. } => {
                        (peer, link)
                    }
                };
                if remote_path(&self.peers, peer, link).driver == DriverKind::Tailscale
                    && !glare_is_local_initiator(&local, &self.config.peers[peer].pubkey.to_bytes())
                {
                    continue;
                }
            }
            match action {
                LinkAction::Handshake { peer, link } => {
                    let remote = &mut self.peers.get_mut(&peer).expect("router peer");
                    if !remote.crypto.has_session() {
                        if let Some(frame) =
                            remote
                                .crypto
                                .begin_handshake(&self.identity, now, unix_time_ms())
                        {
                            self.send(remote_path(&self.peers, &peer, &link), &frame);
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
                        self.send(remote_path(&self.peers, &peer, &link), &frame);
                    }
                }
            }
        }
        let ready = self.backlog.ready(now, |peer| {
            self.router.primary(peer).is_some()
                && self.peers.get(peer).is_some_and(|p| p.crypto.has_session())
        });
        for packet in ready {
            self.outbound(packet, now).await;
        }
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
                self.send(path, &frame);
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
            self.membership_tick(now).await;
            self.sync_outdated_peers(now).await;
            self.share_channel_addresses().await;
        }
        if self.config.lazy.mode != LazyMode::Off {
            self.tick_lazy(now).await;
        }
        self.maintain_channels(now).await;
        // Probe timeouts and sleeping drivers can remove the last route while
        // the signed exit announcement and the cryptographic session remain.
        self.update_proxy_target();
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
        let peers: Vec<_> = self
            .peers
            .keys()
            .map(|name| self.lazy_peer(name, now))
            .collect();
        let running = self
            .channels
            .iter()
            .filter(|(driver, c)| **driver != DriverKind::Direct && !c.sleeping())
            .map(|(&driver, _)| driver)
            .collect();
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

        for (&driver, channel) in &mut self.channels {
            if driver != DriverKind::Direct {
                channel.desired = self.pinned_by.contains_key(&driver);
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
        let mut sent = false;
        for path in paths {
            sent |= self.send(path, &frame);
        }
        sent
    }

    async fn flush_wake_acks(&mut self, now: Instant) {
        for ((peer, driver), ack) in std::mem::take(&mut self.wake_acks) {
            if now >= ack.expires {
                continue;
            }
            if let Some(addr) = self.channels.get(&driver).and_then(Channel::ready_addr) {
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

    fn receive_lazy_control(
        &mut self,
        name: &str,
        header: EncryptedHeader,
        payload: &[u8],
        now: Instant,
    ) {
        let session = header.session_id;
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
                    if driver != DriverKind::Direct && self.channels.contains_key(&driver) {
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
                for &addr in &addrs {
                    if !addr.ip().is_unspecified() && addr.port() != 0 {
                        self.learn_lazy_path(name, Path::new(driver, addr), header, &addrs, now);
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
            // A signed revocation stops Internet forwarding immediately. Keep
            // the selected exit and OS routes in place to avoid a direct fallback.
            let Some(remote) = self.peers.get(peer) else {
                return;
            };
            if remote.exit_cap.as_ref().is_some_and(|cap| !cap.advertise) {
                return;
            }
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
        if !self.enrollment_ready(&peer) {
            return;
        }
        let links = if multipath_enabled() {
            let flow = ipv4_flow_key(&summary, &packet);
            self.router
                .plan_multipath(&peer, class, packet.len(), flow, now)
        } else {
            self.router.plan(&peer, class, packet.len(), now)
        };
        if links.is_empty() || !self.peers[&peer].crypto.has_session() {
            // Never replay Internet traffic after a change of exit policy.
            if summary.src == self.config.overlay.ip
                && self.overlay_peers.contains_key(&summary.dst)
            {
                self.backlog.push(now, peer, packet);
            }
            return;
        }
        clamp_packet_mss(&mut packet, self.config.overlay.mtu);
        if let Some(frame) = self.encrypt(&peer, FrameType::Data, &packet) {
            for link in links {
                self.send(remote_path(&self.peers, &peer, &link), &frame);
            }
        }
    }

    /// Learn a port from an authenticated WakeAck or the waker's first probe.
    /// Only supersede a temporary endpoint on the same driver and IP. The
    /// ordinary path budget still applies when adding a new address.
    fn learn_lazy_path(
        &mut self,
        name: &str,
        path: Path,
        header: EncryptedHeader,
        announced: &[SocketAddr],
        now: Instant,
    ) -> bool {
        let link = self.path_id(&path);
        let peer = self.peers.get_mut(name).expect("authenticated peer");
        if peer.paths.contains_key(&link) {
            return true;
        }
        if path.driver == DriverKind::Direct
            || !peer
                .crypto
                .session_ids()
                .is_some_and(|(id, _)| id == header.session_id)
        {
            return false;
        }
        let mut expired = Vec::new();
        for (id, &(session, seq)) in &peer.lazy_endpoints {
            let old = peer.paths[id];
            if old.driver != path.driver
                || old.addr.ip() != path.addr.ip()
                || announced.contains(&old.addr)
            {
                continue;
            }
            if session == header.session_id && header.seq <= seq {
                return false;
            }
            expired.push(id.clone());
        }
        for id in expired {
            self.router.forget_link(name, &id, now);
            peer.paths.remove(&id);
            peer.lazy_endpoints.remove(&id);
        }
        if !self.adopt_path(name, &path, now) {
            return false;
        }
        self.peers
            .get_mut(name)
            .unwrap()
            .lazy_endpoints
            .insert(link, (header.session_id, header.seq));
        true
    }

    /// Adopt an address a configured peer is speaking from but we never listed.
    ///
    /// A host with two interfaces on one subnet sends from whichever the kernel prefers,
    /// which is often not the address the peer configured, and that link would otherwise
    /// stay down forever. The handshake still has to verify the peer's long-term key, so
    /// only an authenticated peer can extend its own path list.
    fn adopt_path(&mut self, name: &str, path: &Path, now: Instant) -> bool {
        let link = self.path_id(path);
        let Some(remote) = self.peers.get(name) else {
            return false;
        };
        if remote.paths.contains_key(&link) {
            return true;
        }
        if !self.attachable_endpoint(path.driver, path.addr) {
            return false;
        }
        if remote.paths.len() >= MAX_PATHS_PER_PEER {
            let Some(victim) = self.path_eviction_candidate(name, path.driver) else {
                return false;
            };
            self.router.forget_link(name, &victim, now);
            if let Some(remote) = self.peers.get_mut(name) {
                remote.paths.remove(&victim);
                remote.lazy_endpoints.remove(&victim);
            }
            tracing::debug!(peer = name, evicted = %victim, "evicted stale path to make room");
        }
        let class = crate::scoring::classify_path(
            path.driver,
            PathKind::Unknown,
            0,
            self.direct_kind(*path),
        );
        let path = *path;
        if let Some(remote) = self.peers.get_mut(name) {
            remote.lazy_endpoints.remove(&link);
            remote.paths.insert(link.clone(), path);
        }
        self.remember_endpoint(path);
        self.router
            .add_link(name, &link, class.relay, class.tcp, now);
        self.update_channel_link(name, &link, path.driver, true, now);
        if self.probe_active.contains(&path.driver) {
            self.router.set_probe_active(name, &link, true, now);
        }
        tracing::debug!(peer = name, link = %link, "adopted an unconfigured peer address");
        true
    }

    fn can_adopt_path(&self, name: &str, path: &Path) -> bool {
        let link = self.path_id(path);
        let Some(remote) = self.peers.get(name) else {
            return false;
        };
        if remote.paths.contains_key(&link) {
            return true;
        }
        if !self.attachable_endpoint(path.driver, path.addr) {
            return false;
        }
        remote.paths.len() < MAX_PATHS_PER_PEER
            || self.path_eviction_candidate(name, path.driver).is_some()
    }

    /// Only authenticated adoption may displace a configured path, and only a
    /// redundant down address on the same non-Direct channel. Keep the saved
    /// configuration intact. Prefer stale dynamic links at equal health.
    fn path_eviction_candidate(&self, name: &str, incoming: DriverKind) -> Option<String> {
        let remote = self.peers.get(name)?;
        let primary = self.router.primary(name).map(str::to_owned);
        let states: HashMap<String, LinkState> = self
            .router
            .links(name)
            .into_iter()
            .map(|link| (link.id, link.state))
            .collect();
        let mut configured = BTreeSet::new();
        if let Some(cfg) = self.config.peers.get(name) {
            for addr in &cfg.static_direct {
                configured.insert(Path::new(DriverKind::Direct, *addr).id());
            }
            for (&driver, addrs) in &cfg.underlay {
                for addr in addrs {
                    configured.insert(Path::new(driver, *addr).id());
                }
            }
        }
        let redundant = incoming != DriverKind::Direct
            && remote
                .paths
                .iter()
                .filter(|(id, path)| path.driver == incoming && configured.contains(*id))
                .take(2)
                .count()
                == 2;
        let mut candidates: Vec<(u8, u8, String)> = Vec::new();
        for (link, path) in &remote.paths {
            if primary.as_deref() == Some(link.as_str()) {
                continue;
            }
            if configured.contains(link) {
                if redundant
                    && path.driver == incoming
                    && states.get(link) == Some(&LinkState::Down)
                {
                    candidates.push((0, 2, link.clone()));
                }
                continue;
            }
            if path.driver == DriverKind::Direct {
                if path.addr == bridge::ADDR
                    || link == "direct/tcp-relay"
                    || link.starts_with("direct/derp@")
                    || self.destinations.contains_key(&path.addr)
                {
                    continue;
                }
            }
            let state_rank = match states.get(link).copied().unwrap_or(LinkState::Down) {
                LinkState::Down => 0,
                LinkState::Suspect => 1,
                LinkState::Idle => 2,
                LinkState::Handshaking => 3,
                LinkState::Sleeping => 4,
                LinkState::Up { .. } => 5,
            };
            let direct_rank = u8::from(path.driver != DriverKind::Direct);
            candidates.push((state_rank, direct_rank, link.clone()));
        }
        candidates.sort();
        candidates.into_iter().next().map(|(_, _, link)| link)
    }

    async fn inbound(&mut self, path: Path, flags: u8, bytes: &[u8], now: Instant) {
        if self.stun_input(path, bytes, now).await {
            return;
        }
        let Some(kind) = bytes
            .first()
            .and_then(|&byte| FrameType::try_from(byte).ok())
        else {
            return;
        };
        let link = self.path_id(&path);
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
                if self.destinations.contains_key(&path.addr)
                    && !self.mailboxes.get(&name).is_some_and(|v| v.contains(&path.addr))
                {
                    return;
                }
                if !self.can_adopt_path(&name, &path) {
                    return;
                }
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
                    self.send(path, &response);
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
                if self.destinations.contains_key(&path.addr)
                    && !self.mailboxes.get(&name).is_some_and(|v| v.contains(&path.addr))
                {
                    return;
                }
                if !self.can_adopt_path(&name, &path) {
                    return;
                }
                let remote = self.peers.get_mut(&name).expect("configured peer");
                if remote.crypto.receive_response(frame, now) && self.adopt_path(&name, &path, now)
                {
                    self.router.log.session(&name, &link);
                    tracing::info!(peer = %name, link = %link, "session established");
                    self.path_flags(&name, &link, path, flags, now);
                    self.router.mark_established(&name, &link, now);
                    if self.mailboxes.contains_key(&name) {
                        if let Some(lan) = self.lan.as_mut() {
                            lan.refresh();
                        }
                    }
                    self.update_proxy_target();
                    self.peers
                        .get_mut(&name)
                        .expect("known peer")
                        .sync
                        .generation = None;
                    self.send_control_on(&name, path, &ControlMessage::SyncReq)
                        .await;
                    self.send_full_sync(&name, Some(path)).await;
                }
            }
            _ => {
                // A peer whose channel has no discovery API learns the waker's address
                // from its first authenticated probe on the newly announced path.
                let discover = self.config.lazy.mode == LazyMode::Symmetric
                    && kind == FrameType::ProbeReq
                    && path.driver != DriverKind::Direct;
                let lan_candidate = self
                    .lan
                    .as_ref()
                    .is_some_and(|l| matches!(path.addr.ip(), IpAddr::V4(ip) if l.on_link(ip)))
                    || matches!(
                        path.addr.ip(),
                        IpAddr::V6(ip) if is_ipv6_lan_candidate(ip)
                    );
                let discovery_session = if discover
                    || ((self.nat.is_some() || lan_candidate)
                        && path.driver == DriverKind::Direct
                        && matches!(kind, FrameType::ProbeReq | FrameType::ProbeResp))
                {
                    bytes
                        .get(..ENCRYPTED_HEADER_LEN)
                        .and_then(|bytes| EncryptedHeader::decode(bytes).ok())
                        .map(|header| header.session_id)
                } else {
                    None
                };
                let names: Vec<String> = self.peers.keys().cloned().collect();
                let mut frame = None;
                for name in names {
                    if self.destinations.contains_key(&path.addr)
                        && !self
                            .mailboxes
                            .get(&name)
                            .is_some_and(|v| v.contains(&path.addr))
                    {
                        continue;
                    }
                    if !self.can_adopt_path(&name, &path) {
                        continue;
                    }
                    let Some(remote) = self.peers.get_mut(&name) else {
                        continue;
                    };
                    if !remote.paths.contains_key(&link)
                        && !discovery_session
                            .is_some_and(|id| remote.crypto.accepts_session(id, now))
                    {
                        continue;
                    }
                    let Ok((header, payload)) = remote.crypto.decrypt(bytes, now) else {
                        continue;
                    };
                    frame = Some((name, header, payload));
                    break;
                }
                let Some((name, header, mut payload)) = frame else {
                    return;
                };
                if discover && !self.peers[&name].paths.contains_key(&link) {
                    if ProbePayload::decode(&payload).is_err()
                        || !self.learn_lazy_path(&name, path, header, &[], now)
                    {
                        return;
                    }
                } else if !self.adopt_path(&name, &path, now) {
                    return;
                }
                self.path_flags(&name, &link, path, flags, now);
                match kind {
                    FrameType::Data => {
                        if !self.enrollment_ready(&name) {
                            return;
                        }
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
                            self.send(path, &frame);
                        }
                    }
                    FrameType::ProbeResp => {
                        if let Ok(payload) = ProbePayload::decode(&payload) {
                            if payload.probe_seq & ADMIN_PROBE_BIT != 0 {
                                #[cfg(target_os="linux")]
                                if path.driver == DriverKind::Direct {
                                    self.interfaces.ack(payload.probe_seq,path.addr,now);
                                }
                                self.ping_ack(&name, &link, payload, now);
                            } else {
                                self.router.probe_ack(&name, &link, payload.probe_seq, now);
                                if self.config.exit_node.use_node.as_ref() == Some(&name) {
                                    self.update_proxy_target();
                                }
                            }
                        }
                    }
                    FrameType::Control => match payload.first() {
                        Some(b'{') => self.handle_control(&name, path, &payload, now).await,
                        Some(&CONTROL_VERSION) => {
                            self.receive_lazy_control(&name, header, &payload, now);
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
            && valid_exit_destination(src)
            && !(exit.allow_lan && is_private_lan(src))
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

    fn direct_kind(&self, path: Path) -> Option<crate::link_router::DirectKind> {
        use crate::link_router::DirectKind;
        if path.driver != DriverKind::Direct {
            return None;
        }
        Some(if self.destinations.contains_key(&path.addr) {
            DirectKind::Derp
        } else if path.addr == bridge::ADDR {
            DirectKind::TcpRelay
        } else if matches!(path.addr.ip(), IpAddr::V4(ip) if self.lan.as_ref().is_some_and(|lan| lan.on_link(ip))) {
            DirectKind::Lan
        } else if nat::suitable(path.addr) {
            DirectKind::P2p
        } else {
            DirectKind::Private
        })
    }

    fn path_id(&self, path: &Path) -> String {
        if path.driver == DriverKind::Direct && path.addr.port() == 0 {
            if let Some((_, _, id)) = self.destinations.get(&path.addr) {
                return id.clone();
            }
        }
        path.id()
    }

    /// Admission only. The transport counts completed writes independently.
    fn send(&self, path: Path, bytes: &[u8]) -> bool {
        if path.driver == DriverKind::Direct && path.addr.port() == 0 {
            if let Some((tx, key, _)) = self.destinations.get(&path.addr) {
                return tx.try_send((key.clone(), bytes.to_vec())).is_ok();
            }
            if path.addr != bridge::ADDR {
                return false;
            }
            return self
                .bridge
                .as_ref()
                .is_some_and(|b| b.tx.try_send(bytes.to_vec()).is_ok());
        }
        self.channels
            .get(&path.driver)
            .is_some_and(|c| c.try_send(bytes, path.addr, 0))
    }

    fn path_flags(&mut self, peer: &str, link: &str, path: Path, flags: u8, now: Instant) {
        if path.driver == DriverKind::Direct {
            return;
        }
        let class = crate::scoring::classify_path(path.driver, PathKind::Unknown, flags, None);
        if path.driver == DriverKind::Zerotier {
            // ZeroTier classifies every received datagram and supplies no
            // endpoint snapshots. A verified direct packet clears the relay penalty.
            self.router
                .set_link_path(peer, link, class.relay, class.tcp, now);
        } else {
            // Other libraries may omit hints for a known control-plane relay.
            self.router
                .set_link_hints(peer, link, class.relay, class.tcp, now);
        }
    }

    fn channel_online(&mut self, driver: DriverKind, online: bool, now: Instant) {
        let Some(channel) = self.channels.get_mut(&driver) else {
            return;
        };

        if channel.online != online {
            self.router.log.channel(
                if online { LogEvent::ChannelOnline } else { LogEvent::ChannelOffline }, driver, None,
            );
            channel.online = online;
            if online && driver == DriverKind::Tailscale {
                self.tailscale_passive_until = now + Duration::from_secs(6);
            }
            if !online {
                channel.endpoints.clear();
            }
            self.mark_channel(driver, now);
        }
    }

    fn channel_peers(&mut self, driver: DriverKind, endpoints: Vec<PeerEndpoint>, now: Instant) {
        let names: Vec<String> = self.peers.keys().cloned().collect();
        for name in names {
            self.apply_channel_endpoints_for_peer(&name, driver, &endpoints, now);
        }
        if let Some(channel) = self.channels.get_mut(&driver) {
            channel.endpoints = endpoints;
        }
        self.update_proxy_target();
    }

    fn apply_channel_endpoints_for_peer(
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
            if endpoint.port == 0 || endpoint.underlay_ip.is_unspecified() {
                continue;
            }
            if !self.attachable_endpoint(driver, path.addr) {
                continue;
            }
            let link = self.path_id(&path);
            let Some(peer) = self.peers.get_mut(name) else {
                continue;
            };
            let is_configured = peer.paths.contains_key(&link);
            if !is_configured
                && (name != endpoint.hostname || peer.paths.len() >= MAX_PATHS_PER_PEER)
            {
                continue;
            }
            let class = crate::scoring::classify_path(driver, endpoint.path, 0, None);
            peer.lazy_endpoints.remove(&link);
            if let std::collections::btree_map::Entry::Vacant(entry) =
                peer.paths.entry(link.clone())
            {
                self.router
                    .add_link(name, &link, class.relay, class.tcp, now);
                if self.probe_active.contains(&driver) {
                    self.router.set_probe_active(name, &link, true, now);
                }
                entry.insert(path);
            }
            if endpoint.path != PathKind::Unknown {
                self.router
                    .set_link_path(name, &link, class.relay, class.tcp, now);
            }
            self.update_channel_link(name, &link, driver, endpoint.online, now);
            self.remember_endpoint(path);
        }
    }

    fn update_channel_link(
        &mut self,
        peer: &str,
        link: &str,
        driver: DriverKind,
        endpoint_online: bool,
        now: Instant,
    ) {
        let Some(channel) = self.channels.get(&driver) else {
            return;
        };
        if channel.sleeping() {
            self.router.mark_sleeping(peer, link, now);
        } else if endpoint_online && channel.online {
            self.router.mark_online(peer, link, now);
        } else {
            self.router.mark_offline(peer, link, now);
        }
    }

    async fn send_control_on(&mut self, peer: &str, path: Path, msg: &ControlMessage) -> bool {
        if !self.enrollment_ready(peer)
            && !matches!(msg, ControlMessage::MembershipHave { .. } | ControlMessage::MembershipPart { .. })
        {
            return false;
        }
        let Ok(payload) = msg.encode() else {
            return false;
        };
        if let Some(frame) = self.encrypt(peer, FrameType::Control, &payload) {
            return self.send(path, &frame);
        }
        false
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
        if let Some(msg) = self.have(true) {
            self.send_control_on(peer, path, &msg).await;
        }
        if !self.enrollment_ready(peer) {
            return;
        }
        let mut all_queued = true;
        if self.config.mesh.sync_peers {
            // Refresh announcements for our configured peers with live endpoints so newcomers connect fast.
            let peer_names: Vec<String> = self.config.peers.keys().cloned().collect();
            for name in peer_names {
                if !all_queued {
                    break;
                }
                if name == peer {
                    continue;
                }
                if let Some(cfg) = self.config.peers.get(&name) {
                    let key_bytes = cfg.pubkey.to_bytes();
                    let msg = self
                        .build_signed_peer(&name)
                        .or_else(|| self.peer_announces.get(&key_bytes).cloned());
                    if let Some(announce) = msg {
                        all_queued = self
                            .send_control_on(peer, path, &ControlMessage::PeerAnnounce(announce))
                            .await;
                    }
                }
            }
        }
        if all_queued && self.config.mesh.sync_metadata {
            let metas: Vec<SignedMeta> = self.meta_records.values().cloned().collect();
            for meta in metas {
                if !self
                    .send_control_on(peer, path, &ControlMessage::MetaUpdate(meta))
                    .await
                {
                    all_queued = false;
                    break;
                }
            }
        }
        if all_queued {
            all_queued = self
                .send_control_on(
                    peer,
                    path,
                    &ControlMessage::ExitCap(self.local_exit_cap.clone()),
                )
                .await;
        }
        if all_queued {
            let caps: Vec<_> = self
                .peers
                .iter()
                .filter(|(name, _)| name.as_str() != peer)
                .filter_map(|(_, p)| p.exit_cap.clone())
                .collect();
            for cap in caps {
                if !self
                    .send_control_on(peer, path, &ControlMessage::ExitCap(cap))
                    .await
                {
                    all_queued = false;
                    break;
                }
            }
        }
        if all_queued {
            for offer in self.local_offers.clone() {
                if !self
                    .send_control_on(peer, path, &ControlMessage::ReleaseAnnounce(offer))
                    .await
                {
                    all_queued = false;
                    break;
                }
            }
        }
        let sync = &mut self.peers.get_mut(peer).expect("known peer").sync;
        if all_queued {
            sync.generation = Some(self.sync_generation);
            sync.retry_after = None;
            sync.pending = None;
        } else {
            // A partial explicit refresh must be retried even when the local
            // generation did not change.
            sync.generation = None;
            sync.retry_after = Some(Instant::now() + SYNC_RETRY_COOLDOWN);
        }
    }

    async fn sync_outdated_peers(&mut self, now: Instant) {
        let targets: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, remote)| {
                remote.crypto.has_session()
                    && remote.sync.generation != Some(self.sync_generation)
                    && remote.sync.retry_ready(now)
            })
            .map(|(name, remote)| (name.clone(), remote.sync.pending))
            .collect();
        for (name, pending) in targets {
            let mut preferred = None;
            if let Some((session, path)) = pending {
                let link = self.path_id(&path);
                let peer = self.peers.get_mut(&name).expect("known peer");
                if peer
                    .crypto
                    .session_ids()
                    .is_some_and(|(id, _)| id == session)
                    && peer.paths.get(&link) == Some(&path)
                {
                    if !peer.sync.accept_request(session, path, now) {
                        continue;
                    }
                    preferred = Some(path);
                } else {
                    peer.sync.pending = None;
                }
            }
            self.send_full_sync(&name, preferred).await;
        }
    }

    // Only the paired mailbox contact receives these addresses. No provider credentials.
    async fn share_channel_addresses(&mut self) {
        for peer in self.mailboxes.keys().cloned().collect::<Vec<_>>() {
            if !self
                .peers
                .get(&peer)
                .is_some_and(|p| p.crypto.has_session())
            {
                continue;
            }
            let paths = self
                .channels
                .iter()
                .filter(|(d, _)| **d != DriverKind::Direct)
                .filter_map(|(d, c)| Some((*d, c.ready_addr()?)))
                .collect::<BTreeMap<_, _>>();
            if !paths.is_empty() {
                self.send_control(&peer, &ControlMessage::ChannelAddresses { paths })
                    .await;
            }
        }
    }
    async fn handle_control(&mut self, sender: &str, path: Path, payload: &[u8], now: Instant) {
        let Ok(msg) = ControlMessage::decode(payload) else {
            tracing::debug!(peer = sender, "ignored malformed control frame");
            return;
        };
        match msg {
            msg @ (ControlMessage::MembershipHave{..} | ControlMessage::MembershipPart{..} | ControlMessage::MembershipProposal{..}) => {
                let _ = self.membership_wire(sender,path,msg,now).await;
            }
            _ if !self.enrollment_ready(sender) => return,
            ControlMessage::ChannelAddresses { paths } => {
                if !self.mailboxes.contains_key(sender) {
                    return;
                }
                for (driver, addr) in paths {
                    let IpAddr::V4(ip) = addr.ip() else { continue };
                    if driver == DriverKind::Direct
                        || ip.is_unspecified()
                        || ip.is_multicast()
                        || ip.is_loopback()
                        || ip.is_broadcast()
                        || addr.port() == 0
                    {
                        continue;
                    }
                    let Some(local) = self.channels.get(&driver).and_then(|c| c.ready_addr())
                    else {
                        continue;
                    };
                    if local.ip() == addr.ip()
                        || !self.config.peers[sender]
                            .underlay
                            .get(&driver)
                            .is_none_or(|a| a.is_empty())
                    {
                        continue;
                    }
                    let remote = &self.peers[sender];
                    if remote.paths.len() < MAX_PATHS_PER_PEER
                        && !remote
                            .paths
                            .values()
                            .any(|p| p.driver == driver && p.addr == addr)
                    {
                        self.attach_peer_endpoint(sender, driver, addr, now);
                    }
                }
            }
            ControlMessage::Candidate { addr, reply } => {
                self.punch(sender, path, addr, reply, now).await
            }
            ControlMessage::ReleaseAnnounce(offer) => {
                if let Some(peer) = self.peers.get(sender) {
                    self.release_discovery
                        .lock()
                        .expect("release discovery")
                        .record(sender, peer.ip, offer);
                }
            }
            ControlMessage::ExitCap(cap) => self.apply_exit_cap(sender, cap).await,
            ControlMessage::SyncReq => {
                let Some(peer) = self.peers.get_mut(sender) else {
                    return;
                };
                let Some((session, _)) = peer.crypto.session_ids() else {
                    return;
                };
                if peer.sync.accept_request(session, path, now) {
                    self.send_full_sync(sender, Some(path)).await;
                }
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
        if self.config.is_managed_network() && !self.public_peers.contains_key(&peer_bytes) {
            return;
        }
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

        // Verify the original before discarding metadata. Its signature covers
        // the annotations, so sign a membership-only record for storage,
        // forwarding and subsequent full-sync retries.
        let signed = if !self.config.mesh.sync_metadata
            && (signed.updated_ms != 0 || !signed.note.is_empty() || !signed.tags.is_empty())
        {
            let Ok(membership) = SignedPeer::sign(
                &self.identity,
                signed.name,
                signed.ip,
                peer_key,
                signed.static_direct,
                signed.underlay,
                None,
                &[],
                0,
            ) else {
                return;
            };
            membership
        } else {
            signed
        };

        let mut changed = false;
        if let Some(existing_name) = self.public_peers.get(&peer_bytes).cloned() {
            // Known peer by pubkey: merge any newly discovered endpoints & newer metadata.
            for &addr in &signed.static_direct {
                if !self.synced_endpoint_allowed(DriverKind::Direct, addr) {
                    continue;
                }
                let (present, full) = self.config.peers.get(&existing_name).map_or(
                    (false, false),
                    |cfg| {
                        (
                            cfg.static_direct.contains(&addr),
                            cfg.static_direct.len() >= MAX_SYNCED_STATIC_DIRECT,
                        )
                    },
                );
                if full && !present {
                    continue;
                }
                if self.attach_peer_endpoint(&existing_name, DriverKind::Direct, addr, now) {
                    changed = true;
                }
                if !present {
                    if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                        if cfg.static_direct.len() < MAX_SYNCED_STATIC_DIRECT {
                            cfg.static_direct.push(addr);
                            changed = true;
                        }
                    }
                }
            }
            for (&driver, addrs) in &signed.underlay {
                for &addr in addrs {
                    if !self.synced_endpoint_allowed(driver, addr) {
                        continue;
                    }
                    let (present, full) = self.config.peers.get(&existing_name).map_or(
                        (false, false),
                        |cfg| {
                            let present =
                                cfg.underlay.get(&driver).is_some_and(|list| list.contains(&addr));
                            let total: usize = cfg.underlay.values().map(Vec::len).sum();
                            (present, total >= MAX_SYNCED_UNDERLAY)
                        },
                    );
                    if full && !present {
                        continue;
                    }
                    if self.attach_peer_endpoint(&existing_name, driver, addr, now) {
                        changed = true;
                    }
                    if !present {
                        if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                            let total: usize = cfg.underlay.values().map(Vec::len).sum();
                            if total < MAX_SYNCED_UNDERLAY {
                                let list = cfg.underlay.entry(driver).or_default();
                                if !list.contains(&addr) {
                                    list.push(addr);
                                    changed = true;
                                }
                            }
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

        let static_direct: Vec<SocketAddr> = signed
            .static_direct
            .iter()
            .copied()
            .filter(|&addr| self.synced_endpoint_allowed(DriverKind::Direct, addr))
            .fold(Vec::new(), |mut list, addr| {
                if list.len() < MAX_SYNCED_STATIC_DIRECT && !list.contains(&addr) {
                    list.push(addr);
                }
                list
            });
        let mut underlay = BTreeMap::new();
        let mut underlay_total = 0;
        for (&driver, addrs) in &signed.underlay {
            if underlay_total >= MAX_SYNCED_UNDERLAY {
                break;
            }
            let mut list = Vec::new();
            for &addr in addrs {
                if underlay_total + list.len() >= MAX_SYNCED_UNDERLAY {
                    break;
                }
                if self.synced_endpoint_allowed(driver, addr) && !list.contains(&addr) {
                    list.push(addr);
                }
            }
            if !list.is_empty() {
                underlay_total += list.len();
                underlay.insert(driver, list);
            }
        }
        let peer_cfg = PeerConfig {
            ip: signed.ip,
            pubkey: peer_key,
            static_direct,
            underlay,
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
            Command::PublishReleases {
                offers,
                force,
                request_sync,
                reply,
            } => {
                for offer in &offers {
                    if force || !self.local_offers.contains(offer) {
                        self.broadcast_control(
                            None,
                            &ControlMessage::ReleaseAnnounce(offer.clone()),
                        )
                        .await;
                    }
                }
                self.local_offers = offers;
                if request_sync {
                    self.broadcast_control(None, &ControlMessage::SyncReq).await;
                }
                let _ = reply.send(());
            }

            Command::Membership(params, reply) => {
                let _ = reply.send(self.manage_membership(params).await);
            }
            Command::Status(reply) => {
                let now = Instant::now();
                let peers = self
                    .peers
                    .iter()
                    .map(|(name, peer)| {
                        let cfg = self.config.peers.get(name);
                        let enrolled = self.enrollment_ready(name);
                        (
                            name.clone(),
                            PeerStatus {
                                ip: peer.ip,
                                note: cfg.and_then(|c| c.note.clone()),
                                tags: cfg.map(|c| c.tags.clone()).unwrap_or_default(),
                                meta_updated_ms: cfg.map(|c| c.meta_updated_ms).unwrap_or(0),
                                can_exit: enrolled && peer.exit_cap.as_ref().is_some_and(|cap| cap.advertise),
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
                                session_ids: peer.crypto.session_ids().filter(|_| enrolled),
                                links: self.router.links(name).into_iter().map(|mut link| {
                                    if !enrolled && link.state.is_up() {
                                        link.state = LinkState::Handshaking;
                                        link.primary = false;
                                        link.backup = false;
                                    }
                                    link.direct_kind = peer.paths.get(&link.id).and_then(|p| self.direct_kind(*p));
                                    link
                                }).collect(),
                                explanation: enrolled.then(|| self.router.explain(name, now)),
                            },
                        )
                    })
                    .collect();
                let _ = reply.send(EngineStatus {
                    stun_mapped: self.nat.as_ref().map(|s| s.current(Instant::now()).is_some()),
                    embedded: true,
                    pid: Some(std::process::id()),
                    rss_bytes: process_rss(std::process::id()),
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
                let components = self
                    .channels
                    .iter()
                    .map(|(driver, channel)| {
                        channel.component(self.pinned_by.get(driver).cloned().unwrap_or_default())
                    })
                    .collect();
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
            Command::AcceptMobile {
                path,
                card,
                remote,
                reply,
            } => {
                let result = self.accept_mobile(&path, &card, remote).await;
                let _ = reply.send(result);
            }
            Command::NetworkChanged(reply) => {
                self.router.log.record(LogEvent::NetworkChanged);
                tracing::info!("network changed; refreshing discovery and relays");
                self.nat = nat::Nat::configured(&self.config.drivers.direct);
                if let Some(lan) = self.lan.as_mut() {
                    lan.refresh();
                }
                if let Some(bridge) = self.bridge.as_ref() {
                    bridge.refresh();
                }
                for pool in self.pools.values() {
                    pool.refresh.send_replace(());
                }
                let _ = self.lazy.trigger_probe_all();
                let _ = reply.send(Ok(()));
            }
            Command::ProbeAll(reply) => {
                let _ = reply.send(self.lazy.trigger_probe_all());
            }
            Command::Wake(driver, reply) => {
                let _ = reply.send(self.set_residency(driver, true).await);
            }
            Command::Sleep(driver, reply) => {
                let _ = reply.send(self.set_residency(driver, false).await);
            }
        }
    }

    async fn set_residency(&mut self, driver: DriverKind, awake: bool) -> Result<()> {
        let channel = self
            .channels
            .get_mut(&driver)
            .with_context(|| format!("{driver} is not enabled"))?;
        channel.can_wake()?;

        if driver == DriverKind::Direct || self.config.lazy.mode == LazyMode::Off {
            ensure!(
                awake || !self.config.lazy.always_on.contains(&driver),
                "{driver} is pinned by always_on"
            );
            channel.desired = awake;
            self.maintain_channels(Instant::now()).await;
            return Ok(());
        }
        if awake {
            self.lazy.wake_driver(driver)
        } else {
            self.lazy.sleep_driver(driver)
        }
    }

    fn exit_status(&self) -> ExitNodeStatus {
        ExitNodeStatus {
            config: self.config.exit_node.clone(),
            tun_name: self.exit_routes.tun_name().map(str::to_owned),
            os_route_active: self.exit_routes.os_route_active,
            os_route_error: self.exit_routes.os_route_error.clone(),
            proxy_active: self.exit_proxies.server.is_some()
                || self.exit_proxies.forwarder.as_ref().is_some_and(|f| {
                    self.exit_proxy_target()
                        .is_some_and(|target| *f.target.borrow() == Some(target))
                }),
            local_proxy_bound: self
                .exit_proxies
                .forwarder
                .as_ref()
                .map(|f| f.listener.local_addr()),
            proxy_error: self.exit_proxies.error.clone(),
        }
    }

    fn exit_proxy_target(&self) -> Option<SocketAddr> {
        let name = self.config.exit_node.use_node.as_ref()?;
        let peer = self.peers.get(name)?;
        let cap = peer.exit_cap.as_ref()?;
        // A signed capability can arrive via another peer and outlive a link.
        // The router elects a primary only among online paths.
        (cap.advertise && self.enrollment_ready(name) && peer.crypto.has_session() && self.router.primary(name).is_some())
            .then(|| SocketAddr::from((peer.ip, cap.exit_proxy_port)))
    }

    fn update_proxy_target(&self) {
        if let Some(forwarder) = &self.exit_proxies.forwarder {
            let target = self.exit_proxy_target();
            if *forwarder.target.borrow() != target {
                // Only new connections take the new target. Keep the listener
                // and previously accepted streams alive across route changes.
                forwarder.target.send_replace(target);
            }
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
        let status = self.exit_status();
        self.router.log.record(if status.os_route_error.is_some() || status.proxy_error.is_some() {
            LogEvent::ExitFailed
        } else {
            LogEvent::ExitChanged
        });
        tracing::info!(
            advertise = status.config.advertise,
            use_node = ?status.config.use_node,
            mode = ?status.config.mode,
            os_route_active = status.os_route_active,
            os_route_error = ?status.os_route_error,
            proxy_active = status.proxy_active,
            proxy_error = ?status.proxy_error,
            "exit node updated"
        );
        Ok(status)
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

    async fn accept_mobile(
        &mut self,
        path: &FsPath,
        card: &str,
        remote: Option<crate::pairing::Remote>,
    ) -> Result<()> {
        ensure!(
            self.config.drivers.direct.enabled && self.channels.contains_key(&DriverKind::Direct),
            "请先启用 Direct"
        );
        ensure!(!self.config.is_managed_network(), "受管网络请通过成员管理批准设备");
        let (ticket, _) = crate::profile::verify_card(path, card)?;
        ensure!(
            !self.peers.contains_key(&ticket.node)
                && !self.overlay_peers.contains_key(&ticket.overlay_ip)
                && !self.public_peers.contains_key(
                    &crate::identity::parse_public_key(&ticket.public_key)?.to_bytes()
                ),
            "设备已存在或地址冲突"
        );
        ensure!(
            self.config.overlay.cidr.contains(&ticket.overlay_ip)
                && ticket.overlay_ip != self.config.overlay.ip,
            "请先应用本机网络设置"
        );
        let route = if let Some(r) = remote {
            ensure!(self.bridge.is_none(), "中继已占用");
            Some(crate::profile::accept_remote(path, card, &r)?)
        } else {
            crate::ticket::merge_peer(path, &ticket)?;
            None
        };
        let updated = BraidConfig::load(path)?;
        self.handle_local_hot_add_peer(
            ticket.node.clone(),
            updated.peers[&ticket.node].clone(),
            Instant::now(),
        )
        .await?;
        if let Some(route) = route {
            self.start_derp(route.clone())?;
            self.config.drivers.direct = updated.drivers.direct;
            self.nat = nat::Nat::configured(&self.config.drivers.direct);
        }

        Ok(())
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
        ensure!(
            !self.config.is_managed_network(),
            "受管网络请通过成员管理批准设备"
        );
        let pbytes = peer.pubkey.to_bytes();
        if let Some(existing_name) = self.public_peers.get(&pbytes).cloned() {
            ensure!(
                existing_name == name && self.peers[&existing_name].ip == peer.ip,
                "existing peer {existing_name} has a different name or overlay IP"
            );
            // Already known: merge any newly added static endpoints.
            for &addr in &peer.static_direct {
                self.attach_configured_endpoint(&existing_name, DriverKind::Direct, addr, now);
                if let Some(cfg) = self.config.peers.get_mut(&existing_name) {
                    if !cfg.static_direct.contains(&addr) {
                        cfg.static_direct.push(addr);
                    }
                }
            }
            for (&driver, addrs) in &peer.underlay {
                for &addr in addrs {
                    self.attach_configured_endpoint(&existing_name, driver, addr, now);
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
        if !self.enrollment_ready(&name) {
            let _ = reply.send(Err(anyhow::anyhow!("设备尚未确认当前成员清单")));
            return;
        }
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
                skipped: BTreeMap::new(),
            },
            reply,
        };
        for (link, path) in &paths {
            if sleeping.contains(link) {
                pending
                    .result
                    .skipped
                    .insert(link.clone(), "sleeping".into());
            } else if let Some((sequence, frame)) = self.admin_probe(&name, now) {
                if self.send(*path, &frame) {
                    pending.awaiting.insert(sequence, Some(link.clone()));
                } else {
                    pending
                        .result
                        .skipped
                        .insert(link.clone(), "send_failed".into());
                }
            } else {
                pending
                    .result
                    .skipped
                    .insert(link.clone(), "no_session".into());
            }
        }
        let fused = self.router.plan(&name, PacketClass::Icmp, 0, now);
        if fused.is_empty() {
            pending
                .result
                .skipped
                .insert("fused".into(), "no_route".into());
        } else if let Some((sequence, frame)) = self.admin_probe(&name, now) {
            let mut sent = false;
            for link in fused {
                sent |= self.send(paths[&link], &frame);
            }
            if sent {
                pending.awaiting.insert(sequence, None);
            } else {
                pending
                    .result
                    .skipped
                    .insert("fused".into(), "send_failed".into());
            }
        } else {
            pending
                .result
                .skipped
                .insert("fused".into(), "no_session".into());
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

fn is_ipv6_lan_candidate(ip: std::net::Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

fn valid_endpoint_ip(ip: IpAddr, overlay: ipnet::Ipv4Net, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !(ip.is_loopback() && !allow_loopback)
                && !overlay.contains(&ip)
        }
        IpAddr::V6(ip) => {
            if ip.is_unspecified() || ip.is_multicast() || (ip.is_loopback() && !allow_loopback) {
                return false;
            }
            if let Some(ip) = ip.to_ipv4_mapped() {
                return !ip.is_unspecified()
                    && !ip.is_multicast()
                    && !ip.is_broadcast()
                    && !(ip.is_loopback() && !allow_loopback)
                    && !overlay.contains(&ip);
            }
            true
        }
    }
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

/// Process-wide experimental switch. Disabled unless explicitly set to "1".
fn multipath_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("BRAID_EXPERIMENTAL_MULTIPATH")
            .is_some_and(|value| value.to_str() == Some("1"))
    })
}

/// Stable five-tuple hash used only for deterministic per-flow affinity.
fn ipv4_flow_key(summary: &Ipv4Summary, packet: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(&summary.src.octets());
    feed(&summary.dst.octets());
    feed(&[summary.proto]);
    let transport = summary.header_len;
    if packet.len() >= 8 && u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0 {
        // All fragments share the identification field, but not the offset or ports.
        feed(&packet[4..6]);
    } else if matches!(summary.proto, 6 | 17) && summary.payload_len >= 4
        && packet.len() >= transport.saturating_add(4)
    {
        feed(&packet[transport..transport + 4]);
    }
    hash
}

#[test]
fn multipath_fragments_share_the_datagram_key() {
    let mut packet = [0u8; 28];
    packet[0] = 0x45;
    packet[3] = 28;
    packet[5] = 42;
    packet[6] = 0x20;
    packet[9] = 17;
    let (ip, _) = classify_ipv4_packet(&packet, 96).unwrap();
    let first = ipv4_flow_key(&ip, &packet);
    packet[6] = 0;
    packet[7] = 1;
    packet[20] = 7;
    assert_eq!(first, ipv4_flow_key(&ip, &packet));
    packet[5] += 1;
    assert_ne!(first, ipv4_flow_key(&ip, &packet));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_EXIT_PROXY_PORT;
    use crate::crypto::PeerCrypto;
    use crate::engine::channel::Channel;
    use crate::engine::updates::ReleaseDiscovery;
    use crate::exit_node::ExitRouteManager;
    use crate::lazy::LazyController;
    use crate::sync::SignedExitCap;
    use crate::tun::{ChannelPacketDevice, PacketDevice};
    use std::sync::Arc;

    const BASE: &str = "node: local\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.0.20\n";

    fn test_actor_from(yaml: &str) -> (EngineActor, Identity, Identity) {
        let config = BraidConfig::from_yaml(yaml).unwrap();
        let identity = Identity::from_seed([1; 32]);
        let peer_identity = Identity::from_seed([2; 32]);
        let started = Instant::now();
        let lazy = LazyController::new(config.lazy.clone(), BTreeSet::new(), Vec::new(), started);
        let mut peers = BTreeMap::new();
        peers.insert(
            "peer".to_owned(),
            Peer {
                exit_cap: None,
                ip: Ipv4Addr::new(10, 173, 0, 10),
                crypto: PeerCrypto::new(peer_identity.public_key()),
                paths: BTreeMap::new(),
                lazy_endpoints: BTreeMap::new(),
                next_rekey_attempt: started,
                control_session: None,
                sync: PeerSync::default(),
                primary: None,
                link_epoch: 0,
            },
        );
        let mut channels = BTreeMap::new();
        channels.insert(
            DriverKind::Direct,
            Channel::new(
                DriverKind::Direct,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], 7733))),
                true,
            ),
        );
        let (input_tx, _input_rx) = mpsc::channel(8);
        let (tun_tx, _tun_rx) = mpsc::channel(8);
        let (device, _port) = ChannelPacketDevice::new(1200, 1);
        let device: Arc<dyn PacketDevice> = Arc::new(device);
        let actor = EngineActor {
            bridge: None,
            pools: HashMap::new(),
            mailboxes: HashMap::new(),
            destinations: HashMap::new(),
            nat: None,
            #[cfg(target_os = "linux")]
            interfaces: crate::engine::interfaces::Interfaces::new(None),
            lan: None,
            release_discovery: Arc::new(std::sync::Mutex::new(ReleaseDiscovery::default())),
            local_offers: Vec::new(),
            exit_routes: ExitRouteManager::new(None, None),
            _device: device,
            exit_proxies: ExitProxies::default(),
            local_exit_cap: SignedExitCap::sign(&identity, false, DEFAULT_EXIT_PROXY_PORT, 1)
                .unwrap(),
            backlog: backlog::Backlog::default(),
            tailscale_passive_until: started,
            next_exit_check: started,
            underlay_ips: BTreeSet::new(),
            direct_ips: BTreeSet::new(),
            config,
            config_path: None,
            identity: identity.clone(),
            router: LinkRouter::new(0.15, 1024 * 1024, Duration::from_millis(150)),
            peers,
            overlay_peers: HashMap::from([(
                Ipv4Addr::new(10, 173, 0, 10),
                "peer".to_owned(),
            )]),
            public_peers: HashMap::from([(
                peer_identity.public_key().to_bytes(),
                "peer".to_owned(),
            )]),
            channels,
            lazy,
            pinned_by: BTreeMap::new(),
            probe_active: BTreeSet::new(),
            wake_acks: BTreeMap::new(),
            input_tx,
            tun_tx,
            started,
            pings: Vec::new(),
            next_ping_seq: ADMIN_PROBE_BIT,
            meta_records: HashMap::new(),
            meta_signers: HashMap::new(),
            peer_announces: HashMap::new(),
            sync_generation: 1,
            membership: Default::default(),
            next_sync_check: started,
        };
        (actor, identity, peer_identity)
    }

    fn test_actor() -> (EngineActor, Identity, Identity) {
        test_actor_from(&format!(
            "{BASE}drivers:\n  direct:\n    enabled: true\n    listen: '127.0.0.1:0'\n"
        ))
    }

    fn establish_session(
        actor: &mut EngineActor,
        remote_identity: &Identity,
        now: Instant,
    ) -> PeerCrypto {
        let now_ms = crate::crypto::unix_time_ms();
        let actor_identity = actor.identity.clone();
        let init = actor
            .peers
            .get_mut("peer")
            .unwrap()
            .crypto
            .begin_handshake(&actor_identity, now, now_ms)
            .unwrap();
        let frame = HandshakeInit::decode_at(&init, now_ms).unwrap();
        let mut remote = PeerCrypto::new(actor_identity.public_key());
        let response = remote
            .receive_init(remote_identity, frame, now, now_ms)
            .unwrap();
        let response = HandshakeResp::decode(&response).unwrap();
        assert!(actor
            .peers
            .get_mut("peer")
            .unwrap()
            .crypto
            .receive_response(response, now));
        remote
    }

    fn establish_remote_initiated_session(
        actor: &mut EngineActor,
        remote_identity: &Identity,
        now: Instant,
    ) -> PeerCrypto {
        let now_ms = crate::crypto::unix_time_ms();
        let actor_identity = actor.identity.clone();
        let mut remote = PeerCrypto::new(actor_identity.public_key());
        let init = remote
            .begin_handshake(remote_identity, now, now_ms)
            .unwrap();
        let frame = HandshakeInit::decode_at(&init, now_ms).unwrap();
        let response = actor
            .peers
            .get_mut("peer")
            .unwrap()
            .crypto
            .receive_init(&actor_identity, frame, now, now_ms)
            .unwrap();
        let response = HandshakeResp::decode(&response).unwrap();
        assert!(remote.receive_response(response, now));
        remote
    }

    fn derp_destination(
        actor: &mut EngineActor,
        addr: SocketAddr,
        capacity: usize,
    ) -> mpsc::Receiver<(ts_keys::NodePublicKey, Vec<u8>)> {
        let key: ts_keys::NodePublicKey = crate::derp::public(&actor.identity).parse().unwrap();
        let (tx, rx) = mpsc::channel(capacity);
        actor
            .destinations
            .insert(addr, (tx, key, "direct/derp@test".into()));
        rx
    }

    fn crowded_peer(netbird_count: u8) -> (EngineActor, Identity) {
        use DriverKind::{Easytier, Netbird, Tailscale, Zerotier};
        let (mut actor, _, peer) = test_actor();
        for driver in [Tailscale, Netbird, Easytier, Zerotier] {
            let options = ChannelOptions {
                sha256: None,
                node_name: "local".into(),
                state_dir: PathBuf::new(),
                listen_port: 7734,
                driver_config: Default::default(),
            };
            actor
                .channels
                .insert(driver, Channel::new(driver, Some(options), None, true));
        }
        let addresses = |start: u8, count: u8| {
            (start..start + count)
                .map(|i| SocketAddr::from(([192, 0, 2, i], 7734)))
                .collect()
        };
        let config = PeerConfig {
            ip: actor.peers["peer"].ip,
            pubkey: peer.public_key(),
            static_direct: addresses(1, 6),
            underlay: BTreeMap::from([
                (Tailscale, addresses(10, 6)),
                (Netbird, addresses(20, netbird_count)),
                (Easytier, addresses(30, 1)),
                (Zerotier, addresses(40, 1)),
            ]),
            note: None,
            tags: Vec::new(),
            meta_updated_ms: 0,
        };
        actor.config.peers.insert("peer".into(), config);
        (actor, peer)
    }

    #[tokio::test]
    async fn zerotier_relay_tracks_authenticated_packets_without_clearing_other_hints() {
        let (mut actor, peer) = crowded_peer(1);
        actor.configure_peers();
        let now = Instant::now();
        let mut remote = establish_remote_initiated_session(&mut actor, &peer, now);
        let payload = ProbePayload {
            probe_seq: 1,
            sent_time_us: 1,
        }
        .encode();
        for driver in [DriverKind::Netbird, DriverKind::Zerotier] {
            let path = Path::new(driver, actor.config.peers["peer"].underlay[&driver][0]);
            let link = path.id();
            let relay = |actor: &EngineActor| {
                actor
                    .router
                    .links("peer")
                    .into_iter()
                    .find(|l| l.id == link)
                    .unwrap()
                    .relay
            };
            let first = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
            actor.inbound(path, FLAG_RELAY_PATH, &first, now).await;
            assert!(relay(&actor));

            let direct = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
            let mut invalid = direct.clone();
            *invalid.last_mut().unwrap() ^= 1;
            actor.inbound(path, 0, &invalid, now).await;
            assert!(relay(&actor));
            actor.inbound(path, 0, &direct, now).await;
            assert_eq!(relay(&actor), driver != DriverKind::Zerotier, "{driver}");

            let fallback = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
            actor.inbound(path, FLAG_RELAY_PATH, &fallback, now).await;
            assert!(relay(&actor));
        }
    }

    #[test]
    fn crowded_peer_preserves_each_enabled_channel_at_the_path_limit() {
        let (mut actor, _) = crowded_peer(3);
        let cfg = actor.config.peers.get_mut("peer").unwrap();
        // Duplicates, invalid addresses and disabled channels must not consume slots.
        cfg.static_direct.insert(0, cfg.static_direct[0]);
        cfg.underlay
            .insert(DriverKind::Vnt, vec!["192.0.2.50:7734".parse().unwrap()]);
        let zt = cfg.underlay.get_mut(&DriverKind::Zerotier).unwrap();
        zt.insert(0, "192.0.2.41:0".parse().unwrap());
        let saved = cfg.underlay.clone();
        actor.configure_peers();
        let paths = &actor.peers["peer"].paths;
        assert_eq!(paths.len(), MAX_PATHS_PER_PEER);
        for driver in actor.channels.keys() {
            assert!(
                paths.values().any(|p| p.driver == *driver),
                "missing {driver}"
            );
        }
        assert!(paths
            .values()
            .all(|p| p.addr.port() != 0 && p.driver != DriverKind::Vnt));
        assert_eq!(actor.config.peers["peer"].underlay, saved);
    }

    #[tokio::test]
    async fn authenticated_probe_can_replace_a_redundant_down_address_at_capacity() {
        let (mut actor, peer) = crowded_peer(2);
        actor.config.lazy.mode = LazyMode::Symmetric;
        actor.configure_peers();
        let now = Instant::now();
        let mut remote = establish_remote_initiated_session(&mut actor, &peer, now);
        let saved = actor.config.peers["peer"].underlay.clone();
        let stale = Path::new(DriverKind::Netbird, saved[&DriverKind::Netbird][0]);
        let current = Path::new(DriverKind::Netbird, "192.0.2.29:7734".parse().unwrap());
        let single = Path::new(DriverKind::Zerotier, saved[&DriverKind::Zerotier][0]);
        assert_eq!(actor.peers["peer"].paths.len(), MAX_PATHS_PER_PEER);
        assert!(
            !actor.can_adopt_path("peer", &current),
            "protect sleeping links"
        );
        for link in [stale.id(), single.id()] {
            actor.router.mark_waking("peer", &link, now);
            actor.router.mark_offline("peer", &link, now);
        }
        assert!(!actor.can_adopt_path("peer", &Path::new(DriverKind::Zerotier, current.addr)));
        assert!(!actor.can_adopt_path("peer", &Path::new(DriverKind::Direct, current.addr)));
        let payload = ProbePayload {
            probe_seq: 1,
            sent_time_us: 1,
        }
        .encode();
        let frame = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
        let mut invalid = frame.clone();
        *invalid.last_mut().unwrap() ^= 1;
        actor.inbound(current, 0, &invalid, now).await;
        assert!(actor.peers["peer"].paths.contains_key(&stale.id()));
        actor.inbound(current, 0, &frame, now).await;
        let paths = &actor.peers["peer"].paths;
        assert!(paths.contains_key(&current.id()));
        assert!(paths.contains_key(&single.id()));
        assert!(!paths.contains_key(&stale.id()));
        assert_eq!(paths.len(), MAX_PATHS_PER_PEER);
        assert_eq!(actor.config.peers["peer"].underlay, saved);
    }

    #[test]
    fn adopt_path_evicts_stale_dynamic_direct_path_when_full() {
        let (mut actor, _identity, _peer_identity) = test_actor();
        let now = Instant::now();
        let stale = SocketAddr::from(([198, 51, 100, 1], 4000));
        for i in 0..MAX_PATHS_PER_PEER {
            let addr = SocketAddr::from(([198, 51, 100, 1], 4000 + i as u16));
            let path = Path::new(DriverKind::Direct, addr);
            let link = path.id();
            actor
                .peers
                .get_mut("peer")
                .unwrap()
                .paths
                .insert(link.clone(), path);
            actor.router.add_link("peer", &link, false, false, now);
            if addr == stale {
                actor.router.mark_offline("peer", &link, now);
            }
        }
        assert_eq!(actor.peers["peer"].paths.len(), MAX_PATHS_PER_PEER);
        let incoming = Path::new(
            DriverKind::Direct,
            SocketAddr::from(([203, 0, 113, 9], 5000)),
        );
        assert!(actor.adopt_path("peer", &incoming, now));
        let paths = &actor.peers["peer"].paths;
        assert_eq!(paths.len(), MAX_PATHS_PER_PEER);
        assert!(!paths.contains_key(&Path::new(DriverKind::Direct, stale).id()));
        assert!(paths.contains_key(&incoming.id()));
    }

    #[test]
    fn accept_data_rejects_invalid_return_exit_sources() {
        let (mut actor, _identity, _peer_identity) = test_actor();
        actor.config.exit_node.use_node = Some("peer".into());
        actor.config.exit_node.mode = ExitMode::Tun;
        actor.config.exit_node.advertise = false;
        actor.config.exit_node.allow_lan = true;
        let dst = actor.config.overlay.ip;
        assert!(!actor.accept_data("peer", "127.0.0.1".parse().unwrap(), dst, 64));
        assert!(!actor.accept_data(
            "peer",
            "169.254.169.254".parse().unwrap(),
            dst,
            64
        ));
        assert!(!actor.accept_data(
            "peer",
            "192.168.1.5".parse().unwrap(),
            dst,
            64
        ));
        assert!(!actor.accept_data("peer", "10.173.0.99".parse().unwrap(), dst, 64));
        assert!(actor.accept_data("peer", "8.8.8.8".parse().unwrap(), dst, 64));
    }

    #[tokio::test]
    async fn sync_req_is_rate_limited_per_peer() {
        let (mut actor, _identity, peer_identity) = test_actor();
        let now = Instant::now();
        let _remote = establish_session(&mut actor, &peer_identity, now);
        let dest = SocketAddr::from(([127, 2, 0, 1], 0));
        let mut rx = derp_destination(&mut actor, dest, 64);
        let path = Path::new(DriverKind::Direct, dest);
        let payload = ControlMessage::SyncReq.encode().unwrap();
        actor.handle_control("peer", path, &payload, now).await;
        assert!(rx.try_recv().is_ok(), "first SyncReq should send a sync");
        actor
            .handle_control("peer", path, &payload, now + Duration::from_secs(1))
            .await;
        assert!(
            rx.try_recv().is_err(),
            "duplicate SyncReq inside the 2s window must be ignored"
        );
        actor
            .handle_control("peer", path, &payload, now + Duration::from_secs(3))
            .await;
        assert!(rx.try_recv().is_ok(), "SyncReq after cooldown should work");
    }

    #[tokio::test]
    async fn restarted_peer_gets_one_sync_on_its_new_path_after_cooldown() {
        let (mut actor, _, identity) = test_actor();
        let now = Instant::now();
        let first = Path::new(DriverKind::Direct, SocketAddr::from(([127, 2, 0, 1], 0)));
        let next = Path::new(DriverKind::Direct, SocketAddr::from(([127, 2, 0, 2], 0)));
        let mut old_rx = derp_destination(&mut actor, first.addr, 8);
        let mut new_rx = derp_destination(&mut actor, next.addr, 8);
        actor.destinations.get_mut(&next.addr).unwrap().2 = "direct/derp@new".into();
        actor
            .mailboxes
            .insert("peer".into(), vec![first.addr, next.addr]);
        let request = ControlMessage::SyncReq.encode().unwrap();
        let mut original = establish_remote_initiated_session(&mut actor, &identity, now);
        assert!(actor.adopt_path("peer", &first, now));
        let frame = original.encrypt(FrameType::Control, 0, &request).unwrap();
        actor.inbound(first, 0, &frame, now).await;
        assert!(old_rx.try_recv().is_ok());
        while old_rx.try_recv().is_ok() {}

        let restart = now + Duration::from_millis(200);
        let mut restarted = establish_remote_initiated_session(&mut actor, &identity, restart);
        assert!(actor.adopt_path("peer", &next, restart));
        for _ in 0..2 {
            let frame = restarted.encrypt(FrameType::Control, 0, &request).unwrap();
            actor.inbound(next, 0, &frame, restart).await;
        }
        actor.sync_outdated_peers(restart).await;
        assert!(new_rx.try_recv().is_err(), "respect the per-peer cooldown");
        let due = now + SYNC_REQ_COOLDOWN;
        actor.sync_outdated_peers(due).await;
        assert!(
            new_rx.try_recv().is_ok(),
            "the new session needs its own sync"
        );
        assert!(
            old_rx.try_recv().is_err(),
            "do not send on the previous path"
        );
        while new_rx.try_recv().is_ok() {}
        let frame = restarted.encrypt(FrameType::Control, 0, &request).unwrap();
        actor.inbound(next, 0, &frame, due).await;
        actor.sync_outdated_peers(due + SYNC_REQ_COOLDOWN).await;
        assert!(new_rx.try_recv().is_err(), "coalesce duplicate requests");
    }

    #[tokio::test]
    async fn send_full_sync_does_not_advance_generation_when_queue_fills() {
        let (mut actor, identity, peer_identity) = test_actor();
        let now = Instant::now();
        let _remote = establish_session(&mut actor, &peer_identity, now);
        let meta = SignedMeta::sign(&identity, peer_identity.public_key(), Some("n"), &[], 1).unwrap();
        actor
            .meta_records
            .insert(peer_identity.public_key().to_bytes(), meta);
        let dest = SocketAddr::from(([127, 2, 0, 2], 0));
        let mut rx = derp_destination(&mut actor, dest, 1);
        let path = Path::new(DriverKind::Direct, dest);
        actor.send_full_sync("peer", Some(path)).await;
        assert!(rx.try_recv().is_ok(), "the first frame fit in the queue");
        assert_ne!(
            actor.peers["peer"].sync.generation,
            Some(actor.sync_generation),
            "partial sync must leave the peer outdated"
        );
        assert!(!actor.peers["peer"].sync.retry_ready(Instant::now()));
    }

    #[test]
    fn attach_peer_endpoint_rejects_bad_addresses_without_recording_ips() {
        let (mut actor, _identity, _peer_identity) = test_actor();
        let now = Instant::now();
        for addr in [
            "0.0.0.0:4000",
            "239.1.2.3:4000",
            "255.255.255.255:4000",
            "10.173.0.5:4000",
            "198.51.100.1:0",
        ] {
            assert!(
                !actor.attach_peer_endpoint(
                    "peer",
                    DriverKind::Direct,
                    addr.parse().unwrap(),
                    now,
                ),
                "{addr} should be rejected"
            );
        }
        assert!(actor.direct_ips.is_empty());
        assert!(actor.underlay_ips.is_empty());
        let valid: SocketAddr = "203.0.113.5:4000".parse().unwrap();
        assert!(actor.attach_peer_endpoint("peer", DriverKind::Direct, valid, now));
        assert!(actor.direct_ips.contains(&Ipv4Addr::new(203, 0, 113, 5)));
        assert!(actor.underlay_ips.contains(&Ipv4Addr::new(203, 0, 113, 5)));

        let (mut strict, identity, peer_identity) = test_actor_from(BASE);
        assert!(!strict.attach_peer_endpoint(
            "peer",
            DriverKind::Direct,
            "127.0.0.1:4000".parse().unwrap(),
            now,
        ));
        let peer_cfg = PeerConfig {
            ip: Ipv4Addr::new(10, 173, 0, 11),
            pubkey: peer_identity.public_key(),
            static_direct: vec!["127.0.0.1:0".parse().unwrap()],
            underlay: BTreeMap::new(),
            note: None,
            tags: Vec::new(),
            meta_updated_ms: 0,
        };
        strict.register_peer_runtime("other".into(), &peer_cfg, now);
        assert!(strict.peers["other"].paths.is_empty());
        assert!(!strict.direct_ips.contains(&Ipv4Addr::LOCALHOST));
        let _ = identity;
    }

    #[tokio::test]
    async fn apply_incoming_peer_bounds_announced_endpoints() {
        let (mut actor, identity, peer_identity) = test_actor();
        actor.config.peers.insert(
            "peer".into(),
            PeerConfig {
                ip: Ipv4Addr::new(10, 173, 0, 10),
                pubkey: peer_identity.public_key(),
                static_direct: Vec::new(),
                underlay: BTreeMap::new(),
                note: None,
                tags: Vec::new(),
                meta_updated_ms: 0,
            },
        );
        let record = SignedPeer::sign(
            &identity,
            "peer".into(),
            Ipv4Addr::new(10, 173, 0, 10),
            peer_identity.public_key(),
            (0..12)
                .map(|port| SocketAddr::from(([198, 51, 100, 3], 6000 + port)))
                .collect(),
            BTreeMap::from([(
                DriverKind::Tailscale,
                (0..12)
                    .map(|port| SocketAddr::from(([198, 51, 100, 4], 6000 + port)))
                    .collect(),
            )]),
            None,
            &[],
            0,
        )
        .unwrap();
        actor
            .apply_incoming_peer("peer", record, Instant::now())
            .await;
        let peer = &actor.config.peers["peer"];
        assert_eq!(peer.static_direct.len(), MAX_SYNCED_STATIC_DIRECT);
        let underlay_count: usize = peer.underlay.values().map(Vec::len).sum();
        assert_eq!(underlay_count, MAX_SYNCED_UNDERLAY);
        let direct_count = actor.peers["peer"]
            .paths
            .values()
            .filter(|path| path.driver == DriverKind::Direct)
            .count();
        assert!(direct_count <= MAX_SYNCED_STATIC_DIRECT);
    }

    #[tokio::test]
    async fn ipv6_ula_and_link_local_probe_discovery_works_without_stun() {
        let (mut actor, _identity, peer_identity) = test_actor();
        assert!(actor.nat.is_none());
        let now = Instant::now();
        let mut remote = establish_remote_initiated_session(&mut actor, &peer_identity, now);
        let payload = ProbePayload {
            probe_seq: 1,
            sent_time_us: 1,
        }
        .encode();
        for addr in ["[fd12:3456::1]:7733", "[fe80::1]:7733"] {
            let frame = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
            let path = Path::new(DriverKind::Direct, addr.parse().unwrap());
            actor.inbound(path, 0, &frame, now).await;
            let link = actor.path_id(&path);
            assert!(
                actor.peers["peer"].paths.contains_key(&link),
                "{addr} should be adopted after authenticated discovery"
            );
        }
        let global = Path::new(
            DriverKind::Direct,
            "[2001:db8::1]:7733".parse().unwrap(),
        );
        let frame = remote.encrypt(FrameType::ProbeReq, 0, &payload).unwrap();
        actor.inbound(global, 0, &frame, now).await;
        assert!(!actor
            .peers["peer"]
            .paths
            .contains_key(&actor.path_id(&global)));
    }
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
