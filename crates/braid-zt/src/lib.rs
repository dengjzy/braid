#[cfg(test)]
use tokio::time::timeout;
mod arp;
mod fragments;
#[cfg(all(test, target_os = "linux"))]
mod lab;
mod policy;
mod port;
#[cfg(test)]
mod tests;
use anyhow::{ensure, Context, Result};
use braid_zt_wire::{armor, open as decrypt};
use policy::Policy;
use sha2::{Digest, Sha512};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::UdpSocket, time::Instant};
use zeroize::Zeroizing;
type Id = [u8; 5];
type Key = Zeroizing<[u8; 32]>;
// ZeroTier One 1.16.2 default world data (MPL-2.0). See ../PLANET.md.
const PLANET: &[u8; 570] = include_bytes!("planet.bin");
// Protocol 11 negotiates Salsa20/12 with existing Planet servers.
const VERSION: [u8; 5] = [11, 1, 10, 0, 0];
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
struct Local {
    id: Id,
    public: [u8; 64],
    secret: x25519_dalek::StaticSecret,
}
impl Local {
    fn load(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let id = braid_identity::zerotier::prepare(dir)?;
        let text = Zeroizing::new(std::fs::read_to_string(dir.join("identity.secret"))?);
        let mut parts = text.trim().split(':').skip(2);
        let mut public = [0; 64];
        hex::decode_to_slice(parts.next().context("public key")?, &mut public)?;
        let mut secret = Zeroizing::new([0; 32]);
        hex::decode_to_slice(
            parts
                .next()
                .and_then(|s| s.get(..64))
                .context("secret key")?,
            &mut *secret,
        )?;
        Ok(Self {
            id,
            public,
            secret: x25519_dalek::StaticSecret::from(*secret),
        })
    }
    fn agree(&self, public: &[u8]) -> Result<Key> {
        let shared =
            self.secret
                .diffie_hellman(&x25519_dalek::PublicKey::from(<[u8; 32]>::try_from(
                    &public[..32],
                )?));
        ensure!(shared.was_contributory(), "invalid peer");
        Ok(Zeroizing::new(
            Sha512::digest(shared.as_bytes())[..32].try_into()?,
        ))
    }
    fn packet(&self, to: Id, verb: u8, data: &[u8], key: &Key) -> Vec<u8> {
        let mut p = vec![0; 28];
        p[..8].copy_from_slice(&rand::random::<[u8; 8]>());
        p[8..13].copy_from_slice(&to);
        p[13..18].copy_from_slice(&self.id);
        p[27] = verb;
        p.extend(data);
        armor(&mut p, key, verb != 1);
        p
    }
    fn hello(&self, to: Id, key: &Key, addr: Option<SocketAddr>) -> Vec<u8> {
        let mut b = VERSION.to_vec();
        b.extend(now().to_be_bytes());
        b.extend(self.id);
        b.push(0);
        b.extend(self.public);
        b.push(0);
        if let Some(SocketAddr::V4(a)) = addr {
            b.push(4);
            b.extend(a.ip().octets());
            b.extend(a.port().to_be_bytes());
        } else {
            b.push(0)
        }
        b.extend(&PLANET[1..17]);
        self.packet(to, 1, &b, key)
    }
    // Call only after authenticating the packet. A reverse HELLO or ECHO
    // confirms the route the sender will use for subsequent relayed packets.
    fn path_reply(&self, p: &[u8], key: &Key) -> Option<Vec<u8>> {
        if !matches!(p.get(27), Some(1 | 8)) {
            return None;
        }
        let id: Id = p.get(13..18)?.try_into().ok()?;
        let data = p.get(28..)?;
        let mut answer = vec![p[27]];
        answer.extend(&p[..8]);
        match p[27] {
            1 if data.len() >= 84 && data[13..18] == id && data[18] == 0 && data[83] == 0 => {
                answer.extend(&data[5..13]);
                answer.extend(VERSION);
                answer.extend([0; 3]);
            }
            8 if data.len() <= 1024 => answer.extend(data),
            _ => return None,
        }
        Some(self.packet(id, 3, &answer, key))
    }
}
struct Root {
    id: Id,
    addr: SocketAddr,
    key: Key,
}

