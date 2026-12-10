//! Coordinates packet I/O, authenticated peer sessions, and per-link routing.

use crate::config::{BraidConfig, DriverKind};
use crate::crypto::{unix_time_ms, PeerCrypto};
use crate::identity::Identity;
use crate::link_router::{LinkAction, LinkRouter, LinkStatus, RouterEvent};
use crate::transport::{DirectTransport, SidecarOptions, SidecarSnapshot, SidecarSupervisor};
use crate::tun::{clamp_packet_mss, PacketDevice};
use anyhow::{ensure, Context, Result};
use braid_proto::ipc::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK};
use braid_proto::packet::{classify_ipv4_packet, PacketClass};
use braid_proto::rpc::{EventKind, NotificationMethod, PathKind, PeerEndpoint};
use braid_proto::wire::{
    glare_is_local_initiator, FrameType, HandshakeInit, HandshakeResp, ProbePayload,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

/// A peer that roams (or whose kernel picks a different source address) may appear on
/// addresses we never configured; keep the list bounded.
const MAX_PATHS_PER_PEER: usize = 16;

const TICK: Duration = Duration::from_millis(25);
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const ADMIN_PROBE_BIT: u64 = 1 << 63;
const QUEUE_CAPACITY: usize = 256;

#[derive(Default)]
pub struct EngineOptions {
    /// Identifies a local sidecar from the configured driver name.
    pub sidecars: BTreeMap<DriverKind, SidecarOptions>,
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
    pub peers: BTreeMap<String, PeerStatus>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerStatus {
    pub ip: Ipv4Addr,
    /// The receiver session IDs for this node and the remote node, respectively.
    pub session_ids: Option<(u32, u32)>,
    pub links: Vec<LinkStatus>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PingRound {
    pub links: BTreeMap<String, Option<f64>>,
    pub fused_ms: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct ComponentStatus {
    pub driver: DriverKind,
    pub binary: Option<PathBuf>,
    pub direct_addr: Option<SocketAddr>,
    pub sidecar: Option<SidecarSnapshot>,
}

#[derive(Clone)]
pub struct EngineHandle {
    commands: mpsc::Sender<Command>,
}

impl EngineHandle {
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
    sidecars: BTreeMap<DriverKind, Arc<SidecarSupervisor>>,
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    actor: Option<JoinHandle<Result<()>>>,
}

impl BraidEngine {
    pub async fn start(
        config: BraidConfig,
        identity: Identity,
        device: Arc<dyn PacketDevice>,
        options: EngineOptions,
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

        let mut sidecars = BTreeMap::new();
        let mut binaries = BTreeMap::new();
        for (driver, sidecar_options) in options.sidecars {
            ensure!(
                driver != DriverKind::Direct,
                "Direct uses its own UDP transport"
            );
            binaries.insert(driver, sidecar_options.binary.clone());
            let supervisor = SidecarSupervisor::spawn(sidecar_options)
                .await
                .with_context(|| format!("set up {driver} supervisor"))?;
            sidecars.insert(driver, Arc::new(supervisor));
        }

        let mut actor = EngineActor {
            router: LinkRouter::new(
                config.routing.hysteresis,
                config.routing.dup_rate_limit_bytes_per_sec as usize,
                Duration::from_millis(config.routing.dup_max_rtt_diff_ms),
            ),
            config,
            identity,
            peers: BTreeMap::new(),
            overlay_peers: HashMap::new(),
            public_peers: HashMap::new(),
            direct,
            direct_addr,
            sidecars: sidecars.clone(),
            binaries,
            sidecar_online: BTreeMap::new(),
            expiries: BTreeMap::new(),
            tun_tx,
            started: Instant::now(),
            pings: Vec::new(),
            next_ping_seq: ADMIN_PROBE_BIT,
        };
        actor.configure_peers();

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
        for (&driver, supervisor) in &sidecars {
            tasks.push(tokio::spawn(read_sidecar(
                driver,
                supervisor.clone(),
                input_tx.clone(),
                stop.clone(),
            )));
            tasks.push(tokio::spawn(poll_sidecar(
                driver,
                supervisor.clone(),
                input_tx.clone(),
                stop.clone(),
            )));
        }
        let actor = tokio::spawn(actor.run(input, commands, stop));
        Ok(Self {
            handle: EngineHandle {
                commands: command_tx,
            },
            direct_addr,
            sidecars,
            shutdown,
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
        let _ = self.shutdown.send(true);
        let mut stopping = JoinSet::new();
        for supervisor in self.sidecars.values() {
            let supervisor = Arc::clone(supervisor);
            stopping.spawn(async move { supervisor.stop().await });
        }
        let mut outcome = Ok(());
        while let Some(result) = stopping.join_next().await {
            if let Err(error) = result
                .context("sidecar stop task failed")
                .and_then(|result| result)
            {
                outcome = Err(error);
            }
        }
        let actor = self.wait().await;
        for task in &mut self.tasks {
            let _ = task.await;
        }
        actor.and(outcome)
    }
}

impl Drop for BraidEngine {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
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
    Events(usize, oneshot::Sender<Vec<RouterEvent>>),
    Components(oneshot::Sender<Vec<ComponentStatus>>),
    Ping(String, oneshot::Sender<Result<PingRound>>),
}

enum Input {
    Packet(Vec<u8>),
    Underlay(Path, u8, Vec<u8>),
    SidecarOnline(DriverKind, bool),
    SidecarExpiry(DriverKind, Option<String>),
    SidecarPeers(DriverKind, Vec<PeerEndpoint>),
    DeviceError(std::io::Error),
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
    ip: Ipv4Addr,
    crypto: PeerCrypto,
    paths: BTreeMap<String, Path>,
    next_rekey_attempt: Instant,
    primary: Option<String>,
    link_epoch: u32,
}

struct PendingPing {
    peer: String,
    started: Instant,
    awaiting: HashMap<u64, Option<String>>,
    result: PingRound,
    reply: oneshot::Sender<Result<PingRound>>,
}

struct EngineActor {
    config: BraidConfig,
    identity: Identity,
    router: LinkRouter,
    peers: BTreeMap<String, Peer>,
    overlay_peers: HashMap<Ipv4Addr, String>,
    public_peers: HashMap<[u8; 32], String>,
    direct: Option<Arc<DirectTransport>>,
    direct_addr: Option<SocketAddr>,
    sidecars: BTreeMap<DriverKind, Arc<SidecarSupervisor>>,
    binaries: BTreeMap<DriverKind, PathBuf>,
    sidecar_online: BTreeMap<DriverKind, bool>,
    expiries: BTreeMap<DriverKind, Option<String>>,
    tun_tx: mpsc::Sender<Vec<u8>>,
    started: Instant,
    pings: Vec<PendingPing>,
    next_ping_seq: u64,
}

impl EngineActor {
    fn configure_peers(&mut self) {
        for (name, peer) in &self.config.peers {
            self.overlay_peers.insert(peer.ip, name.clone());
            self.public_peers
                .insert(peer.pubkey.to_bytes(), name.clone());
            self.peers.insert(
                name.clone(),
                Peer {
                    ip: peer.ip,
                    crypto: PeerCrypto::new(peer.pubkey),
                    paths: BTreeMap::new(),
                    next_rekey_attempt: self.started,
                    primary: None,
                    link_epoch: 0,
                },
            );
            if let Some(preference) = self.config.routing.prefer.get(name) {
                self.router
                    .set_preference(name, preference.iter().map(ToString::to_string).collect());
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
                let usable = if driver == DriverKind::Direct {
                    self.direct.is_some()
                } else {
                    self.sidecars.contains_key(&driver)
                };
                if usable {
                    let path = Path::new(driver, addr);
                    let link = path.id();
                    self.peers
                        .get_mut(name)
                        .expect("configured peer")
                        .paths
                        .insert(link.clone(), path);
                    self.router
                        .add_link(name, &link, false, false, self.started);
                    if driver != DriverKind::Direct {
                        self.router.mark_offline(name, &link, self.started);
                    }
                }
            }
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
        loop {
            tokio::select! {
                _ = stop.changed() => return Ok(()),
                _ = timer.tick() => self.tick(Instant::now()).await,
                Some(command) = commands.recv() => self.command(command).await,
                Some(message) = input.recv() => match message {
                    Input::Packet(packet) => self.outbound(packet, Instant::now()).await,
                    Input::Underlay(path, flags, bytes) => self.inbound(path, flags, &bytes, Instant::now()).await,
                    Input::SidecarExpiry(driver, expiry) => self.sidecar_expiry(driver, expiry),
                    Input::SidecarOnline(driver, online) => self.sidecar_online(driver, online, Instant::now()),
                    Input::SidecarPeers(driver, peers) => self.sidecar_peers(driver, peers, Instant::now()),
                    Input::DeviceError(error) => return Err(error).context("packet device I/O"),
                },
            }
        }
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
        let Some(peer) = self.overlay_peers.get(&summary.dst).cloned() else {
            return;
        };
        if summary.src != self.config.overlay.ip {
            return;
        }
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
        self.router.add_link(name, &link, false, false, now);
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
                if !self.adopt_path(&name, &path, now) {
                    return;
                }
                let remote = self.peers.get_mut(&name).expect("configured peer");
                if let Some(response) =
                    remote
                        .crypto
                        .receive_init(&self.identity, frame, now, now_ms)
                {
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
                if !self.adopt_path(&name, &path, now) {
                    return;
                }
                let remote = self.peers.get_mut(&name).expect("configured peer");
                if remote.paths.contains_key(&link) && remote.crypto.receive_response(frame, now) {
                    self.path_flags(&name, &link, path, flags, now);
                    self.router.mark_established(&name, &link, now);
                }
            }
            _ => {
                let frame = self.peers.iter_mut().find_map(|(name, remote)| {
                    if !remote.paths.contains_key(&link) {
                        return None;
                    }
                    let (_, payload) = remote.crypto.decrypt(bytes, now).ok()?;
                    Some((name.clone(), payload))
                });
                let Some((name, mut payload)) = frame else {
                    return;
                };
                self.path_flags(&name, &link, path, flags, now);
                match kind {
                    FrameType::Data => {
                        if payload.len() > usize::from(self.config.overlay.mtu) {
                            return;
                        }
                        if classify_ipv4_packet(&payload, self.config.routing.dup_small_bytes)
                            .is_some_and(|(ip, _)| {
                                ip.src == self.peers[&name].ip && ip.dst == self.config.overlay.ip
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
                    _ => {}
                }
            }
        }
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
                Some(supervisor) => supervisor.send_to(bytes, path.addr, 0).await,
                None => return,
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

    fn sidecar_expiry(&mut self, driver: DriverKind, expiry: Option<String>) {
        self.expiries.insert(driver, expiry);
    }

    fn sidecar_online(&mut self, driver: DriverKind, online: bool, now: Instant) {
        let online = online
            && self
                .sidecars
                .get(&driver)
                .is_some_and(|supervisor| supervisor.snapshot().start.is_some());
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
        for endpoint in endpoints {
            let path = Path {
                driver,
                addr: SocketAddr::new(endpoint.underlay_ip, endpoint.port),
            };
            let link = path.id();
            for (name, peer) in &mut self.peers {
                let is_configured = peer.paths.contains_key(&link);
                if !is_configured && name != &endpoint.hostname {
                    continue;
                }
                let relay = endpoint.path == PathKind::Relay;
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    peer.paths.entry(link.clone())
                {
                    self.router.add_link(name, &link, relay, false, now);
                    entry.insert(path);
                }
                if endpoint.path != PathKind::Unknown {
                    self.router.set_link_path(name, &link, relay, false, now);
                }
                if endpoint.online && self.sidecar_online.get(&driver).copied().unwrap_or(false) {
                    self.router.mark_online(name, &link, now);
                } else {
                    self.router.mark_offline(name, &link, now);
                }
            }
        }
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Status(reply) => {
                let peers = self
                    .peers
                    .iter()
                    .map(|(name, peer)| {
                        (
                            name.clone(),
                            PeerStatus {
                                ip: peer.ip,
                                session_ids: peer.crypto.session_ids(),
                                links: self.router.links(name),
                            },
                        )
                    })
                    .collect();
                let _ = reply.send(EngineStatus {
                    node: self.config.node.clone(),
                    overlay_ip: self.config.overlay.ip,
                    peers,
                });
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
                    });
                }
                for (&driver, supervisor) in &self.sidecars {
                    let mut snapshot = supervisor.snapshot();
                    snapshot.key_expiry = self.expiries.get(&driver).cloned().flatten();
                    components.push(ComponentStatus {
                        driver,
                        binary: self.binaries.get(&driver).cloned(),
                        direct_addr: None,
                        sidecar: Some(snapshot),
                    });
                }
                let _ = reply.send(components);
            }
            Command::Ping(name, reply) => self.start_ping(name, reply, Instant::now()).await,
        }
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

async fn read_sidecar(
    driver: DriverKind,
    supervisor: Arc<SidecarSupervisor>,
    input: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let message = tokio::select! {
            _ = stop.changed() => return,
            result = supervisor.recv() => match result {
                Ok(packet) => Some(Input::Underlay(Path { driver, addr: packet.peer_addr }, packet.flags, packet.payload)),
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
                            if input.send(Input::SidecarOnline(driver, online)).await.is_err() {
                                return;
                            }
                        }
                        Some(Input::SidecarPeers(driver, event.peers))
                    }
                    NotificationMethod::Log(log) => {
                        tracing::debug!(%driver, level = log.level, "{}", log.message);
                        None
                    }
                }
            }
        };
        if let Some(message) = message {
            if input.send(message).await.is_err() {
                return;
            }
        }
    }
}

async fn poll_sidecar(
    driver: DriverKind,
    supervisor: Arc<SidecarSupervisor>,
    input: mpsc::Sender<Input>,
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
                input
                    .send(Input::SidecarExpiry(driver, status.key_expiry.clone()))
                    .await?;
                input
                    .send(Input::SidecarOnline(driver, status.online))
                    .await?;
                if status.online {
                    if let Ok(peers) = supervisor.peers().await {
                        input.send(Input::SidecarPeers(driver, peers.peers)).await?;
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
