use super::*;
use braid_proto::{channel::FLAG_RELAY_PATH, rpc::StartParams};
use std::{collections::VecDeque, io};
use tokio::{
    sync::{mpsc, Mutex},
    task::JoinHandle,
};
type Out = (SocketAddrV4, Vec<u8>);
type In = (SocketAddrV4, Vec<u8>, u8);

// Only these static descriptions may cross the native runtime boundary.
// Neither packet contents nor arbitrary SDK errors are safe diagnostics.
#[derive(Debug)]
struct ControllerFailure(&'static str);
impl std::fmt::Display for ControllerFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ControllerFailure {}

pub struct Engine {
    addr: SocketAddrV4,
    worker: JoinHandle<Result<()>>,
    tx: mpsc::Sender<Out>,
    rx: Mutex<mpsc::Receiver<In>>,
}
pub async fn open(params: &StartParams) -> Result<Engine> {
    let raw = params
        .driver_config
        .get("network_id")
        .and_then(|s| s.as_str())
        .context("missing network_id")?;
    ensure!(
        raw.len() == 16 && raw.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid network_id"
    );
    let net = u64::from_str_radix(raw, 16)?;
    ensure!(
        net >> 24 != 0 && !params.state_dir.is_empty() && params.listen_port != 0,
        "invalid ZeroTier configuration"
    );
    let path = std::path::PathBuf::from(&params.state_dir);
    static PORT: std::sync::OnceLock<PortHint> = std::sync::OnceLock::new();
    let (me, saved) =
        tokio::task::spawn_blocking(move || Local::load(&path).map(|me| (me, port::read(&path))))
            .await??;
    let hint =
        PORT.get_or_init(|| PortHint(std::sync::Mutex::new(saved.map(|port| (me.id, port)))));
    let roots = roots(&me)?;
    let mut node = Node::connect_with_hint(me, roots, hint).await?;
    if let Some(v) = params.driver_config.get("relay_only") {
        node.relay_only = v.as_bool().context("relay_only must be a boolean")?;
    }
    let bound = node.udp.local_addr()?.port();
    let cfg = node.config(net).await.inspect_err(|error| {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::TimedOut)
        {
            // Keep the socket for the whole retry window. If it never
            // worked, let the next generation try a fresh NAT mapping.
            hint.forget(node.me.id, bound);
        }
    })?;
    let engine = Engine::start(node, cfg, params.listen_port).await?;
    if saved != Some(bound) {
        let path = std::path::PathBuf::from(&params.state_dir);
        let _ = tokio::task::spawn_blocking(move || port::save(&path, bound)).await;
    }
    Ok(engine)
}
impl Engine {
    pub const DETAIL: &'static str = "ZeroTier Rust IPv4/UDP";
    pub(super) async fn start(node: Node, cfg: Policy, port: u16) -> Result<Self> {
        let addr = SocketAddrV4::new(cfg.ip, port);
        node.announce(&cfg).await?;
        let (tx, out) = mpsc::channel(128);
        let (input, rx) = mpsc::channel(128);
        let worker = tokio::spawn(run(node, cfg, addr, out, input));
        Ok(Self {
            addr,
            tx,
            rx: Mutex::new(rx),
            worker,
        })
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.addr.into()
    }
    pub fn is_online(&self) -> bool {
        !self.worker.is_finished()
    }
    pub async fn shutdown(&mut self) -> Result<()> {
        self.shutdown_with_reason().await;
        Ok(())
    }
    pub async fn shutdown_with_reason(&mut self) -> Option<&'static str> {
        self.worker.abort();
        let error = (&mut self.worker).await.ok()?.err()?;
        error.downcast_ref::<ControllerFailure>().map(|e| e.0)
    }
    pub async fn send_to(&self, data: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(dst) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if data.len() > 1380 || dst.port() == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.tx
            .try_send((dst, data.to_vec()))
            .map_err(|_| io::ErrorKind::WouldBlock.into())
    }
    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, u8)> {
        let (src, p, flag) = self
            .rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?;
        if p.len() > buf.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        buf[..p.len()].copy_from_slice(&p);
        Ok((p.len(), src.into(), flag))
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        self.worker.abort()
    }
}
struct Route {
    // Start with a pinned root that answered WHOIS. Prefer the one
    // that actually delivered the peer's verified ownership proof.
    relay: SocketAddr,
    key: Key,
    ip: Option<Ipv4Addr>,
    last: Instant,
    reply_at: Option<Instant>,
    arp_at: Option<Instant>,
    direct: DirectPath,
    rendezvous: Option<(SocketAddr, Instant)>,
}