// A root that answered HELLO is not necessarily able to reach the controller.
// Only use a standby after its own WHOIS confirms the same controller identity.
enum RootCheck {
    Hello([u8; 8]),
    Ready,
    Lookup([u8; 8]),
    Verified,
    Previous,
}

fn controller_public(result: &[u8], id: Id) -> Result<[u8; 64]> {
    ensure!(
        result.len() >= 71 && result[..5] == id && result[5] == 0,
        "invalid identity"
    );
    Ok(result[6..70].try_into()?)
}

impl RootCheck {
    fn observe(&mut self, p: &[u8], id: Id, public: Option<&[u8; 64]>) {
        if p.len() < 37 || p[27] != 3 {
            return;
        }
        match self {
            Self::Hello(nonce) if p[28] == 1 && p[29..37] == *nonce => *self = Self::Ready,
            Self::Lookup(nonce) if p[28] == 4 && p[29..37] == *nonce => {
                if public.is_some_and(|pk| controller_public(&p[37..], id).is_ok_and(|v| v == *pk))
                {
                    *self = Self::Verified;
                }
            }
            _ => {}
        }
    }
}

fn roots(me: &Local) -> Result<Vec<Root>> {
    let mut result = Vec::new();
    let mut p = &PLANET[178..];
    for _ in 0..PLANET[177] {
        let id = p[..5].try_into()?;
        let key = me.agree(&p[6..70])?;
        let count = p[71];
        p = &p[72..];
        for _ in 0..count {
            match p[0] {
                4 => {
                    let ip = Ipv4Addr::new(p[1], p[2], p[3], p[4]);
                    let addr = SocketAddr::new(ip.into(), u16::from_be_bytes([p[5], p[6]]));
                    result.push(Root {
                        id,
                        addr,
                        key: key.clone(),
                    });
                    p = &p[7..];
                }
                6 => p = &p[19..],
                _ => anyhow::bail!("bad root address"),
            }
        }
    }
    Ok(result)
}
fn decode(p: &mut Vec<u8>, key: &Key) -> Result<()> {
    ensure!(decrypt(p, key), "invalid authentication");
    ensure!(p[18] & 8 != 0 || p[27] == 1, "unencrypted data");
    if p[27] & 128 != 0 {
        let mut data = vec![0; 16384];
        let len = lz4_flex::block::decompress_into(&p[28..], &mut data)
            .map_err(|_| anyhow::anyhow!("invalid compression"))?;
        p.truncate(28);
        p[27] &= 127;
        p.extend(&data[..len]);
    }
    Ok(())
}
struct Node {
    me: Local,
    udp: UdpSocket,
    root: Root,
    standby: Vec<(Root, RootCheck)>,
    relay_only: bool,
}

// The desktop driver can be dropped and reopened in a few seconds. Remember
// the last socket for this identity in memory. On process start we can also
// try a previously successful port, without reusing any network authorization.
#[derive(Default)]
struct PortHint(std::sync::Mutex<Option<(Id, u16)>>);

impl PortHint {
    async fn bind(&self, id: Id) -> std::io::Result<UdpSocket> {
        let previous = self.0.lock().ok().and_then(|hint| *hint);
        if let Some((_, port)) = previous.filter(|(owner, _)| *owner == id) {
            if let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await {
                return Ok(socket);
            }
        }
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        if let Ok(mut hint) = self.0.lock() {
            *hint = Some((id, socket.local_addr()?.port()));
        }
        Ok(socket)
    }

    // Only forget our own failed binding. A newer connection may already
    // have stored a different port while this one waited for the planet.
    fn forget(&self, id: Id, port: u16) {
        if let Ok(mut hint) = self.0.lock() {
            if *hint == Some((id, port)) {
                *hint = None;
            }
        }
    }
}

