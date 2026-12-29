use super::*;
use stun_bytes::ByteMsg;

const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
pub(super) struct Nat {
    server: SocketAddr,
    resolved: Option<tokio::sync::watch::Receiver<Vec<SocketAddr>>>,
    cursor: usize,
    id: [u8; 12],
    sent: Option<Instant>,
    next: Instant,
    mapped: Vec<(SocketAddr, Instant)>,
    last: HashMap<(String, SocketAddr), Instant>,
    retries: HashMap<(String, SocketAddr), (Instant, u8)>,
    transactions: Vec<([u8; 12], Instant)>,
    advertised: Vec<SocketAddr>,
}
impl Nat {
    pub(super) fn new(server: SocketAddr) -> Self {
        Self {
            server,
            resolved: None,
            cursor: 0,
            id: [0; 12],
            sent: None,
            next: Instant::now(),
            mapped: Vec::new(),
            last: HashMap::new(),
            retries: HashMap::new(),
            transactions: Vec::new(),
            advertised: Vec::new(),
        }
    }
    pub(super) fn configured(config: &crate::config::DirectConfig) -> Option<Self> {
        if !config.uses_stun() {
            return None;
        }
        // A loopback-only socket cannot reach a public resolver target.
        if config.listen.ip().is_loopback() {
            return config.stun.filter(|a| a.ip().is_loopback()).map(Self::new);
        }
        let hosts = config.stun_hosts();
        if hosts.is_empty() {
            return config.stun.map(Self::new);
        }
        let servers = hosts.iter().take(5).cloned().collect::<Vec<_>>();
        let fallback = config.stun;
        let (tx, rx) = tokio::sync::watch::channel(Vec::new());
        tokio::spawn(async move {
            loop {
                let mut list = fallback.into_iter().collect::<Vec<_>>();
                let mut lookups = tokio::task::JoinSet::new();
                for host in servers.clone() {
                    lookups.spawn(async move {
                        tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host(host))
                            .await
                            .ok()?
                            .ok()?
                            .find(|a| a.is_ipv4() && suitable(*a))
                    });
                }
                while let Some(r) = lookups.join_next().await {
                    if let Ok(Some(addr)) = r {
                        if !list.contains(&addr) {
                            list.push(addr);
                        }
                    }
                }
                list.sort();
                let delay = if list.is_empty() { 5 } else { 90 };
                if tx.send(list).is_err() {
                    return;
                }
                tokio::select! {_=tx.closed()=>return,_=tokio::time::sleep(Duration::from_secs(delay))=>{}}
            }
        });
        let mut nat = Self::new(fallback.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0))));
        nat.resolved = Some(rx);
        Some(nat)
    }
    fn request(&mut self, now: Instant) -> [u8; 20] {
        self.id = rand::random();
        self.sent = Some(now);
        self.transactions.clear();
        self.transactions.push((self.id, now));
        let mut b = [0; 20];
        b[1] = 1;
        b[4..8].copy_from_slice(&COOKIE);
        b[8..].copy_from_slice(&self.id);
        b
    }
    fn response(&mut self, bytes: &[u8], now: Instant) -> Option<SocketAddr> {
        let pos = self
            .transactions
            .iter()
            .position(|(id, _)| bytes.get(8..20) == Some(id.as_slice()))?;
        let (id, sent) = self.transactions[pos];
        let addr = self.decode(bytes, now, sent, id)?;
        self.transactions.swap_remove(pos);
        Some(addr)
    }
    fn decode(
        &self,
        bytes: &[u8],
        now: Instant,
        sent: Instant,
        id: [u8; 12],
    ) -> Option<SocketAddr> {
        let m = ByteMsg::from(bytes);
        if now.duration_since(sent) > Duration::from_secs(4)
            || m.typ()? != &[1, 1]
            || bytes.get(4..8)? != &COOKIE
            || bytes.get(8..20)? != &id
            || m.attrs()?.len() + 20 != bytes.len()
        {
            return None;
        }
        let mut a = m.attrs()?;
        while !a.is_empty() {
            let n = u16::from_be_bytes(a.get(2..4)?.try_into().ok()?) as usize;
            let v = a.get(4..4 + n)?;
            if a[..2] == [0, 32] {
                let port = u16::from_be_bytes(v.get(2..4)?.try_into().ok()?) ^ 0x2112;
                let mut ip = [0; 16];
                for (i, (&b, k)) in v[4..].iter().zip(COOKIE.into_iter().chain(id)).enumerate() {
                    ip[i] = b ^ k;
                }
                let ip = match (v[1], n) {
                    (1, 8) => IpAddr::V4(Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3])),
                    (2, 20) => IpAddr::V6(ip.into()),
                    _ => return None,
                };
                return Some(SocketAddr::new(ip, port));
            }
            a = a.get(4 + n.next_multiple_of(4)..)?;
        }
        None
    }
    pub(super) fn current(&self, now: Instant) -> Option<SocketAddr> {
        self.mapped
            .iter()
            .find(|(_, t)| now.duration_since(*t) < Duration::from_secs(40))
            .map(|(addr, _)| *addr)
    }
    pub(super) fn currents(&self, now: Instant) -> Vec<SocketAddr> {
        let mut fresh = Vec::new();
        for (addr, t) in &self.mapped {
            if now.duration_since(*t) >= Duration::from_secs(40) || fresh.contains(addr) {
                continue;
            }
            fresh.push(*addr);
            if fresh.len() >= 4 {
                break;
            }
        }
        fresh
    }
    fn remember(&mut self, addr: SocketAddr, now: Instant) -> bool {
        const MAX_MAPPINGS: usize = 8;
        self.mapped
            .retain(|(_, t)| now.duration_since(*t) < Duration::from_secs(40));
        if let Some((_, t)) = self.mapped.iter_mut().find(|(a, _)| *a == addr) {
            *t = now;
            return false;
        }
        if self.mapped.len() >= MAX_MAPPINGS {
            // Preserve the primary (first) mapping so current() stays stable.
            if let Some((idx, _)) = self.mapped[1..]
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, t))| *t)
            {
                self.mapped.remove(idx + 1);
            }
        }
        self.mapped.push((addr, now));
        true
    }
}
pub(super) fn suitable(a: SocketAddr) -> bool {
    if a.port() == 0 || a.ip().is_multicast() || a.ip().is_loopback() || a.ip().is_unspecified() {
        return false;
    }
    match a.ip() {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_broadcast()
                && ip.octets()[0] != 0
                && ip.octets()[0] < 224
                && !(ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
        }
        IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000,
    }
}
impl EngineActor {
    pub(super) fn stun_tick(&mut self, now: Instant) {
        let Some(s) = self.nat.as_mut() else { return };
        if !s.retries.is_empty() {
            let mut due = Vec::new();
            s.retries.retain(|key, (next, left)| {
                if now >= *next {
                    due.push(key.clone());
                    *left -= 1;
                    *next = now + Duration::from_millis(350);
                }
                *left > 0
            });
            for (peer, addr) in due {
                if let Some((_, frame)) = self.admin_probe(&peer, now) {
                    self.send(Path::new(DriverKind::Direct, addr), &frame);
                }
            }
        }
        let Some(s) = self.nat.as_mut() else { return };
        if now < s.next {
            return;
        }
        if let Some(rx) = &s.resolved {
            let servers = rx.borrow();
            if servers.is_empty() {
                return;
            }
            if s.sent.is_some() || !servers.contains(&s.server) {
                s.server = servers[s.cursor % servers.len()];
                s.cursor = s.cursor.wrapping_add(1);
            }
        }
        s.next = now
            + Duration::from_secs(if s.current(now).is_some() && s.sent.is_none() {
                15
            } else {
                4
            });
        let addr = s.server;
        let req = s.request(now);
        s.advertised.clear();
        #[cfg(target_os = "linux")]
        if self.interfaces.links.len() > 1 && suitable(addr) {
            for &(index, _, _) in &self.interfaces.links {
                let mut request = req;
                let id: [u8; 12] = rand::random();
                request[8..].copy_from_slice(&id);
                if self
                    .interfaces
                    .socket
                    .upgrade()
                    .is_some_and(|socket| socket.try_via(&request, addr, index).is_ok())
                {
                    s.transactions.push((id, now));
                }
            }
        }
        self.send(Path::new(DriverKind::Direct, addr), &req);
    }
    pub(super) async fn stun_input(&mut self, path: Path, b: &[u8], now: Instant) -> bool {
        let Some(s) = self.nat.as_mut() else {
            return false;
        };
        if path.driver != DriverKind::Direct
            || path.addr != s.server
            || b.get(4..8) != Some(&COOKIE)
        {
            return false;
        }
        let Some(mapped) = s.response(b, now) else {
            return true;
        };
        if suitable(mapped) {
            let addr = mapped;
            let newly_discovered = s.remember(addr, now);
            if s.advertised.contains(&addr) {
                return true;
            }
            s.advertised.push(addr);
            s.sent = None;
            if newly_discovered {
                self.router.log.record(crate::diagnostics::Event::StunDiscovered);
                tracing::info!(%addr, "STUN mapping discovered");
            } else {
                tracing::debug!(%addr, "STUN mapping verified");
            }
            for peer in self.peers.keys().cloned().collect::<Vec<_>>() {
                if let Some(p) = self.control_path_for(&peer) {
                    self.send_control_on(&peer, p, &ControlMessage::Candidate { addr, reply: true })
                        .await;
                }
            }
        }
        true
    }
    pub(super) async fn punch(
        &mut self,
        name: &str,
        path: Path,
        addr: SocketAddr,
        reply: bool,
        now: Instant,
    ) {
        if self.lan_candidate(name, addr, now) {
            return;
        }
        let Some(s) = self.nat.as_mut() else { return };
        let key = (name.to_owned(), addr);
        s.last
            .retain(|_, t| now.duration_since(*t) < Duration::from_secs(2));
        if !suitable(addr)
            || s.last.len() >= 256
            || s.last.keys().filter(|(peer, _)| peer == name).count() >= 8
            || s.last
                .get(&key)
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(2))
        {
            return;
        }
        s.last.insert(key.clone(), now);
        if !self.peers[name]
            .paths
            .values()
            .any(|p| p.driver == DriverKind::Direct && p.addr == addr)
        {
            s.retries.insert(key, (now + Duration::from_millis(150), 2));
        }
        if reply {
            let locals = s.currents(now);
            for local in locals {
                self.send_control_on(
                    name,
                    path,
                    &ControlMessage::Candidate {
                        addr: local,
                        reply: false,
                    },
                )
                .await;
            }
        }
        #[cfg(target_os = "linux")]
        self.race_interfaces(name, addr, now);
        if let Some((_, frame)) = self.admin_probe(name, now) {
            let queued = self.send(Path::new(DriverKind::Direct, addr), &frame);
            tracing::debug!(queued, "Direct candidate probe");
        }
    }
}
#[test]
fn transaction_and_bounds() {
    let now = Instant::now();
    let mut s = Nat::new("127.0.0.1:3478".parse().unwrap());
    let mut b = s.request(now).to_vec();
    b[0] = 1;
    b[3] = 12;
    b.extend([0, 32, 0, 8, 0, 1, 0x21, 0x13, 0x20, 0x10, 0xa7, 0x46]);
    let second = [7u8; 12];
    s.transactions.push((second, now));
    let mut other = b.clone();
    other[8..20].copy_from_slice(&second);
    assert_eq!(s.response(&other, now), Some("1.2.3.4:1".parse().unwrap()));
    assert!(s.response(&other, now).is_none());
    for n in 0..b.len() {
        assert_eq!(s.response(&b[..n], now), None)
    }
    assert!(s.response(&b, now + Duration::from_secs(5)).is_none());
    assert_eq!(s.response(&b, now), Some("1.2.3.4:1".parse().unwrap()));
    assert!(s.response(&b, now).is_none());
    b[9] ^= 1;
    assert!(s.response(&b, now).is_none());
    assert!(!suitable("127.0.0.1:44".parse().unwrap()));
}

