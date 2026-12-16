use super::*;
use braid_proto::{ipc::FLAG_RELAY_PATH, rpc::StartParams};
use std::{collections::VecDeque, io};
use tokio::{
    sync::{mpsc, Mutex},
    task::JoinHandle,
};
type Out = (SocketAddrV4, Vec<u8>);
type In = (SocketAddrV4, Vec<u8>, u8);
pub struct Engine {
    addr: SocketAddrV4,
    worker: JoinHandle<Result<()>>,
    tx: mpsc::Sender<Out>,
    rx: Mutex<mpsc::Receiver<In>>,
}
pub async fn self_test() -> Result<&'static str> {
    ensure!(PLANET.len() > 178, "invalid planet");
    Ok(Engine::DETAIL)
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
    let me = tokio::task::spawn_blocking(move || Local::load(&path)).await??;
    let mut node = Node::connect(me).await?;
    if let Some(v) = params.driver_config.get("relay_only") {
        node.relay_only = v.as_bool().context("relay_only must be a boolean")?;
    }
    let cfg = node.config(net).await?;
    Engine::start(node, cfg, params.listen_port).await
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
        self.worker.abort();
        let _ = (&mut self.worker).await;
        Ok(())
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
    key: Key,
    ip: Option<Ipv4Addr>,
    last: Instant,
    reply_at: Option<Instant>,
    direct: Option<(SocketAddr, Instant)>,
    challenge: Option<(SocketAddr, [u8; 8], Instant)>,
}
struct Query {
    time: Instant,
    dst: Id,
    verb: u8,
    ip: Option<Ipv4Addr>,
    peer: Option<Id>,
}
struct Mesh {
    routes: HashMap<Id, Route>,
    requests: HashMap<[u8; 8], Query>,
    replay: VecDeque<(Id, [u8; 8])>,
    pending: HashMap<Ipv4Addr, (Instant, VecDeque<Out>)>,
    next_lookup: Instant,
}
impl Route {
    fn active(&self) -> bool {
        self.direct
            .is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(5))
    }
    async fn challenge_path(&mut self, n: &Node, id: Id, addr: SocketAddr) -> Result<()> {
        if n.relay_only
            || self.ip.is_none()
            || !valid_target(addr)
            || self.active()
            || self
                .challenge
                .is_some_and(|(a, _, t)| a == addr && t.elapsed() < Duration::from_millis(500))
        {
            return Ok(());
        }
        let probe = n.me.packet(id, 8, &[], &self.key);
        self.challenge = Some((addr, probe[..8].try_into()?, Instant::now()));
        n.udp.send_to(&probe, addr).await?;
        Ok(())
    }
}
impl Mesh {
    async fn request(
        &mut self,
        n: &Node,
        c: &Policy,
        ip: Option<Ipv4Addr>,
        peer: Option<Id>,
    ) -> Result<()> {
        if self.requests.len() >= 128
            || self.requests.values().any(|r| r.ip == ip && r.peer == peer)
        {
            return Ok(());
        }
        let (dst, verb, key, data) = if let Some(id) = peer {
            (n.root.id, 4, &n.root.key, id.to_vec())
        } else {
            (c.ctrl, 13, &c.key, gather(c, ip.unwrap()))
        };
        let p = n.me.packet(dst, verb, &data, key);
        self.requests.insert(
            p[..8].try_into()?,
            Query {
                time: Instant::now(),
                dst,
                verb,
                ip,
                peer,
            },
        );
        n.udp.send_to(&p, n.root.addr).await?;
        Ok(())
    }
    async fn credentials(n: &Node, c: &Policy, id: Id, key: &Key) -> Result<()> {
        n.udp
            .send_to(&n.me.packet(id, 10, &c.credentials(), key), n.root.addr)
            .await?;
        Ok(())
    }
    async fn advertise(n: &Node, id: Id, key: &Key) -> Result<()> {
        if !n.relay_only {
            let probe = UdpSocket::bind("0.0.0.0:0").await?;
            probe.connect(n.root.addr).await?;
            if let SocketAddr::V4(a) = probe.local_addr()? {
                let mut paths = vec![0, 1, 0, 0, 0, 4, 6];
                paths.extend(a.ip().octets());
                paths.extend(n.udp.local_addr()?.port().to_be_bytes());
                n.udp
                    .send_to(&n.me.packet(id, 16, &paths, key), n.root.addr)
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
        let addr = r
            .direct
            .filter(|_| !n.relay_only)
            .filter(|(_, t)| t.elapsed() < Duration::from_secs(5))
            .map_or(n.root.addr, |(a, _)| a);
        #[cfg(test)]
        eprintln!("transmit data via root={}", addr == n.root.addr);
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
        let iv: [u8; 8] = p[..8].try_into()?;
        let key = if id == n.root.id {
            &n.root.key
        } else if id == c.ctrl {
            &c.key
        } else if let Some(route) = self.routes.get(&id) {
            &route.key
        } else {
            #[cfg(test)]
            eprintln!(
                "unrecognized peer len {} srcroot {} hops {}",
                p.len(),
                src == n.root.addr,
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
            src == n.root.addr
        );
        if p[27] == 3 && data.len() >= 9 {
            let nonce: [u8; 8] = data[1..9].try_into()?;
            if let Some(q) = self.requests.get(&nonce) {
                ensure!(id == q.dst && data[0] == q.verb, "reply mismatch");
                let q = self.requests.remove(&nonce).unwrap();
                let d = &data[9..];
                if let Some(peer) = q.peer {
                    ensure!(d.len() >= 71 && d[..5] == peer && d[5] == 0, "invalid peer");
                    if self.routes.len() >= 128 || self.routes.contains_key(&peer) {
                        return Ok(());
                    }
                    let k = n.me.agree(&d[6..70])?;
                    self.routes.insert(
                        peer,
                        Route {
                            key: k.clone(),
                            ip: None,
                            last: Instant::now(),
                            reply_at: None,
                            direct: None,
                            challenge: None,
                        },
                    );
                    Self::credentials(n, c, peer, &k).await?;
                } else if let Some(ip) = q.ip {
                    ensure!(d.len() >= 24 && d[..18] == group(c.net, ip), "bad gather");
                    for entry in d[24..].chunks_exact(5).take(4) {
                        let peer: Id = entry.try_into()?;
                        if peer == n.me.id || peer == c.ctrl || peer == n.root.id {
                            continue;
                        }
                        if let Some(r) = self.routes.get(&peer) {
                            Self::credentials(n, c, peer, &r.key).await?
                        } else {
                            self.request(n, c, None, Some(peer)).await?;
                        }
                    }
                }
                return Ok(());
            }
        }
        if !n.relay_only && id == n.root.id && p[27] == 5 && data.len() >= 13 && data[8] == 4 {
            let target: Id = data[1..6].try_into()?;
            let addr = SocketAddr::from((
                [data[9], data[10], data[11], data[12]],
                u16::from_be_bytes([data[6], data[7]]),
            ));
            if let Some(r) = self.routes.get_mut(&target) {
                r.challenge_path(n, target, addr).await?;
            }
            return Ok(());
        }
        if (p[27] == 8 && data.len() <= 1024)
            || (p[27] == 1 && data.len() >= 84 && data[13..18] == id)
        {
            let mut answer = vec![p[27]];
            answer.extend(iv);
            if p[27] == 1 {
                answer.extend(&data[5..13]);
                answer.extend(VERSION);
                answer.extend([0; 3]);
            } else {
                answer.extend(data);
            }
            n.udp
                .send_to(&n.me.packet(id, 3, &answer, key), src)
                .await?;
            if src != n.root.addr && p[18] & 7 == 0 {
                if let Some(r) = self.routes.get_mut(&id) {
                    r.challenge_path(n, id, src).await?;
                }
            }
            return Ok(());
        }
        let Some(r) = self.routes.get_mut(&id) else {
            return Ok(());
        };
        if p[27] == 3
            && data.len() >= 9
            && data[0] == 8
            && r.challenge.is_some_and(|(addr, nonce, t)| {
                addr == src && data[1..9] == nonce && t.elapsed() < Duration::from_secs(8)
            })
        {
            r.direct = Some((src, Instant::now()));
            r.challenge = None;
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
            // Retry asymmetrical discovery without endlessly echoing certificates.
            if r.ip != Some(ip)
                || r.reply_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
            {
                r.reply_at = Some(Instant::now());
                Self::credentials(n, c, id, &r.key).await?;
                Self::advertise(n, id, &r.key).await?;
            }
            r.ip = Some(ip);
            r.last = Instant::now();
            if let Some((_, queue)) = self.pending.remove(&ip) {
                for (dst, bytes) in queue {
                    self.transmit(n, c, local, dst, &bytes).await?;
                }
            }
        } else if p[27] == 6
            && data.len() >= 10
            && word_net(data) == c.net
            && data[8..10] == [8, 0]
            && p[18] & 8 != 0
        {
            if let Some((from, msg)) = braid_udp4::decode(&data[10..], local) {
                ensure!(r.ip == Some(*from.ip()), "unverified source");
                let flags = if src == n.root.addr || p[18] & 7 != 0 {
                    FLAG_RELAY_PATH
                } else {
                    0
                };
                ensure!(!n.relay_only || flags != 0, "direct disabled");
                if flags == 0 && r.direct.is_some_and(|(addr, _)| addr == src) {
                    r.direct = Some((src, Instant::now()));
                }
                if flags == 0 {
                    r.challenge_path(n, id, src).await?;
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
async fn run(
    n: Node,
    mut c: Policy,
    local: SocketAddrV4,
    mut out: mpsc::Receiver<Out>,
    input: mpsc::Sender<In>,
) -> Result<()> {
    let mut m = Mesh {
        routes: HashMap::new(),
        requests: HashMap::new(),
        replay: VecDeque::new(),
        pending: HashMap::new(),
        next_lookup: Instant::now(),
    };
    let mut buf = [0; 8192];
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut age = 0u64;
    let mut renewed = Instant::now();
    let mut refresh: Option<[u8; 8]> = None;
    loop {
        enum Event {
            Send(Option<Out>),
            Receive(io::Result<(usize, SocketAddr)>),
            Tick,
        }
        let event = tokio::select! {
            msg=out.recv()=>Event::Send(msg),
            result=n.udp.recv_from(&mut buf)=>Event::Receive(result),
            _=tick.tick()=>Event::Tick,
        };
        match event {
            Event::Send(msg) => {
                let Some((dst, data)) = msg else {
                    return Ok(());
                };
                if !m.transmit(&n, &c, local, dst, &data).await? && m.pending.len() < 64 {
                    let (_, queue) = m
                        .pending
                        .entry(*dst.ip())
                        .or_insert_with(|| (Instant::now(), VecDeque::new()));
                    if queue.len() < 8 {
                        queue.push_back((dst, data));
                    }
                    m.request(&n, &c, Some(*dst.ip()), None).await?;
                }
            }
            Event::Receive(result) => {
                let (len, src) = result?;
                if len >= 28 && buf[8..13] == n.me.id && buf[13..18] == c.ctrl {
                    let mut control = buf[..len].to_vec();
                    if decode(&mut control, &c.key).is_ok() {
                        #[cfg(test)]
                        eprintln!(
                            "controller packet verb {}, len {}",
                            control[27],
                            control.len()
                        );
                        let reply = control.get(28) == Some(&11)
                            && refresh.is_some_and(|iv| control.get(29..37) == Some(iv.as_slice()));
                        if reply && control[27] == 2 {
                            anyhow::bail!("controller revoked configuration");
                        }
                        if control[27] == 12 || (reply && control[27] == 3) {
                            let start = if control[27] == 12 { 28 } else { 37 };
                            let updated = Policy::load(
                                &control[start..],
                                c.net,
                                n.me.id,
                                c.pk,
                                c.key.clone(),
                            )?;
                            #[cfg(test)]
                            eprintln!("policy delta {} reply={reply}", updated.ts.abs_diff(c.ts));
                            if updated.ts > c.ts || (reply && updated.ts == c.ts) {
                                ensure!(updated.ip == c.ip, "managed address changed");
                                c = updated;
                                renewed = Instant::now();
                                refresh = None;
                                #[cfg(test)]
                                eprintln!("signed configuration refreshed");
                            }
                            continue;
                        }
                    }
                }
                let _ = m
                    .packet(&n, &c, local, src, buf[..len].to_vec(), &input)
                    .await;
            }
            Event::Tick => {
                age += 1;
                m.requests
                    .retain(|_, q| q.time.elapsed() < Duration::from_secs(3));
                m.pending
                    .retain(|_, (t, _)| t.elapsed() < Duration::from_secs(20));
                m.routes
                    .retain(|_, r| r.last.elapsed() < Duration::from_secs(120));
                for ip in m.pending.keys().copied().collect::<Vec<_>>() {
                    m.request(&n, &c, Some(ip), None).await?;
                }
                if age % 3 == 0 {
                    for (id, r) in &m.routes {
                        // Candidate packets may arrive before proof of membership.
                        if !n.relay_only
                            && r.ip.is_some()
                            && !r.active()
                            && (age % 30 == 0
                                || (age % 6 == 0 && r.last.elapsed() < Duration::from_secs(24)))
                        {
                            Mesh::advertise(&n, *id, &r.key).await?;
                        }
                        if (r.ip.is_none() && r.last.elapsed() < Duration::from_secs(18))
                            || (r.ip.is_some() && age % 60 == 0)
                        {
                            Mesh::credentials(&n, &c, *id, &r.key).await?;
                        }
                    }
                }
                if age % 15 == 0 {
                    n.udp
                        .send_to(
                            &n.me.hello(n.root.id, &n.root.key, n.root.addr),
                            n.root.addr,
                        )
                        .await?;
                    n.announce(&c).await?;
                }
                ensure!(
                    renewed.elapsed() < Duration::from_secs(150),
                    "controller refresh timed out"
                );
                if renewed.elapsed() >= Duration::from_secs(90) && age % 10 == 0 {
                    let message = n.me.packet(c.ctrl, 11, &metadata(c.net), &c.key);
                    #[cfg(test)]
                    eprintln!("requesting config");
                    refresh = Some(message[..8].try_into()?);
                    n.udp.send_to(&message, n.root.addr).await?;
                }
            }
        }
    }
}