impl Node {
    #[cfg(test)]
    async fn connect(me: Local) -> Result<Self> {
        let roots = roots(&me)?;
        Self::connect_via(me, roots).await
    }
    #[cfg(test)]
    async fn connect_via(me: Local, roots: Vec<Root>) -> Result<Self> {
        static PORT: PortHint = PortHint(std::sync::Mutex::new(None));
        Self::connect_with_hint(me, roots, &PORT).await
    }
    async fn connect_with_hint(me: Local, mut roots: Vec<Root>, hint: &PortHint) -> Result<Self> {
        let udp = hint.bind(me.id).await?;
        let mut buf = [0; fragments::MAX_PACKET + 1];
        let mut packets = fragments::Packets::default();
        let mut receive = transport::UdpReceive::default();
        for _ in 0..3 {
            let mut pending = Vec::<[u8; 8]>::new();
            for r in &roots {
                let p = me.hello(r.id, &r.key, Some(r.addr));
                udp.send_to(&p, r.addr).await?;
                pending.push(p[..8].try_into()?);
            }
            let end = Instant::now() + Duration::from_secs(3);
            while let Ok(result) =
                tokio::time::timeout_at(end, receive.recv_from(&udp, &mut buf)).await
            {
                let (len, src) = result?;
                if let Some(i) = roots.iter().position(|r| r.addr == src) {
                    let Some(mut p) = packets.accept(me.id, src, &buf[..len]) else {
                        continue;
                    };
                    let root = &roots[i];
                    if p[13..18] != root.id || decode(&mut p, &root.key).is_err() {
                        continue;
                    }
                    if let Some(reply) = me.path_reply(&p, &root.key) {
                        udp.send_to(&reply, root.addr).await?;
                    } else if p.get(27..29) == Some(&[3, 1])
                        && p.get(29..37) == Some(&pending[i][..])
                    {
                        let root = roots.remove(i);
                        pending.remove(i);
                        return Ok(Self {
                            me,
                            udp,
                            relay_only: false,
                            root,
                            standby: roots
                                .into_iter()
                                .zip(pending.into_iter().map(RootCheck::Hello))
                                .collect(),
                        });
                    }
                }
            }
        }
        hint.forget(me.id, udp.local_addr()?.port());
        anyhow::bail!("no authenticated planet reply")
    }
    // Resolve through authenticated standbys while the primary request is
    // outstanding. Only a matching WHOIS for this controller can qualify a
    // standby for configuration. Never block the primary waiting for one.
    async fn prepare_standbys(&mut self, controller: Id, retry: bool) {
        for (root, check) in &mut self.standby {
            if matches!(check, RootCheck::Ready) || (retry && matches!(check, RootCheck::Lookup(_)))
            {
                let query = self.me.packet(root.id, 4, &controller, &root.key);
                if self.udp.send_to(&query, root.addr).await.is_ok() {
                    *check = RootCheck::Lookup(query[..8].try_into().unwrap());
                }
            } else if retry && matches!(check, RootCheck::Hello(_)) {
                let hello = self.me.hello(root.id, &root.key, Some(root.addr));
                if self.udp.send_to(&hello, root.addr).await.is_ok() {
                    *check = RootCheck::Hello(hello[..8].try_into().unwrap());
                }
            }
        }
    }

    fn rotate_root(&mut self) {
        // Try unused verified roots first, then cycle through known routes
        // instead of pinning the last one for all remaining attempts.
        let next = self
            .standby
            .iter()
            .position(|(_, state)| matches!(state, RootCheck::Verified))
            .or_else(|| {
                self.standby
                    .iter()
                    .position(|(_, state)| matches!(state, RootCheck::Previous))
            });
        if let Some(index) = next {
            let (root, state) = &mut self.standby[index];
            std::mem::swap(&mut self.root, root);
            *state = RootCheck::Previous;
            self.standby.rotate_left(index + 1);
        }
    }

