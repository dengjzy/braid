use super::*;
use crate::relay::Route;
use std::collections::HashSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
// An internal-only sentinel. Never advertise it in membership records.
pub(super) const ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
pub(super) struct Bridge {
    pub tx: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
    refresh: Option<tokio::sync::watch::Sender<()>>,
}
impl Bridge {
    pub(super) fn refresh(&self) {
        if let Some(tx) = &self.refresh {
            tx.send_replace(());
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl EngineActor {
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
                            let n = timeout(Duration::from_secs(90), r.read_u16()).await??;
                            ensure!(n > 0 && n <= 8192, "relay frame length");
                            let mut b = vec![0; n as usize];
                            r.read_exact(&mut b).await?;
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
                            w.write_u16(b.len() as u16).await?;
                            w.write_all(&b).await?;
                        }
                        Ok::<(), std::io::Error>(())
                    };
                    tokio::select! {_=read=>{},_=write=>{}}
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        self.bridge = Some(Bridge {
            tx,
            task,
            refresh: None,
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
                .or_insert_with(|| Pool::open(link, input.clone()));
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
impl Pool {
    fn open(link: crate::derp::Link, input: mpsc::Sender<Input>) -> Self {
        let (tx, mut rx) = mpsc::channel(256);
        let (members, table) = tokio::sync::watch::channel(Vec::new());
        let (refresh, mut signal) = tokio::sync::watch::channel(());
        let task = tokio::spawn(async move {
            let dial = || tokio::time::timeout(Duration::from_secs(15), link.connect());
            let mut ready = None;
            loop {
                let client = match ready.take() {
                    Some(c) => c,
                    None => match dial().await {
                        Ok(Ok(c)) => c,
                        _ => {
                            tokio::select! {_=signal.changed()=>{},_=tokio::time::sleep(Duration::from_secs(3))=>{}}
                            continue;
                        }
                    },
                };
                // Frames queued during an outage belong to expired probes or old routes.
                while rx.try_recv().is_ok() {}
                let session = link.session(client, &mut rx, &table, &input);
                tokio::pin!(session);
                loop {
                    tokio::select! {
                        result=&mut session=>{
                            if let Err(error)=result{tracing::warn!(%error,"DERP session ended");}
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            break;
                        }
                        _=signal.changed()=>{
                            // Keep forwarding while the replacement handshake is in flight.
                            tokio::select!{
                                _=&mut session=>break,
                                result=dial()=>if let Ok(Ok(next))=result{ready=Some(next);break}
                            }
                        }
                    }
                }
            }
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
            peer_synced_gen: HashMap::new(),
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
}