// The router can leave a secondary channel idle for 20s. Verify the existing
// UDP mapping before its 5s deadline rather than extending a dead path.
const DIRECT_TTL: Duration = Duration::from_secs(5);
const KEEPALIVE: Duration = Duration::from_secs(2);
const RETRY_UNTIL: Duration = Duration::from_secs(20);
const CHALLENGE_TTL: Duration = Duration::from_secs(8);
const MAX_CHALLENGES: usize = 4;

#[derive(Default)]
struct DirectPath {
    verified: Option<(SocketAddr, Instant)>,
    // A private address advertisement can race the root's public endpoint.
    // Match each reply against the address AND nonce that were challenged.
    pending: VecDeque<(SocketAddr, [u8; 8], Instant)>,
}

impl DirectPath {
    fn active(&self, now: Instant) -> Option<SocketAddr> {
        self.verified
            .filter(|(_, last)| now.duration_since(*last) < DIRECT_TTL)
            .map(|(addr, _)| addr)
    }

    fn maintenance_target(&self, now: Instant) -> Option<SocketAddr> {
        let (addr, last) = self.verified?;
        let age = now.duration_since(last);
        if !(KEEPALIVE..RETRY_UNTIL).contains(&age) {
            return None;
        }
        // While falling back to the relay, retry the last proven endpoint
        // at most every three seconds. A send never refreshes the deadline.
        if age >= DIRECT_TTL
            && self
                .pending
                .iter()
                .any(|&(a, _, t)| a == addr && now.duration_since(t) < Duration::from_secs(3))
        {
            return None;
        }
        Some(addr)
    }

    fn allow_probe(&self, addr: SocketAddr, now: Instant) -> bool {
        !self
            .pending
            .iter()
            .any(|&(a, _, t)| a == addr && now.duration_since(t) < Duration::from_millis(500))
    }

    fn track(&mut self, addr: SocketAddr, nonce: [u8; 8], now: Instant) {
        if self.pending.len() == MAX_CHALLENGES {
            self.pending.pop_front();
        }
        self.pending.push_back((addr, nonce, now));
    }