    // A delayed, authenticated reply may have taken a previously selected
    // relay. Keep that working route for the announcement and renewal.
    fn prefer_reply_path(&mut self, src: SocketAddr) {
        if let Some((root, _)) = self
            .standby
            .iter_mut()
            .find(|(r, c)| r.addr == src && matches!(c, RootCheck::Previous))
        {
            std::mem::swap(&mut self.root, root);
        }
    }

    // Root handshakes only introduce us to the relay. Before requesting
    // configuration advertise our identity and protocol to the controller
    // itself. Its physical endpoint is unknown. No HELLO response grants access.
    async fn introduce_controller(&self, id: Id, key: &Key) -> Result<()> {
        let hello = self.me.hello(id, key, None);
        self.udp.send_to(&hello, self.root.addr).await?;
        Ok(())
    }

    async fn request(
        &mut self,
        id: Id,
        key: &Key,
        verb: u8,
        data: &[u8],
        public: Option<&[u8; 64]>,
    ) -> Result<Vec<u8>> {
        let mut buf = [0; fragments::MAX_PACKET + 1];
        let mut packets = fragments::Packets::default();
        let mut receive = transport::UdpReceive::default();
        // After a quick wake, a root can still prefer our previous UDP port
        // for ~19s (ZeroTierOne 1.16.2 Path::alive). Keep this socket alive
        // across that interval and re-confirm the return path before retrying.
        let waits: &[u64] = match verb {
            11 => &[1, 2, 4, 6, 7, 2, 2, 3],
            4 => &[1, 3, 5],
            _ => &[3, 3, 3],
        };
        let mut pending = Vec::<[u8; 8]>::with_capacity(waits.len());
        for (attempt, &wait) in waits.iter().enumerate() {
            if verb == 11 {
                if attempt != 0 {
                    self.rotate_root();
                    let hello = self
                        .me
                        .hello(self.root.id, &self.root.key, Some(self.root.addr));
                    self.udp.send_to(&hello, self.root.addr).await?;
                }
                self.introduce_controller(id, key).await?;
            }
            let req = self.me.packet(id, verb, data, key);
            pending.push(req[..8].try_into()?);
            self.udp.send_to(&req, self.root.addr).await?;
            // Prefer the first authenticated root for the initial WHOIS.
            // If it stays silent, another pinned root may supply the identity.
            let preparing = match verb {
                4 if attempt > 0 => Some(data.try_into()?),
                11 if public.is_some() => Some(id),
                _ => None,
            };
            if let Some(controller) = preparing {
                self.prepare_standbys(controller, matches!(attempt, 2 | 5))
                    .await;
            }
            let end = Instant::now() + Duration::from_secs(wait);
            while let Ok(result) =
                tokio::time::timeout_at(end, receive.recv_from(&self.udp, &mut buf)).await
            {
                let (len, src) = result?;
                let Some(mut p) = packets.accept(self.me.id, src, &buf[..len]) else {
                    continue;
                };
                let root = p[13..18] == self.root.id && src == self.root.addr;
                if !root && p[13..18] != id {
                    if let Some((other, check)) = self
                        .standby
                        .iter_mut()
                        .find(|(r, _)| src == r.addr && p[13..18] == r.id)
                    {
                        if decode(&mut p, &other.key).is_ok() {
                            if let Some(reply) = self.me.path_reply(&p, &other.key) {
                                // A failed optional probe must not abort the active request.
                                let _ = self.udp.send_to(&reply, other.addr).await;
                            } else {
                                if verb == 4
                                    && p.len() >= 37
                                    && p[27..29] == [3, 4]
                                    && matches!(check, RootCheck::Lookup(nonce) if p[29..37] == *nonce)
                                    && controller_public(&p[37..], data.try_into()?).is_ok()
                                {
                                    // This is the first successful WHOIS. The silent
                                    // root must now independently confirm the key.
                                    std::mem::swap(&mut self.root, other);
                                    *check = RootCheck::Ready;
                                    return Ok(p.split_off(37));
                                }
                                check.observe(&p, id, public);
                                if matches!(check, RootCheck::Ready) {
                                    if let Some(controller) = preparing {
                                        self.prepare_standbys(controller, false).await;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                let sender_key = if root { &self.root.key } else { key };
                if decode(&mut p, sender_key).is_err() {
                    continue;
                }
                // Both the root and the controller can ask for a return-path
                // check. Only send controller replies back via known relays.
                if root || (verb == 11 && self.relays().any(|r| r.addr == src)) {
                    if let Some(reply) = self.me.path_reply(&p, sender_key) {
                        self.udp.send_to(&reply, src).await?;
                        continue;
                    }
                }
                if p[13..18] != id {
                    continue;
                }
                #[cfg(test)]
                if verb == 11 && p[18] & 0x40 != 0 {
                    eprintln!("reassembled controller packet during startup");
                }
                if verb == 11 && p[27] == 12 {
                    self.prefer_reply_path(src);
                    return Ok(p.split_off(28));
                }
                if p.len() >= 37 && p[28] == verb && pending.iter().any(|nonce| p[29..37] == *nonce)
                {
                    if p[27] == 2 {
                        anyhow::bail!("request rejected {:?}", p.get(37));
                    }
                    if p[27] == 3 {
                        if verb == 11 {
                            self.prefer_reply_path(src);
                        }
                        return Ok(p.split_off(37));
                    }
                }
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("request {verb} timed out after {} attempts", pending.len()),
        )
        .into())
    }
    async fn lookup(&mut self, id: Id) -> Result<[u8; 64]> {
        let result = self
            .request(self.root.id, &self.root.key.clone(), 4, &id, None)
            .await?;
        controller_public(&result, id)
    }
    async fn config(&mut self, net: u64) -> Result<Policy> {
        let id = net.to_be_bytes()[..5].try_into()?;
        let public = self
            .lookup(id)
            .await
            .context("ZeroTier controller lookup")?;
        let key = self.me.agree(&public)?;
        let data = metadata(net);
        let raw = self
            .request(id, &key, 11, &data, Some(&public))
            .await
            .context("ZeroTier network configuration")?;
        Policy::load(&raw, net, self.me.id, public, key)
    }
}
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn live() -> Result<()> {
    let dir = std::env::var("ZT_TEST_DIR")?;
    let me = Local::load(Path::new(&dir))?;
    let mut node = Node::connect(me).await?;
    eprintln!("planet authenticated");
    let data = node
        .config(u64::from_str_radix(&std::env::var("ZT_TEST_NET")?, 16)?)
        .await?;
    eprintln!(
        "controller signature and IPv4 ownership verified: {}",
        data.ip
    );
    Ok(())
}
fn group(net: u64, ip: Ipv4Addr) -> Vec<u8> {
    let mut g = net.to_be_bytes().to_vec();
    g.extend([255; 6]);
    g.extend(ip.octets());
    g
}
fn gather(cfg: &Policy, ip: Ipv4Addr) -> Vec<u8> {
    let mut g = group(cfg.net, ip);
    g.insert(8, 1);
    g.extend(4u32.to_be_bytes());
    g.extend(&cfg.com);
    g
}
impl Node {
    // The root used to reach the controller may not know a particular
    // peer. Only include other pinned roots after their authenticated HELLO.
    fn relays(&self) -> impl Iterator<Item = &Root> {
        std::iter::once(&self.root).chain(
            self.standby
                .iter()
                .filter_map(|(r, state)| (!matches!(state, RootCheck::Hello(_))).then_some(r)),
        )
    }

    async fn refresh_roots(&mut self) -> Result<()> {
        let primary = &self.root;
        self.udp
            .send_to(
                &self.me.hello(primary.id, &primary.key, Some(primary.addr)),
                primary.addr,
            )
            .await?;
        for (root, state) in &mut self.standby {
            let hello = self.me.hello(root.id, &root.key, Some(root.addr));
            if let RootCheck::Hello(nonce) = state {
                nonce.copy_from_slice(&hello[..8]);
            }
            let _ = self.udp.send_to(&hello, root.addr).await;
        }
        Ok(())
    }

    async fn announce(&self, cfg: &Policy) -> Result<()> {
        let g = group(cfg.net, cfg.ip);
        for r in self.relays() {
            let sent = self
                .udp
                .send_to(&self.me.packet(r.id, 9, &g, &r.key), r.addr)
                .await;
            if r.id == self.root.id {
                sent?;
            }
        }
        self.udp
            .send_to(&self.me.packet(cfg.ctrl, 9, &g, &cfg.key), self.root.addr)
            .await?;
        Ok(())
    }
}
#[cfg(test)]
async fn pair() -> Result<((Node, Policy), (Node, Policy))> {
    let dir = std::env::var("ZT_TEST_DIR")?;
    let net = u64::from_str_radix(&std::env::var("ZT_TEST_NET")?, 16)?;
    let mut nodes = Vec::new();
    for path in [Path::new(&dir).to_path_buf(), Path::new(&dir).join("b")] {
        let mut node = Node::connect(Local::load(&path)?).await?;
        let cfg = node.config(net).await?;
        node.announce(&cfg).await?;
        nodes.push((node, cfg));
    }
    let b = nodes.pop().unwrap();
    let a = nodes.pop().unwrap();
    ensure!(a.1.ip != b.1.ip);
    eprintln!("managed IPv4 addresses {} {}", a.1.ip, b.1.ip);
    Ok((a, b))
}
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn live_gather() -> Result<()> {
    let ((mut a, p), (b, q)) = pair().await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let g = gather(&p, q.ip);
    for (id, key) in [(p.ctrl, &p.key)] {
        let result = timeout(Duration::from_secs(4), a.request(id, key, 13, &g, None)).await;
        let data = result??;
        ensure!(
            data.len() >= 29 && data[24..].chunks_exact(5).any(|v| v == b.me.id),
            "peer not discovered"
        );
    }
    Ok(())
}
mod transport;
pub use transport::{open, Engine};
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn live_data() -> Result<()> {
    let ((mut a, p), (mut b, q)) = pair().await?;
    let relay = std::env::var_os("ZT_FORCE_RELAY").is_some();
    a.relay_only = relay;
    b.relay_only = relay;
    let mut a = Engine::start(a, p, 7733).await?;
    let mut b = Engine::start(b, q, 7733).await?;
    for round in 0..3 {
        if round == 2 && std::env::var_os("ZT_REFRESH").is_some() {
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
        for (x, y) in [(&a, &b), (&b, &a)] {
            let data = rand::random::<[u8; 32]>();
            let mut buf = [0; 1500];
            let mut tries = 0;
            let flag = timeout(Duration::from_secs(25), async {
                loop {
                    tries += 1;
                    x.send_to(&data, y.local_addr()).await?;
                    if let Ok(packet) = timeout(Duration::from_secs(2), y.recv_from(&mut buf)).await
                    {
                        let (len, addr, flag) = packet?;
                        ensure!(addr == x.local_addr());
                        if buf[..len] == data {
                            return Ok::<_, anyhow::Error>(flag);
                        }
                    }
                }
            })
            .await??;
            ensure!(!relay || flag == braid_proto::channel::FLAG_RELAY_PATH);
            eprintln!("attempts {tries}");
            eprintln!("authenticated IPv4 UDP payload verified flags={flag}");
        }
    }
    a.shutdown().await?;
    b.shutdown().await?;
    Ok(())
}

fn metadata(net: u64) -> Vec<u8> {
    let meta = b"v=7\npv=b\nmajv=1\nminv=a\nrevv=0\nrevr=1\nmr=400\nmc=40\nmcr=40\nmt=40\nf=0";
    let mut data = net.to_be_bytes().to_vec();
    data.extend((meta.len() as u16).to_be_bytes());
    data.extend(meta);
    data.extend([0; 16]);
    data
}
