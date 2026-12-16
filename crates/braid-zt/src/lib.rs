#[cfg(test)]
use tokio::time::timeout;
mod policy;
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
const PLANET: &[u8] = include_bytes!("planet.bin");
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
    fn hello(&self, to: Id, key: &Key, addr: SocketAddr) -> Vec<u8> {
        let mut b = VERSION.to_vec();
        b.extend(now().to_be_bytes());
        b.extend(self.id);
        b.push(0);
        b.extend(self.public);
        b.push(0);
        if let SocketAddr::V4(a) = addr {
            b.push(4);
            b.extend(a.ip().octets());
            b.extend(a.port().to_be_bytes());
        } else {
            b.push(0)
        }
        b.extend(&PLANET[1..17]);
        self.packet(to, 1, &b, key)
    }
}
struct Root {
    id: Id,
    addr: SocketAddr,
    key: Key,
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
    relay_only: bool,
}
impl Node {
    async fn connect(me: Local) -> Result<Self> {
        let udp = UdpSocket::bind("0.0.0.0:0").await?;
        let roots = roots(&me)?;
        let mut buf = [0; 8192];
        for _ in 0..3 {
            let mut pending = Vec::new();
            for r in &roots {
                let p = me.hello(r.id, &r.key, r.addr);
                udp.send_to(&p, r.addr).await?;
                pending.push(p);
            }
            let end = Instant::now() + Duration::from_secs(3);
            while let Ok(Ok((len, src))) =
                tokio::time::timeout_at(end, udp.recv_from(&mut buf)).await
            {
                let mut p = buf[..len].to_vec();
                if let Some(i) = roots.iter().position(|r| r.addr == src) {
                    if len >= 37
                        && p[8..13] == me.id
                        && p[13..18] == roots[i].id
                        && decode(&mut p, &roots[i].key).is_ok()
                        && p.get(27..29) == Some(&[3, 1])
                        && p.get(29..37) == Some(&pending[i][..8])
                    {
                        return Ok(Self {
                            me,
                            udp,
                            relay_only: false,
                            root: roots.into_iter().nth(i).unwrap(),
                        });
                    }
                }
            }
        }
        anyhow::bail!("no authenticated planet reply")
    }
    async fn request(&self, id: Id, key: &Key, verb: u8, data: &[u8]) -> Result<Vec<u8>> {
        let mut buf = [0; 8192];
        for _ in 0..3 {
            let req = self.me.packet(id, verb, data, key);
            self.udp.send_to(&req, self.root.addr).await?;
            let end = Instant::now() + Duration::from_secs(3);
            while let Ok(Ok((len, _))) =
                tokio::time::timeout_at(end, self.udp.recv_from(&mut buf)).await
            {
                let mut p = buf[..len].to_vec();
                if len < 28
                    || p[8..13] != self.me.id
                    || p[13..18] != id
                    || decode(&mut p, key).is_err()
                {
                    continue;
                }
                if verb == 11 && p[27] == 12 {
                    return Ok(p.split_off(28));
                }
                if p.len() >= 37 && p[28] == verb && p[29..37] == req[..8] {
                    if p[27] == 2 {
                        anyhow::bail!("request rejected {:?}", p.get(37));
                    }
                    if p[27] == 3 {
                        return Ok(p.split_off(37));
                    }
                }
            }
        }
        anyhow::bail!("request {verb} timed out")
    }
    async fn lookup(&self, id: Id) -> Result<[u8; 64]> {
        let result = self.request(self.root.id, &self.root.key, 4, &id).await?;
        ensure!(
            result.len() >= 71 && result[..5] == id && result[5] == 0,
            "invalid identity"
        );
        Ok(result[6..70].try_into()?)
    }
    async fn config(&self, net: u64) -> Result<Policy> {
        let id = net.to_be_bytes()[..5].try_into()?;
        let public = self.lookup(id).await?;
        let key = self.me.agree(&public)?;
        let data = metadata(net);
        let raw = self.request(id, &key, 11, &data).await?;
        Policy::load(&raw, net, self.me.id, public, key)
    }
}
#[cfg(test)]
#[tokio::test]
#[ignore]
async fn live() -> Result<()> {
    let dir = std::env::var("ZT_TEST_DIR")?;
    let me = Local::load(Path::new(&dir))?;
    let node = Node::connect(me).await?;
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
    async fn announce(&self, cfg: &Policy) -> Result<()> {
        let g = group(cfg.net, cfg.ip);
        for (id, key) in [(self.root.id, &self.root.key), (cfg.ctrl, &cfg.key)] {
            self.udp
                .send_to(&self.me.packet(id, 9, &g, key), self.root.addr)
                .await?;
        }
        Ok(())
    }
}
#[cfg(test)]
async fn pair() -> Result<((Node, Policy), (Node, Policy))> {
    let dir = std::env::var("ZT_TEST_DIR")?;
    let net = u64::from_str_radix(&std::env::var("ZT_TEST_NET")?, 16)?;
    let mut nodes = Vec::new();
    for path in [Path::new(&dir).to_path_buf(), Path::new(&dir).join("b")] {
        let node = Node::connect(Local::load(&path)?).await?;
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
    let ((a, p), (b, q)) = pair().await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let g = gather(&p, q.ip);
    for (id, key) in [(p.ctrl, &p.key)] {
        let result = timeout(Duration::from_secs(4), a.request(id, key, 13, &g)).await;
        let data = result??;
        ensure!(
            data.len() >= 29 && data[24..].chunks_exact(5).any(|v| v == b.me.id),
            "peer not discovered"
        );
    }
    Ok(())
}
mod transport;
pub use transport::{open, self_test, Engine};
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
            ensure!(!relay || flag == braid_proto::ipc::FLAG_RELAY_PATH);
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