#[test]
fn local_only_socket_does_not_send_public_stun() {
    let mut config = crate::config::DirectConfig::default();
    config.listen = "127.0.0.1:0".parse().unwrap();
    assert!(Nat::configured(&config).is_none());
    config.stun = Some("127.0.0.1:3478".parse().unwrap());
    assert!(Nat::configured(&config).is_some());
    config.stun_enabled = Some(false);
    assert!(Nat::configured(&config).is_none());
}

#[cfg(test)]
fn stun_reply(id: [u8; 12], mapped: SocketAddr) -> Vec<u8> {
    let SocketAddr::V4(v4) = mapped else {
        panic!("STUN reply helper only supports IPv4");
    };
    let mut b = vec![0u8; 32];
    b[0] = 1;
    b[1] = 1;
    b[3] = 12;
    b[4..8].copy_from_slice(&COOKIE);
    b[8..20].copy_from_slice(&id);
    b[21] = 32;
    b[23] = 8;
    b[25] = 1;
    b[26..28].copy_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
    for (i, (octet, key)) in v4
        .ip()
        .octets()
        .into_iter()
        .zip(COOKIE.into_iter().chain(id))
        .enumerate()
    {
        b[28 + i] = octet ^ key;
    }
    b
}

#[test]
fn multiple_stun_mappings_stay_stable_and_expire() {
    let now = Instant::now();
    let mut s = Nat::new("127.0.0.1:3478".parse().unwrap());
    let base = s.request(now);
    let mut ids = vec![<[u8; 12]>::try_from(&base[8..20]).unwrap()];
    for byte in 2u8..=3 {
        let mut id = [byte; 12];
        while ids.contains(&id) {
            id[0] ^= 0xff;
        }
        s.transactions.push((id, now));
        ids.push(id);
    }
    let first: SocketAddr = "203.0.113.10:1111".parse().unwrap();
    let second: SocketAddr = "203.0.113.20:2222".parse().unwrap();
    let third: SocketAddr = "203.0.113.30:3333".parse().unwrap();
    assert!(suitable(first) && suitable(second) && suitable(third));

    let reply = |id, addr| stun_reply(id, addr);
    assert_eq!(s.response(&reply(ids[0], first), now), Some(first));
    s.remember(first, now);
    let second_at = now + Duration::from_secs(1);
    assert_eq!(s.response(&reply(ids[1], second), second_at), Some(second));
    s.remember(second, second_at);
    let third_at = now + Duration::from_secs(2);
    assert_eq!(s.response(&reply(ids[2], third), third_at), Some(third));
    s.remember(third, third_at);

    // Later replies do not overwrite the primary mapping.
    let t = now + Duration::from_secs(3);
    assert_eq!(s.current(t), Some(first));
    assert_eq!(s.currents(t), vec![first, second, third]);
    assert_eq!(s.current(t), Some(first));

    // Refreshing a mapping updates its timestamp without clobbering the others.
    let refreshed = now + Duration::from_secs(20);
    s.remember(first, refreshed);
    assert_eq!(s.currents(refreshed), vec![first, second, third]);
    assert_eq!(s.current(now + Duration::from_secs(39)), Some(first));
    // second aged out at +41s, third at +43s, first remains fresh until +60s.
    assert_eq!(
        s.currents(now + Duration::from_secs(41)),
        vec![first, third]
    );
    assert_eq!(s.currents(now + Duration::from_secs(43)), vec![first]);
    assert_eq!(
        s.currents(refreshed + Duration::from_secs(40)),
        Vec::<SocketAddr>::new()
    );
    assert_eq!(s.current(refreshed + Duration::from_secs(40)), None);
}

