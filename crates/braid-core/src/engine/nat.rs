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
    mapped: Option<(SocketAddr, Instant)>,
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
            mapped: None,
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
            .filter(|(_, t)| now.duration_since(*t) < Duration::from_secs(40))
            .map(|p| p.0)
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
            if s.advertised.contains(&addr) {
                return true;
            }
            s.advertised.push(addr);
            s.sent = None;
            s.mapped = Some((addr, now));
            tracing::debug!("STUN mapping verified");
            for peer in self.peers.keys().cloned().collect::<Vec<_>>() {
                if let Some(p) = self.control_path_for(&peer) {
                    self.send_control_on(&peer, p, &ControlMessage::Candidate { addr, reply: true })
                        .await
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
        if let (true, Some(local)) = (reply, s.current(now)) {
            self.send_control_on(
                name,
                path,
                &ControlMessage::Candidate {
                    addr: local,
                    reply: false,
                },
            )
            .await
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
