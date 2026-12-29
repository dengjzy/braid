use super::*;
use crate::relay::Route;
use std::collections::HashSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
// An internal-only sentinel. Never advertise it in membership records.
pub(super) const ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

const BRIDGE_HEADER_TIMEOUT: Duration = Duration::from_secs(90);
const BRIDGE_BODY_TIMEOUT: Duration = Duration::from_secs(15);
const BRIDGE_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

async fn read_bridge_frame<R>(
    reader: &mut R,
    header_timeout: Duration,
    body_timeout: Duration,
) -> Result<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let n = timeout(header_timeout, reader.read_u16()).await??;
    ensure!(n > 0 && n <= 8192, "relay frame length");
    let mut b = vec![0; n as usize];
    timeout(body_timeout, reader.read_exact(&mut b)).await??;
    Ok(b)
}

async fn write_bridge_frame<W>(
    writer: &mut W,
    b: &[u8],
    write_timeout: Duration,
) -> Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    timeout(write_timeout, async {
        writer.write_u16(b.len() as u16).await?;
        writer.write_all(b).await?;
        writer.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await??;
    Ok(())
}

pub(super) struct Bridge {
    pub tx: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
    refresh: tokio::sync::watch::Sender<u64>,
}
impl Bridge {
    pub(super) fn refresh(&self) {
        self.refresh.send_modify(|generation| {
            *generation = generation.wrapping_add(1);
        });
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl EngineActor {
    pub(super) fn detach_mailbox(&mut self, name: &str) {
        if let Some(addrs) = self.mailboxes.remove(name) {
            for addr in &addrs {
                self.destinations.remove(addr);
            }
            self.pools.retain(|_, pool| {
                pool.members.send_modify(|members| members.retain(|(_, a)| !addrs.contains(a)));
                !pool.members.borrow().is_empty()
            });
        }
    }
    pub(super) fn start_bridge(&mut self, route: Route) -> Result<()> {
        ensure!(
            route.side <= 1 && route.grant.until == 0,
            "invalid data grant"
        );
        ensure!(
            self.attach_peer_endpoint(&route.peer, DriverKind::Direct, ADDR, Instant::now()),
            "cannot attach relay path"
        );
        self.router.set_link_path(
            &route.peer,
            &Path::new(DriverKind::Direct, ADDR).id(),
            true,
            true,
            Instant::now(),
        );
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(128);
        let (refresh, mut refresh_rx) = tokio::sync::watch::channel(0u64);
        let input = self.input_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                if let Ok(Ok(mut s)) =
                    timeout(Duration::from_secs(39), route.grant.connect(route.side)).await
                {
                    while rx.try_recv().is_ok() {}
                    let (mut r, mut w) = s.split();
                    let read = async {
                        loop {
                            let b = read_bridge_frame(
                                &mut r,
                                BRIDGE_HEADER_TIMEOUT,
                                BRIDGE_BODY_TIMEOUT,
                            )
                            .await?;
                            input
                                .send(Input::Relay(b))
                                .await
                                .map_err(|_| anyhow::anyhow!("closed"))?;
                        }
                        #[allow(unreachable_code)]
                        Ok::<(), anyhow::Error>(())
                    };
                    let write = async {
                        while let Some(b) = rx.recv().await {
                            if b.len() > 8192 {
                                continue;
                            }
                            write_bridge_frame(&mut w, &b, BRIDGE_WRITE_TIMEOUT).await?;
                        }
                        Ok::<(), anyhow::Error>(())
                    };
                    let refreshed = tokio::select! {
                        _ = read => false,
                        _ = write => false,
                        changed = refresh_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            true
                        }
                    };
                    if refreshed {
                        // The network changed; reconnect immediately instead of waiting.
                        continue;
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    changed = refresh_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        self.bridge = Some(Bridge {
            tx,
            task,
            refresh,
        });
        Ok(())
    }
}

const DERP_ADDR_BASE: u32 = 0x7f01_0001;
const DERP_ADDR_END: u32 = 0x7fff_fffe;

struct PreparedDerpOrigin {
    origin: String,
    link: crate::derp::Link,
    remote: Key,
    id: String,
    addr: SocketAddr,
}

fn allocate_derp_addr(taken: &mut HashSet<SocketAddr>, next: &mut u32) -> Result<SocketAddr> {
    loop {
        let raw = *next;
        ensure!(raw <= DERP_ADDR_END, "no free DERP loopback address");
        *next = raw + 1;
        let addr = SocketAddr::from((Ipv4Addr::from(raw), 0));
        if taken.insert(addr) {
            return Ok(addr);
        }
    }
}

impl EngineActor {
    pub(super) fn start_derp(&mut self, route: crate::derp::Route) -> Result<()> {
        // Phase 1: validate and prepare everything without mutating actor state.
        ensure!(
            self.mailboxes.len() < 128 && !self.mailboxes.contains_key(&route.peer),
            "invalid or duplicate relay peer"
        );
        let origins = crate::derp::origins(&route.server, &route.backups)?;
        let mut taken: HashSet<SocketAddr> = self.destinations.keys().copied().collect();
        let mut next_addr = DERP_ADDR_BASE;
        let mut prepared: Vec<PreparedDerpOrigin> = Vec::with_capacity(origins.len());
        {
            let peer = self.peers.get(&route.peer).context("missing relay peer")?;
            ensure!(
                self.channels.contains_key(&DriverKind::Direct)
                    && peer.paths.len() + origins.len() <= MAX_PATHS_PER_PEER,
                "no slots for DERP"
            );
            for origin in origins {
                let mut target = route.clone();
                target.server = origin.clone();
                let link = crate::derp::Link::new(&target, &self.identity)?;
                let remote = link.remote.clone();
                let id = format!("direct/derp@{}", origin.trim_start_matches("https://"));
                ensure!(
                    !peer.paths.contains_key(&id)
                        && !prepared.iter().any(|entry| entry.id == id),
                    "duplicate DERP link"
                );
                let addr = allocate_derp_addr(&mut taken, &mut next_addr)?;
                prepared.push(PreparedDerpOrigin {
                    origin,
                    link,
                    remote,
                    id,
                    addr,
                });
            }
        }

        // Phase 2: commit. All expected failures have been validated above; if
        // attaching a path ever fails anyway, undo every mutation from this call.
        let now = Instant::now();
        let input = self.input_tx.clone();
        let saved_underlay_ips = self.underlay_ips.clone();
        let saved_direct_ips = self.direct_ips.clone();
        let saved_lazy_endpoints = self
            .peers
            .get(&route.peer)
            .map(|peer| peer.lazy_endpoints.clone())
            .unwrap_or_default();
        let mut addresses = Vec::with_capacity(prepared.len());
        let mut created_pools = Vec::new();
        let mut added_members: Vec<(String, Key, SocketAddr)> = Vec::new();
        let mut inserted_destinations = Vec::new();
        let mut attached_links = Vec::new();
        let mut failure = None;

        for prepared in prepared {
            let PreparedDerpOrigin {
                origin,
                link,
                remote,
                id,
                addr,
            } = prepared;
            let existed = self.pools.contains_key(&origin);
            let pool = self
                .pools
                .entry(origin.clone())
                .or_insert_with(|| Pool::open(link, input.clone(), self.router.log.clone()));
            if !existed {
                created_pools.push(origin.clone());
            }
            let tx = pool.tx.clone();
            pool.members
                .send_modify(|members| members.push((remote.clone(), addr)));
            added_members.push((origin.clone(), remote.clone(), addr));
            self.destinations.insert(addr, (tx, remote, id.clone()));
            inserted_destinations.push(addr);

            if !self.attach_peer_endpoint(&route.peer, DriverKind::Direct, addr, now) {
                failure = Some(anyhow::anyhow!("cannot attach DERP"));
                break;
            }
            self.router.set_link_path(&route.peer, &id, true, true, now);
            attached_links.push(id);
            addresses.push(addr);
        }

        if let Some(error) = failure {
            for addr in inserted_destinations {
                self.destinations.remove(&addr);
            }
            if let Some(peer) = self.peers.get_mut(&route.peer) {
                for id in &attached_links {
                    peer.paths.remove(id);
                }
                peer.lazy_endpoints = saved_lazy_endpoints;
            }
            for id in &attached_links {
                self.router.forget_link(&route.peer, id, now);
            }
            for (origin, remote, addr) in added_members {
                if let Some(pool) = self.pools.get(&origin) {
                    pool.members.send_modify(|members| {
                        members.retain(|(key, member_addr)| {
                            key != &remote || *member_addr != addr
                        });
                    });
                }
            }
            for origin in created_pools {
                self.pools.remove(&origin);
            }
            self.underlay_ips = saved_underlay_ips;
            self.direct_ips = saved_direct_ips;
            return Err(error);
        }

        self.mailboxes.insert(route.peer, addresses);
        Ok(())
    }
}
type Key = ts_keys::NodePublicKey;
pub(super) type Destination = (mpsc::Sender<(Key, Vec<u8>)>, Key, String);
pub(super) struct Pool {
    tx: mpsc::Sender<(Key, Vec<u8>)>,
    members: tokio::sync::watch::Sender<Vec<(Key, SocketAddr)>>,
    pub(super) refresh: tokio::sync::watch::Sender<()>,
    task: JoinHandle<()>,
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.task.abort()
    }
}

/// Owns a spawned DERP session task and aborts it when dropped so the pool
/// supervisor can never leak an inner session task on panic, reconnect, or drop.
struct SessionGuard {
    handle: JoinHandle<Result<()>>,
}
impl SessionGuard {
    fn spawn<F>(session: F) -> Self
    where
        F: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        Self {
            handle: tokio::spawn(session),
        }
    }

    fn abort(&self) {
        self.handle.abort();
    }

    async fn wait(
        &mut self,
    ) -> std::result::Result<Result<()>, tokio::task::JoinError> {
        (&mut self.handle).await
    }
}
impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Runs each DERP session in its own spawned task so a panic in `ts_derp`
/// cannot kill the pool supervisor permanently. On refresh, a replacement
/// connection is dialed while the old session keeps forwarding; if that dial
/// fails, the stale session is aborted so the next iteration redials cleanly.
async fn supervise_sessions<C, D, DFut, S, SFut>(
    log: crate::diagnostics::Log,
    mut dial: D,
    mut session: S,
    mut signal: tokio::sync::watch::Receiver<()>,
    retry_backoff: Duration,
    dial_backoff: Duration,
) -> ()
where
    C: Send + 'static,
    D: FnMut() -> DFut,
    DFut: std::future::Future<Output = Result<C>>,
    S: FnMut(C) -> SFut,
    SFut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let mut ready = None;
    loop {
        let client = match ready.take() {
            Some(client) => client,
            None => match dial().await {
                Ok(client) => client,
                Err(error) => {
                    log.record(crate::diagnostics::Event::RelayRetry);
                    tracing::warn!(%error, "DERP dial failed");
                    tokio::select! {
                        _ = signal.changed() => {}
                        _ = tokio::time::sleep(dial_backoff) => {}
                    }
                    continue;
                }
            },
        };
        log.record(crate::diagnostics::Event::RelayConnected);
        let mut guard = SessionGuard::spawn(session(client));
        loop {
            tokio::select! {
                result = guard.wait() => {
                    log.record(crate::diagnostics::Event::RelayRetry);
                    match result {
                        Ok(Ok(())) => tracing::warn!("DERP session ended"),
                        Ok(Err(error)) => tracing::warn!(%error, "DERP session ended"),
                        Err(error) if error.is_panic() => {
                            tracing::warn!(?error, "DERP session panicked; reconnecting");
                        }
                        Err(error) => tracing::warn!(%error, "DERP session task failed"),
                    }
                    tokio::time::sleep(retry_backoff).await;
                    break;
                }
                _ = signal.changed() => {
                    // Keep forwarding while the replacement handshake is in flight.
                    match dial().await {
                        Ok(next) => ready = Some(next),
                        Err(error) => {
                            log.record(crate::diagnostics::Event::RelayRetry);
                            tracing::warn!(%error, "DERP replacement dial failed; reconnecting");
                        }
                    }
                    guard.abort();
                    break;
                }
            }
        }
    }
}

impl Pool {
    fn open(link: crate::derp::Link, input: mpsc::Sender<Input>, log: crate::diagnostics::Log) -> Self {
        let (tx, rx) = mpsc::channel(256);
        let (members, table) = tokio::sync::watch::channel(Vec::new());
        let (refresh, signal) = tokio::sync::watch::channel(());
        let task = tokio::spawn(async move {
            let rx = Arc::new(tokio::sync::Mutex::new(rx));
            let dial = || {
                let link = link.clone();
                async move {
                    match tokio::time::timeout(Duration::from_secs(15), link.connect()).await {
                        Ok(Ok(client)) => Ok(client),
                        Ok(Err(error)) => Err(error),
                        Err(_) => Err(anyhow::anyhow!("DERP connect timed out")),
                    }
                }
            };
            let session_link = link.clone();
            let session_rx = rx.clone();
            let session_table = table.clone();
            let session_input = input.clone();
            let session = move |client: ts_derp::DefaultClient| {
                let link = session_link.clone();
                let rx = session_rx.clone();
                let table = session_table.clone();
                let input = session_input.clone();
                async move {
                    let mut rx = rx.lock().await;
                    // Frames queued during an outage belong to expired probes or old routes.
                    while rx.try_recv().is_ok() {}
                    link.session(client, &mut rx, &table, &input).await
                }
            };
            supervise_sessions(
                log,
                dial,
                session,
                signal,
                Duration::from_secs(1),
                Duration::from_secs(3),
            )
            .await;
        });
        Self {
            tx,
            members,
            refresh,
            task,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BraidConfig, DEFAULT_EXIT_PROXY_PORT};
    use crate::crypto::PeerCrypto;
    use crate::derp;
    use crate::engine::backlog::Backlog;
    use crate::engine::channel::Channel;
    use crate::engine::updates::ReleaseDiscovery;
    use crate::engine::{EngineActor, ExitProxies, Peer};
    use crate::exit_node::ExitRouteManager;
    use crate::identity::Identity;
    use crate::lazy::LazyController;
    use crate::link_router::LinkRouter;
    use crate::sync::SignedExitCap;
    use crate::tun::{ChannelPacketDevice, PacketDevice};
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn make_peer(identity: &Identity, started: Instant) -> Peer {
        Peer {
            exit_cap: None,
            ip: Ipv4Addr::new(10, 173, 0, 21),
            crypto: PeerCrypto::new(identity.public_key()),
            paths: BTreeMap::new(),
            lazy_endpoints: BTreeMap::new(),
            next_rekey_attempt: started,
            control_session: None,
            sync: Default::default(),
            primary: None,
            link_epoch: 0,
        }
    }

    fn test_actor() -> EngineActor {
        let config = BraidConfig::from_yaml(
            "node: local\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.0.20\n",
        )
        .unwrap();
        let identity = Identity::from_seed([1; 32]);
        let peer_identity = Identity::from_seed([2; 32]);
        let started = Instant::now();
        let lazy = LazyController::new(
            config.lazy.clone(),
            BTreeSet::new(),
            Vec::new(),
            started,
        );
        let mut peers = BTreeMap::new();
        peers.insert("peer".to_owned(), make_peer(&peer_identity, started));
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
        EngineActor {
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
            backlog: Backlog::default(),
            tailscale_passive_until: started,
            next_exit_check: started,
            underlay_ips: BTreeSet::new(),
            direct_ips: BTreeSet::new(),
            config,
            config_path: None,
            identity,
            router: LinkRouter::new(0.15, 1024 * 1024, Duration::from_millis(150)),
            peers,
            overlay_peers: HashMap::new(),
            public_peers: HashMap::new(),
            channels,
            lazy,
            pinned_by: BTreeMap::new(),
            probe_active: BTreeSet::new(),
            wake_acks: BTreeMap::new(),
            input_tx,
            tun_tx,
            started,
            pings: Vec::new(),
            next_ping_seq: 1u64 << 63,
            meta_records: HashMap::new(),
            meta_signers: HashMap::new(),
            peer_announces: HashMap::new(),
            sync_generation: 1,
            membership: Default::default(),
            next_sync_check: started,
        }
    }

    fn route_for(peer: &str, server: &str, backups: &[&str]) -> derp::Route {
        derp::Route {
            server: server.to_owned(),
            backups: backups.iter().map(|value| (*value).to_owned()).collect(),
            peer: peer.to_owned(),
            key: derp::public(&Identity::from_seed([2; 32])),
        }
    }

    fn assert_no_derp_state(actor: &EngineActor) {
        assert!(actor.pools.is_empty());
        assert!(actor.destinations.is_empty());
        assert!(actor.mailboxes.is_empty());
        assert!(actor.peers["peer"].paths.is_empty());
        assert!(actor.underlay_ips.is_empty());
        assert!(actor.direct_ips.is_empty());
    }

    #[test]
    fn failed_preparation_leaves_no_state_for_invalid_key() {
        let mut actor = test_actor();
        let mut route = route_for("peer", "https://relay.example", &[]);
        route.key = "not-a-node-key".to_owned();
        assert!(actor.start_derp(route).is_err());
        assert_no_derp_state(&actor);
    }

    #[test]
    fn failed_preparation_leaves_no_state_for_self_relay() {
        let mut actor = test_actor();
        let mut route = route_for("peer", "https://relay.example", &[]);
        route.key = derp::public(&Identity::from_seed([1; 32]));
        assert!(actor.start_derp(route).is_err());
        assert_no_derp_state(&actor);
    }

    #[test]
    fn failed_preparation_leaves_no_state_for_duplicate_origin() {
        let mut actor = test_actor();
        let route = route_for(
            "peer",
            "https://relay.example",
            &["https://relay.example/"],
        );
        assert!(actor.start_derp(route).is_err());
        assert_no_derp_state(&actor);
    }

    #[test]
    fn failed_preparation_leaves_no_state_when_path_slots_are_full() {
        let mut actor = test_actor();
        for index in 0..MAX_PATHS_PER_PEER {
            let addr = SocketAddr::from(([192, 168, 1, index as u8 + 1], 1000));
            let path = Path::new(DriverKind::Direct, addr);
            actor
                .peers
                .get_mut("peer")
                .unwrap()
                .paths
                .insert(format!("existing/{index}"), path);
        }
        let before = actor.peers["peer"].paths.clone();
        let route = route_for("peer", "https://relay.example", &[]);
        assert!(actor.start_derp(route).is_err());
        assert!(actor.pools.is_empty());
        assert!(actor.destinations.is_empty());
        assert!(actor.mailboxes.is_empty());
        assert_eq!(actor.peers["peer"].paths.len(), before.len());
        assert!(
            actor
                .peers
                .get("peer")
                .unwrap()
                .paths
                .keys()
                .eq(before.keys())
        );
    }

    #[test]
    fn failed_preparation_after_first_origin_spawns_no_pool() {
        let mut actor = test_actor();
        let existing_id = "direct/derp@relay2.example";
        let existing = Path::new(
            DriverKind::Direct,
            SocketAddr::from(([192, 168, 1, 9], 1000)),
        );
        actor
            .peers
            .get_mut("peer")
            .unwrap()
            .paths
            .insert(existing_id.to_owned(), existing);
        let route = route_for(
            "peer",
            "https://relay1.example",
            &["https://relay2.example"],
        );
        assert!(actor.start_derp(route).is_err());
        assert!(actor.pools.is_empty());
        assert!(actor.destinations.is_empty());
        assert!(actor.mailboxes.is_empty());
        assert_eq!(actor.peers["peer"].paths.len(), 1);
        assert!(actor.peers["peer"].paths.contains_key(existing_id));
        assert!(actor.underlay_ips.is_empty());
        assert!(actor.direct_ips.is_empty());
    }

    #[tokio::test]
    async fn start_derp_allocates_non_colliding_addresses_across_calls() {
        let mut actor = test_actor();
        let key: Key = derp::public(&Identity::from_seed([2; 32]))
            .parse()
            .unwrap();
        let (tx, _rx) = mpsc::channel(1);
        let base = SocketAddr::from((Ipv4Addr::from(DERP_ADDR_BASE), 0));
        let skip = SocketAddr::from((Ipv4Addr::from(DERP_ADDR_BASE + 2), 0));
        actor
            .destinations
            .insert(base, (tx.clone(), key.clone(), "existing/a".to_owned()));
        actor
            .destinations
            .insert(skip, (tx, key, "existing/b".to_owned()));

        let route = route_for(
            "peer",
            "https://127.0.0.1",
            &["https://127.0.0.1:4443"],
        );
        actor.start_derp(route.clone()).unwrap();
        let first = actor.mailboxes["peer"].clone();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|addr| *addr != base && *addr != skip));
        assert_ne!(first[0], first[1]);
        assert_eq!(actor.destinations.len(), 4);
        assert_eq!(actor.pools.len(), 2);
        assert_eq!(actor.peers["peer"].paths.len(), 2);

        let peer_identity = Identity::from_seed([3; 32]);
        actor
            .peers
            .insert("peer2".to_owned(), make_peer(&peer_identity, actor.started));
        let mut route2 = route;
        route2.peer = "peer2".to_owned();
        actor.start_derp(route2).unwrap();
        let second = actor.mailboxes["peer2"].clone();
        assert_eq!(second.len(), 2);
        assert_eq!(actor.destinations.len(), 6);
        assert_eq!(actor.pools.len(), 2);
        assert_eq!(actor.peers["peer2"].paths.len(), 2);
        let mut addresses = first;
        addresses.extend(second);
        for (index, addr) in addresses.iter().enumerate() {
            assert!(*addr != base && *addr != skip);
            assert!(!addresses[..index].contains(addr));
        }
    }

    #[tokio::test]
    async fn bridge_refresh_reconnects_running_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_server = accepts.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                accepts_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    if stream.write_all(&[0u8; 32]).await.is_err() {
                        return;
                    }
                    let mut hello = [0u8; 57];
                    if stream.read_exact(&mut hello).await.is_err() {
                        return;
                    }
                    if stream.write_all(&[1]).await.is_err() {
                        return;
                    }
                    let mut buf = [0u8; 16];
                    loop {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                    }
                });
            }
        });

        let mut actor = test_actor();
        let route = Route {
            peer: "peer".to_owned(),
            grant: crate::relay::Grant::issue(relay_addr, &[0u8; 32], 0),
            side: 0,
        };
        actor.start_bridge(route).unwrap();

        timeout(Duration::from_secs(2), async {
            while accepts.load(Ordering::SeqCst) < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("bridge did not establish its initial connection");

        actor.bridge.as_ref().unwrap().refresh();

        timeout(Duration::from_secs(2), async {
            while accepts.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Bridge::refresh() did not reconnect the running bridge session");

        server.abort();
        actor.bridge.take();
    }

    #[tokio::test]
    async fn tcp_bridge_read_times_out_on_stalled_mid_frame_body() {
        use tokio::io::AsyncWriteExt;

        assert_eq!(BRIDGE_BODY_TIMEOUT, Duration::from_secs(15));
        assert_eq!(BRIDGE_WRITE_TIMEOUT, Duration::from_secs(10));

        let (mut writer, mut reader) = tokio::io::duplex(64);
        writer.write_u16(16).await.unwrap();
        writer.write_all(&[1, 2, 3]).await.unwrap();
        let started = Instant::now();
        let result = read_bridge_frame(
            &mut reader,
            Duration::from_millis(200),
            Duration::from_millis(50),
        )
        .await;
        assert!(result.is_err(), "stalled frame body should time out");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(40),
            "body timed out too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "stalled frame body hung: {elapsed:?}"
        );
        drop(writer);
    }

    #[tokio::test]
    async fn derp_pool_supervisor_recovers_from_panicked_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_signal_tx, signal) = tokio::sync::watch::channel(());
        let starts = Arc::new(AtomicUsize::new(0));
        let second_started = Arc::new(tokio::sync::Notify::new());
        let starts_session = starts.clone();
        let notify = second_started.clone();
        let supervisor = tokio::spawn(supervise_sessions(
            Default::default(),
            || async { Ok::<u8, anyhow::Error>(7) },
            move |_client: u8| {
                let attempt = starts_session.fetch_add(1, Ordering::SeqCst) + 1;
                let notify = notify.clone();
                async move {
                    if attempt == 1 {
                        panic!("injected DERP session panic");
                    }
                    notify.notify_one();
                    std::future::pending::<()>().await;
                    Ok(())
                }
            },
            signal,
            Duration::from_millis(10),
            Duration::from_millis(10),
        ));

        timeout(Duration::from_secs(2), second_started.notified())
            .await
            .expect("supervisor did not restart after a panicked DERP session");
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        supervisor.abort();
        let _ = supervisor.await;
    }

    #[tokio::test]
    async fn derp_pool_supervisor_drop_aborts_inner_session() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let (_signal_tx, signal) = tokio::sync::watch::channel(());
        let session_started = Arc::new(tokio::sync::Notify::new());
        let session_dropped = Arc::new(AtomicBool::new(false));
        let notify = session_started.clone();
        let dropped = session_dropped.clone();
        let supervisor = tokio::spawn(supervise_sessions(
            Default::default(),
            || async { Ok::<u8, anyhow::Error>(7) },
            move |_client: u8| {
                let notify = notify.clone();
                let dropped = dropped.clone();
                async move {
                    let _flag = DropFlag(dropped);
                    notify.notify_one();
                    std::future::pending::<()>().await;
                    Ok(())
                }
            },
            signal,
            Duration::from_millis(10),
            Duration::from_millis(10),
        ));

        timeout(Duration::from_secs(2), session_started.notified())
            .await
            .expect("supervisor did not start its session");
        // Dropping Pool aborts its supervisor task, which must also abort the
        // inner spawned session task instead of leaking it.
        supervisor.abort();
        let _ = supervisor.await;
        timeout(Duration::from_secs(2), async {
            while !session_dropped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("inner DERP session task was not aborted when supervisor dropped");
    }
}