    fn confirm(&mut self, addr: SocketAddr, nonce: &[u8], now: Instant) {
        if self.pending.iter().any(|&(a, iv, sent)| {
            a == addr && iv == nonce && now.duration_since(sent) < CHALLENGE_TTL
        }) {
            self.verified = Some((addr, now));
            self.pending.clear();
        }
    }
}
struct Query {
    time: Instant,
    dst: Id,
    verb: u8,
    ip: Option<Ipv4Addr>,
    peer: Option<Id>,
}
const QUERY_INTERVAL: Duration = Duration::from_secs(3);
const MAX_QUERIES: usize = 128;
struct Pending {
    started: Instant,
    next_gather: Instant,
    packets: VecDeque<Out>,
}
impl Pending {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            next_gather: now,
            packets: VecDeque::new(),
        }
    }
}
struct Mesh {
    routes: HashMap<Id, Route>,
    requests: HashMap<[u8; 8], Query>,
    replay: VecDeque<(Id, [u8; 8])>,
    pending: HashMap<Ipv4Addr, Pending>,
    next_lookup: Instant,
}
impl Route {
    fn destination(&self, n: &Node) -> SocketAddr {
        self.direct
            .active(Instant::now())
            .filter(|_| !n.relay_only)
            .unwrap_or(self.relay)
    }
    async fn challenge_path(&mut self, n: &Node, id: Id, addr: SocketAddr) -> Result<()> {
        if self.direct.active(Instant::now()).is_some() {
            return Ok(());
        }
        self.probe(n, id, addr).await
    }
    async fn probe(&mut self, n: &Node, id: Id, addr: SocketAddr) -> Result<()> {
        let now = Instant::now();
        if n.relay_only
            || self.ip.is_none()
            || !valid_target(addr)
            || !self.direct.allow_probe(addr, now)
        {
            return Ok(());
        }
        let probe = n.me.packet(id, 8, &[], &self.key);
        n.udp.send_to(&probe, addr).await?;
        self.direct.track(addr, probe[..8].try_into()?, now);
        Ok(())
    }
}
impl Mesh {
    fn new() -> Self {
        Self {
            routes: HashMap::new(),
            requests: HashMap::new(),
            replay: VecDeque::new(),
            pending: HashMap::new(),
            next_lookup: Instant::now(),
        }
    }
    fn begin_query(&mut self, ip: Option<Ipv4Addr>, peer: Option<Id>, now: Instant) -> bool {
        if self.requests.len() >= MAX_QUERIES
            || self.requests.values().any(|r| r.ip == ip && r.peer == peer)
        {
            return false;
        }
        if peer.is_none() {
            // GATHER can succeed before the candidate sends its credentials.
            // Keep the cooldown with the address, across completed requests.
            let Some(pending) = ip.and_then(|ip| self.pending.get_mut(&ip)) else {
                return false;
            };
            if now < pending.next_gather {
                return false;
            }
            pending.next_gather = now + QUERY_INTERVAL;
        }
        true
    }
    async fn request(
        &mut self,
        n: &Node,
        c: &Policy,
        ip: Option<Ipv4Addr>,
        peer: Option<Id>,
    ) -> Result<()> {
        let now = Instant::now();
        if !self.begin_query(ip, peer, now) {
            return Ok(());
        }
        // Each root can know a different subset of peers. Query them
        // independently, preserving the existing global and per-IP limits.
        let (verb, data) = match peer {
            Some(id) => (4, id.to_vec()),
            None => (13, gather(c, ip.unwrap())),
        };
        let controller =
            (peer.is_none() && c.ctrl != n.root.id).then_some((c.ctrl, &c.key, n.root.addr));
        for (dst, key, addr) in controller
            .into_iter()
            .chain(n.relays().map(|r| (r.id, &r.key, r.addr)))
        {
            if self.requests.len() >= MAX_QUERIES {
                break;
            }
            let p = n.me.packet(dst, verb, &data, key);
            self.requests.insert(
                p[..8].try_into()?,
                Query {
                    time: now,
                    dst,
                    verb,
                    ip,
                    peer,
                },
            );
            if let Err(e) = n.udp.send_to(&p, addr).await {
                self.requests.remove(&p[..8]);
                if addr == n.root.addr {
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }
    async fn credentials(n: &Node, c: &Policy, id: Id, r: &Route) -> Result<()> {
        n.udp
            .send_to(&n.me.packet(id, 10, &c.credentials(), &r.key), r.relay)
            .await?;
        Ok(())
    }
    async fn discover(n: &Node, c: &Policy, id: Id, r: &Route, ip: Option<Ipv4Addr>) -> Result<()> {
        Self::credentials(n, c, id, r).await?;
        // Ethernet stacks send their ownership proof when sending a frame,
        // not necessarily in response to our credentials. Never send queued
        // UDP payloads until Policy::owner has independently verified the IP.
        if let Some(ip) = ip {
            let query = arp::query(c.net, n.me.id, c.ip, ip);
            n.udp
                .send_to(&n.me.packet(id, 14, &query, &r.key), r.relay)
                .await?;
        }
        Ok(())
    }
    async fn advertise(n: &Node, id: Id, r: &Route) -> Result<()> {
        if !n.relay_only {
            let probe = UdpSocket::bind("0.0.0.0:0").await?;
            probe.connect(r.relay).await?;
            if let SocketAddr::V4(a) = probe.local_addr()? {
                let mut paths = vec![0, 1, 0, 0, 0, 4, 6];
                paths.extend(a.ip().octets());
                paths.extend(n.udp.local_addr()?.port().to_be_bytes());
                n.udp
                    .send_to(&n.me.packet(id, 16, &paths, &r.key), r.relay)
                    .await?;
            }
        }
        Ok(())
    }
    async fn transmit(
        &self,
        n: &Node,
        c: &Policy,
        local: SocketAddrV4,
        dst: SocketAddrV4,
        data: &[u8],
    ) -> Result<bool> {
        let Some((id, r)) = self.routes.iter().find(|(_, r)| r.ip == Some(*dst.ip())) else {
            return Ok(false);
        };
        let addr = r.destination(n);
        #[cfg(test)]
        eprintln!("transmit data via root={}", addr == r.relay);
        let p = braid_zt_wire::frame(
            n.me.id,
            *id,
            c.net,
            &braid_udp4::encode(local, dst, data),
            &r.key,
        )
        .context("invalid frame")?;
        n.udp.send_to(&p, addr).await?;
        Ok(true)
    }
    async fn packet(
        &mut self,
        n: &Node,
        c: &Policy,
        local: SocketAddrV4,
        src: SocketAddr,
        mut p: Vec<u8>,
        input: &mpsc::Sender<In>,
    ) -> Result<()> {
        ensure!(p.len() >= 28 && p[8..13] == n.me.id, "wrong packet");
        let id: Id = p[13..18].try_into()?;
        ensure!(id != n.me.id, "self");
        let via_root = n.relays().any(|r| r.addr == src);
        let relayed = via_root || p[18] & 7 != 0;
        // Answering a direct peer HELLO confirms a path the native peer
        // will then prefer for data. In relay-only mode never confirm it.
        if n.relay_only && !relayed && id != n.root.id && id != c.ctrl {
            return Ok(());
        }
        let iv: [u8; 8] = p[..8].try_into()?;
        let root = n.relays().find(|r| r.id == id);
        let key = if let Some(r) = root {
            ensure!(src == r.addr, "wrong root endpoint");
            &r.key
        } else if id == c.ctrl {
            &c.key
        } else if let Some(route) = self.routes.get(&id) {
            &route.key
        } else {
            #[cfg(test)]
            eprintln!(
                "unrecognized peer len {} srcroot {} hops {}",
                p.len(),
                via_root,
                p[18] & 7
            );
            if self.next_lookup <= Instant::now()
                && self.routes.len() < 128
                && (p[27] == 1 || (p.len() >= 270 && p[18] & 8 != 0))
            {
                self.next_lookup = Instant::now() + Duration::from_millis(250);
                self.request(n, c, None, Some(id)).await?;
            }
            return Ok(());
        };
        decode(&mut p, key)?;
        ensure!(!self.replay.contains(&(id, iv)), "replayed packet");
        if self.replay.len() >= 2048 {
            self.replay.pop_front();
        }
        self.replay.push_back((id, iv));
        let data = &p[28..];
        #[cfg(test)]
        eprintln!(
            "received {} bytes verb {} via root={}",
            data.len(),
            p[27],
            via_root
        );
        if p[27] == 3 && data.len() >= 9 {
            let nonce: [u8; 8] = data[1..9].try_into()?;
            if let Some(q) = self.requests.get(&nonce) {
                ensure!(id == q.dst && data[0] == q.verb, "reply mismatch");
                let q = self.requests.remove(&nonce).unwrap();
                let d = &data[9..];
                if let Some(peer) = q.peer {
                    ensure!(d.len() >= 71 && d[..5] == peer && d[5] == 0, "invalid peer");
                    let relay = root.context("WHOIS requires a known root")?.addr;
                    if let Some(r) = self.routes.get(&peer) {
                        // Another root can know the identity without having
                        // a working path. Probe with the existing key only.
                        if r.ip.is_none() && r.relay != relay {
                            let proof = n.me.packet(peer, 10, &c.credentials(), &r.key);
                            n.udp.send_to(&proof, relay).await?;
                        }
                        return Ok(());
                    }
                    if self.routes.len() >= 128 {
                        return Ok(());
                    }
                    let route = Route {
                        relay,
                        key: n.me.agree(&d[6..70])?,
                        ip: None,
                        last: Instant::now(),
                        reply_at: None,
                        arp_at: None,
                        direct: DirectPath::default(),
                        rendezvous: None,
                    };
                    Self::discover(n, c, peer, &route, q.ip).await?;
                    self.routes.insert(peer, route);
                } else if let Some(ip) = q.ip {
                    if !self.pending.contains_key(&ip) {
                        return Ok(());
                    }
                    ensure!(d.len() >= 24 && d[..18] == group(c.net, ip), "bad gather");
                    for entry in d[24..].chunks_exact(5).take(4) {
                        let peer: Id = entry.try_into()?;
                        if peer == n.me.id || peer == c.ctrl || n.relays().any(|r| peer == r.id) {
                            continue;
                        }
                        if let Some(r) = self.routes.get(&peer) {
                            Self::discover(n, c, peer, r, Some(ip)).await?
                        } else {
                            self.request(n, c, Some(ip), Some(peer)).await?;
                        }
                    }
                }
                return Ok(());
            }
        }
        if !n.relay_only && root.is_some() && p[27] == 5 && data.len() >= 13 && data[8] == 4 {
            let target: Id = data[1..6].try_into()?;
            let addr = SocketAddr::from((
                [data[9], data[10], data[11], data[12]],
                u16::from_be_bytes([data[6], data[7]]),
            ));
            if let Some(r) = self.routes.get_mut(&target) {
                if r.ip.is_none() && valid_target(addr) {
                    // Keep one authenticated hint until ownership is known.
                    // Do not contact the endpoint before verifying the peer.
                    r.rendezvous = Some((addr, Instant::now()));
                } else {
                    r.challenge_path(n, target, addr).await?;
                }
            }
            return Ok(());
        }
        if let Some(reply) = n.me.path_reply(&p, key) {
            n.udp.send_to(&reply, src).await?;
            if !relayed {
                if let Some(r) = self.routes.get_mut(&id) {
                    r.challenge_path(n, id, src).await?;
                }
            }
            return Ok(());
        }
        let Some(r) = self.routes.get_mut(&id) else {
            return Ok(());
        };
        if !relayed
            && !n.relay_only
            && r.ip.is_some()
            && p[27] == 3
            && data.len() >= 9
            && data[0] == 8
        {
            r.direct.confirm(src, &data[1..9], Instant::now());
        }
        if !n.relay_only
            && p[27] == 16
            && data.len() == 13
            && data[..7] == [0, 1, 0, 0, 0, 4, 6]
            && r.ip.is_some()
        {
            let ip = Ipv4Addr::new(data[7], data[8], data[9], data[10]);
            let port = u16::from_be_bytes([data[11], data[12]]);
            r.challenge_path(n, id, SocketAddr::new(ip.into(), port))
                .await?;
        }
        if p[27] == 10 {
            let ip = c.owner(id, data)?;
            ensure!(ip != c.ip, "conflicting peer address");
            if via_root && r.ip.is_none() {
                r.relay = src;
            }
            // Retry asymmetrical discovery without endlessly echoing certificates.
            if r.ip != Some(ip)
                || r.reply_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
            {
                r.reply_at = Some(Instant::now());
                Self::credentials(n, c, id, r).await?;
                Self::advertise(n, id, r).await?;
            }
            r.ip = Some(ip);
            r.last = Instant::now();
            if let Some((addr, _)) = r
                .rendezvous
                .take()
                .filter(|(_, t)| t.elapsed() < CHALLENGE_TTL)
            {
                let _ = r.challenge_path(n, id, addr).await;
            }
            if let Some(pending) = self.pending.remove(&ip) {
                for (dst, bytes) in pending.packets {
                    self.transmit(n, c, local, dst, &bytes).await?;
                }
            }
        } else if p[27] == 14 || (p[27] == 6 && data.get(8..10) == Some(&[8, 6])) {
            let Some(request) = arp::request(p[27], data, c.net, id, c.ip, r.ip) else {
                return Ok(());
            };
            if r.arp_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
            {
                return Ok(());
            }
            let (verb, body) = if let arp::Request::Verified(owner) = request {
                (6, arp::reply(c.net, n.me.id, c.ip, id, owner))
            } else {
                // The first credentials packet can precede WHOIS. Ask for
                // another copy instead of learning an address from ARP.
                let mut error = vec![p[27]];
                error.extend(iv);
                error.push(6); // ERROR_NEED_MEMBERSHIP_CERTIFICATE
                error.extend(c.net.to_be_bytes());
                (2, error)
            };
            r.arp_at = Some(Instant::now());
            n.udp
                .send_to(&n.me.packet(id, verb, &body, &r.key), r.destination(n))
                .await?;
        } else if p[27] == 6
            && data.len() >= 10
            && word_net(data) == c.net
            && data[8..10] == [8, 0]
            && p[18] & 8 != 0
        {
            if let Some((from, msg)) = braid_udp4::decode(&data[10..], local) {
                ensure!(r.ip == Some(*from.ip()), "unverified source");
                let flags = if relayed { FLAG_RELAY_PATH } else { 0 };
                if flags == 0 {
                    let now = Instant::now();
                    if r.direct.active(now) == Some(src) {
                        r.direct.verified = Some((src, now));
                    } else {
                        let _ = r.challenge_path(n, id, src).await;
                    }
                }
                let _ = input.try_send((from, msg.to_vec(), flags));
            }
        }
        Ok(())
    }
}
fn valid_target(addr: SocketAddr) -> bool {
    matches!(addr,SocketAddr::V4(a) if a.port()>=1024 && !a.ip().is_loopback() && !a.ip().is_broadcast() && !a.ip().is_multicast() && !a.ip().is_link_local() && !a.ip().is_unspecified())
}
fn word_net(d: &[u8]) -> u64 {
    u64::from_be_bytes(d[..8].try_into().unwrap())
}

struct Renewal {
    updated: Instant,
    pending: Vec<[u8; 8]>,
}

impl Renewal {
    fn new(updated: Instant) -> Self {
        Self {
            updated,
            pending: Vec::new(),
        }
    }
    fn due(&self, now: Instant, tick: u64) -> Result<bool> {
        let age = now.duration_since(self.updated);
        ensure!(
            age < Duration::from_secs(150),
            ControllerFailure("ZeroTier controller refresh timed out")
        );
        Ok(age >= Duration::from_secs(90) && tick.is_multiple_of(10))
    }
    fn track(&mut self, nonce: [u8; 8]) {
        // One request per ten seconds between ages 90 and 150. Retain
        // earlier attempts for late replies, until a verified renewal.
        if self.pending.len() == 6 {
            self.pending.remove(0);
        }
        self.pending.push(nonce);
    }
    fn matches(&self, packet: &[u8]) -> bool {
        packet.get(28) == Some(&11)
            && self
                .pending
                .iter()
                .any(|iv| packet.get(29..37) == Some(iv.as_slice()))
    }
}

// Windows can report an earlier UDP port-unreachable on the next receive.
// A stale peer endpoint must not close the shared socket. Keep the retry
// deadline across select! cancellations so sends and timers stay responsive.
#[derive(Default)]
pub(super) struct UdpReceive {
    retry: Option<(Instant, Duration)>,
}

impl UdpReceive {
    fn observe(
        &mut self,
        result: io::Result<(usize, SocketAddr)>,
        now: Instant,
    ) -> io::Result<Option<(usize, SocketAddr)>> {
        match result {
            Ok(packet) => {
                self.retry = None;
                Ok(Some(packet))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                ) =>
            {
                let delay = self.retry.map_or(Duration::from_millis(2), |(_, delay)| {
                    (delay * 2).min(Duration::from_millis(64))
                });
                self.retry = Some((now + delay, delay));
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) async fn recv_from(
        &mut self,
        udp: &UdpSocket,
        buf: &mut [u8],
    ) -> io::Result<(usize, SocketAddr)> {
        loop {
            if let Some((deadline, _)) = self.retry {
                tokio::time::sleep_until(deadline).await;
            }
            let result = udp.recv_from(buf).await;
            if let Some(packet) = self.observe(result, Instant::now())? {
                return Ok(packet);
            }
        }
    }
}

async fn run(
    mut n: Node,
    mut c: Policy,
    local: SocketAddrV4,
    mut out: mpsc::Receiver<Out>,
    input: mpsc::Sender<In>,
) -> Result<()> {
    let mut m = Mesh::new();
    let mut receive = UdpReceive::default();
    let mut buf = [0; fragments::MAX_PACKET + 1];
    let mut packets = fragments::Packets::default();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut age = 0u64;
    let mut renewal = Renewal::new(Instant::now());
    loop {
        enum Event {
            Send(Option<Out>),
            Receive(io::Result<(usize, SocketAddr)>),
            Tick,
        }
        let event = tokio::select! {
            msg=out.recv()=>Event::Send(msg),
            result=receive.recv_from(&n.udp, &mut buf)=>Event::Receive(result),
            _=tick.tick()=>Event::Tick,
        };
        match event {
            Event::Send(msg) => {
                let Some((dst, data)) = msg else {
                    return Ok(());
                };
                if !m.transmit(&n, &c, local, dst, &data).await? && m.pending.len() < 64 {
                    let pending = m
                        .pending
                        .entry(*dst.ip())
                        .or_insert_with(|| Pending::new(Instant::now()));
                    if pending.packets.len() < 8 {
                        pending.packets.push_back((dst, data));
                    }
                    m.request(&n, &c, Some(*dst.ip()), None).await?;
                }
            }
            Event::Receive(result) => {
                let (len, src) = result?;
                let Some(packet) = packets.accept(n.me.id, src, &buf[..len]) else {
                    continue;
                };
                // A slower root may finish its handshake after the first
                // signed configuration. It cannot supply peer routes yet.
                if let Some((root, state)) = n.standby.iter_mut().find(|(r, s)| {
                    matches!(s, RootCheck::Hello(_)) && r.addr == src && packet[13..18] == r.id
                }) {
                    let mut response = packet;
                    if decode(&mut response, &root.key).is_ok() {
                        if let Some(reply) = n.me.path_reply(&response, &root.key) {
                            let _ = n.udp.send_to(&reply, src).await;
                        } else {
                            state.observe(&response, c.ctrl, None);
                        }
                    }
                    continue;
                }
                if packet[13..18] == c.ctrl {
                    let mut control = packet.clone();
                    if decode(&mut control, &c.key).is_ok() {
                        #[cfg(test)]
                        eprintln!(
                            "controller packet verb {}, len {}",
                            control[27],
                            control.len()
                        );
                        let reply = renewal.matches(&control);
                        if reply && control[27] == 2 {
                            anyhow::bail!(ControllerFailure(
                                "ZeroTier controller rejected renewal"
                            ));
                        }
                        if control[27] == 12 || (reply && control[27] == 3) {
                            let start = if control[27] == 12 { 28 } else { 37 };
                            let updated = Policy::load(
                                &control[start..],
                                c.net,
                                n.me.id,
                                c.pk,
                                c.key.clone(),
                            )
                            .context(ControllerFailure(
                                "ZeroTier controller configuration failed validation",
                            ))?;
                            #[cfg(test)]
                            eprintln!("policy delta {} reply={reply}", updated.ts.abs_diff(c.ts));
                            if updated.ts > c.ts || (reply && updated.ts == c.ts) {
                                ensure!(
                                    updated.ip == c.ip,
                                    ControllerFailure("ZeroTier managed address changed")
                                );
                                c = updated;
                                renewal = Renewal::new(Instant::now());
                                #[cfg(test)]
                                eprintln!(
                                    "signed configuration refreshed reply={reply} fragmented={}",
                                    control[18] & 0x40 != 0
                                );
                            }
                            continue;
                        }
                    }
                }
                let _ = m.packet(&n, &c, local, src, packet, &input).await;
            }
            Event::Tick => {
                age += 1;
                packets.expire();
                m.requests.retain(|_, q| q.time.elapsed() < QUERY_INTERVAL);
                m.pending
                    .retain(|_, p| p.started.elapsed() < Duration::from_secs(20));
                m.routes
                    .retain(|_, r| r.last.elapsed() < Duration::from_secs(120));
                if !n.relay_only {
                    let now = Instant::now();
                    for (id, r) in &mut m.routes {
                        if let Some(addr) = r.direct.maintenance_target(now) {
                            // An optional direct probe must never take down the relay.
                            let _ = r.probe(&n, *id, addr).await;
                        }
                    }
                }
                for ip in m.pending.keys().copied().collect::<Vec<_>>() {
                    m.request(&n, &c, Some(ip), None).await?;
                }
                if age % 3 == 0 {
                    for (id, r) in &m.routes {
                        // Candidate packets may arrive before proof of membership.
                        if !n.relay_only
                            && r.ip.is_some()
                            && r.direct.active(Instant::now()).is_none()
                            && (age % 30 == 0
                                || (age % 6 == 0 && r.last.elapsed() < Duration::from_secs(24)))
                        {
                            Mesh::advertise(&n, *id, r).await?;
                        }
                        if (r.ip.is_none() && r.last.elapsed() < Duration::from_secs(18))
                            || (r.ip.is_some() && age % 60 == 0)
                        {
                            Mesh::credentials(&n, &c, *id, r).await?;
                        }
                    }
                }
                if age % 15 == 0 {
                    n.refresh_roots().await?;
                    n.announce(&c).await?;
                }
                if renewal.due(Instant::now(), age)? {
                    if !renewal.pending.is_empty() {
                        n.introduce_controller(c.ctrl, &c.key).await?;
                    }
                    let message = n.me.packet(c.ctrl, 11, &metadata(c.net), &c.key);
                    #[cfg(test)]
                    eprintln!("requesting config");
                    renewal.track(message[..8].try_into()?);
                    n.udp.send_to(&message, n.root.addr).await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_peer_errors_back_off_until_a_packet_arrives() -> io::Result<()> {
        use io::ErrorKind::{ConnectionRefused, ConnectionReset};

        let mut receive = UdpReceive::default();
        let mut now = Instant::now();
        for (i, ms) in [2, 4, 8, 16, 32, 64, 64, 64].into_iter().enumerate() {
            let kind = [ConnectionReset, ConnectionRefused][i % 2];
            assert_eq!(receive.observe(Err(kind.into()), now)?, None);
            let delay = Duration::from_millis(ms);
            now += delay;
            assert_eq!(receive.retry, Some((now, delay)));
        }

        let packet = (512, SocketAddr::from(([192, 0, 2, 7], 9993)));
        assert_eq!(receive.observe(Ok(packet), now)?, Some(packet));
        assert_eq!(receive.retry, None);
        assert_eq!(receive.observe(Err(ConnectionRefused.into()), now)?, None);
        let delay = Duration::from_millis(2);
        assert_eq!(receive.retry, Some((now + delay, delay)));
        Ok(())
    }

    #[test]
    fn udp_socket_failure_still_propagates_after_a_peer_error() {
        let now = Instant::now();
        let mut receive = UdpReceive::default();
        let reset = io::ErrorKind::ConnectionReset;
        assert_eq!(receive.observe(Err(reset.into()), now).unwrap(), None);
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::NotConnected] {
            let err = receive.observe(Err(kind.into()), now).unwrap_err();
            assert_eq!(err.kind(), kind);
        }
    }

    #[test]
    fn direct_expiry_is_not_extended_by_unanswered_maintenance() {
        let now = Instant::now();
        let endpoint = SocketAddr::from(([192, 0, 2, 7], 9993));
        let mut path = DirectPath::default();
        path.track(endpoint, [1; 8], now);
        path.confirm(endpoint, &[1; 8], now);
        assert_eq!(path.active(now), Some(endpoint));
        assert_eq!(path.maintenance_target(now + Duration::from_secs(1)), None);
        for s in 2..5 {
            let tick = now + Duration::from_secs(s);
            assert_eq!(path.maintenance_target(tick), Some(endpoint));
            path.track(endpoint, [s as u8; 8], tick);
        }
        assert_eq!(path.active(now + DIRECT_TTL), None);
        assert_eq!(path.maintenance_target(now + DIRECT_TTL), None);
        let retry = now + Duration::from_secs(7);
        assert_eq!(path.maintenance_target(retry), Some(endpoint));
        assert_eq!(path.maintenance_target(now + RETRY_UNTIL), None);
        path.confirm(endpoint, &[4; 8], now + RETRY_UNTIL);
        assert_eq!(path.active(now + RETRY_UNTIL), None);
    }

    #[test]
    fn public_and_lan_challenges_are_independent_and_bounded() {
        let now = Instant::now();
        let wan = SocketAddr::from(([192, 0, 2, 7], 9993));
        let lan = SocketAddr::from(([10, 0, 0, 7], 9993));
        let mut path = DirectPath::default();
        path.track(wan, [1; 8], now);
        assert!(!path.allow_probe(wan, now));
        assert!(path.allow_probe(lan, now));
        path.track(lan, [2; 8], now);
        path.confirm(lan, &[1; 8], now);
        path.confirm(wan, &[3; 8], now);
        assert_eq!(path.active(now), None);
        path.confirm(wan, &[1; 8], now);
        path.confirm(lan, &[2; 8], now);
        assert_eq!(path.active(now), Some(wan));
        assert!(path.pending.is_empty());
        for i in 0..20 {
            path.track(lan, [i; 8], now);
        }
        assert_eq!(path.pending.len(), MAX_CHALLENGES);
    }

    #[tokio::test]
    async fn shutdown_only_reports_safe_controller_failures() {
        let now = Instant::now();
        let expired = Renewal::new(now)
            .due(now + Duration::from_secs(150), 150)
            .unwrap_err();
        for (error, reason) in [
            (expired, Some("ZeroTier controller refresh timed out")),
            (anyhow::anyhow!("untrusted details"), None),
        ] {
            let mut engine = Engine {
                addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7734),
                worker: tokio::spawn(async move { Err(error) }),
                tx: mpsc::channel(1).0,
                rx: Mutex::new(mpsc::channel(1).1),
            };
            while engine.is_online() {
                tokio::task::yield_now().await;
            }
            assert_eq!(engine.shutdown_with_reason().await, reason);
        }
    }

    #[test]
    fn delayed_refresh_is_valid_only_in_the_current_cycle() -> Result<()> {
        let now = Instant::now();
        let mut renewal = Renewal::new(now);
        let mut reply = vec![0; 28];
        reply.push(11);
        reply.extend([1; 8]);
        assert!(!renewal.matches(&reply));
        assert!(!renewal.due(now + Duration::from_secs(89), 90)?);
        for i in 1..=6 {
            let age = 80 + 10 * i;
            assert!(renewal.due(now + Duration::from_secs(age), age)?);
            renewal.track([i as u8; 8]);
        }
        assert!(renewal.matches(&reply));
        assert!(!renewal.matches(&reply[..36]));
        reply[28] = 13;
        assert!(!renewal.matches(&reply));
        reply[28] = 11;
        assert!(renewal.due(now + Duration::from_secs(150), 150).is_err());
        assert!(!Renewal::new(now + Duration::from_secs(140)).matches(&reply));
        Ok(())
    }

    #[test]
    fn quick_replies_do_not_trigger_repeated_gathers() {
        let mut mesh = Mesh::new();
        let now = Instant::now();
        let a = Ipv4Addr::new(10, 0, 0, 1);
        let b = Ipv4Addr::new(10, 0, 0, 2);
        mesh.pending.insert(a, Pending::new(now));
        mesh.pending.insert(b, Pending::new(now));
        // The controller replied immediately each time, so no request is
        // outstanding. Ownership of the address has yet to be established.
        let queries = (0..100)
            .filter(|i| mesh.begin_query(Some(a), None, now + Duration::from_millis(30 * i)))
            .count();
        assert_eq!(queries, 1);
        assert!(mesh.begin_query(Some(b), None, now));
        assert!(mesh.begin_query(Some(a), Some([1; 5]), now));
        assert!(mesh.begin_query(Some(a), None, now + Duration::from_secs(3)));
        mesh.pending.remove(&a);
        assert!(!mesh.begin_query(Some(a), None, now + Duration::from_secs(6)));
    }
}