#[test]
fn stun_mapping_expires_after_40s() {
    let now = Instant::now();
    let mut s = Nat::new("127.0.0.1:3478".parse().unwrap());
    let mapped: SocketAddr = "203.0.113.7:4567".parse().unwrap();
    s.remember(mapped, now);
    assert_eq!(s.current(now + Duration::from_secs(39)), Some(mapped));
    assert_eq!(s.currents(now + Duration::from_secs(39)), vec![mapped]);
    assert_eq!(s.current(now + Duration::from_secs(40)), None);
    assert_eq!(
        s.currents(now + Duration::from_secs(40)),
        Vec::<SocketAddr>::new()
    );
}

#[test]
fn fresh_stun_mappings_are_bounded_and_keep_primary() {
    let now = Instant::now();
    let mut s = Nat::new("127.0.0.1:3478".parse().unwrap());
    let mut first = None;
    for i in 0..10u8 {
        let addr: SocketAddr = format!("203.0.113.{}:{}", i + 1, 1000 + i as u16)
            .parse()
            .unwrap();
        if first.is_none() {
            first = Some(addr);
        }
        s.remember(addr, now + Duration::from_secs(i as u64));
    }
    assert_eq!(s.mapped.len(), 8);
    assert_eq!(s.current(now + Duration::from_secs(9)), first);
    assert_eq!(s.currents(now + Duration::from_secs(9)).len(), 4);
    assert_eq!(s.currents(now + Duration::from_secs(9))[0], first.unwrap());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn direct_transport_preferred_loopback_and_invalid_fallback() {
    use braid_direct::DirectTransport;
    let receiver = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = receiver.local_addr().unwrap();
    let sender = DirectTransport::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let index: u32 = std::fs::read_to_string("/sys/class/net/lo/ifindex")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut buf = [0u8; 16];

    sender.prefer(target, Some(index));
    assert_eq!(sender.send_to(b"pinned", target).await.unwrap(), 6);
    let (len, from) = tokio::time::timeout(Duration::from_secs(2), receiver.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..len], b"pinned");
    assert_eq!(from, sender.local_addr().unwrap());

    sender.prefer(target, Some(u32::MAX));
    assert_eq!(sender.send_to(b"fallback", target).await.unwrap(), 8);
    let (len, _) = tokio::time::timeout(Duration::from_secs(2), receiver.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..len], b"fallback");

    sender.prefer(target, None);
    assert_eq!(sender.send_to(b"default", target).await.unwrap(), 7);
}
