//! A NetBird IPv4 UDP endpoint for Braid. Only routes to managed /32 peers.
mod ice;
mod management;
mod relay;
mod signal;
mod wire;
use anyhow::{ensure, Context, Result};
use boringtun::noise::{Tunn, TunnResult};
use braid_proto::{
    channel::FLAG_RELAY_PATH,
    rpc::{PathKind, PeerEndpoint, PeersResult, StartParams},
};
use futures_util::{SinkExt, StreamExt};
use management::{Identity, Session};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::Path,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch, Mutex},
    task::JoinHandle,
};
use tokio_tungstenite::tungstenite::Message;
use wire::{Network, Rule};

struct Peer {
    ip: Ipv4Addr,
    name: String,
    tunnel: Tunn,
}
type Peers = HashMap<[u8; 36], Peer>;
type Datagram = (SocketAddrV4, Vec<u8>);
fn peers(map: &Network, id: &Identity) -> Result<Peers> {
    let mut peers = Peers::new();
    let mut seen = std::collections::HashSet::new();
    for (i, p) in map.peers.iter().enumerate() {
        let Some(ip) = p
            .ips
            .iter()
            .find_map(|s| s.strip_suffix("/32")?.parse::<Ipv4Addr>().ok())
        else {
            continue;
        };
        ensure!(seen.insert(ip), "ambiguous peer address");
        let key = management::decode_key(&p.key)?;
        ensure!(
            x25519_dalek::StaticSecret::from(*id.private)
                .diffie_hellman(&key.into())
                .was_contributory(),
            "invalid peer key"
        );
        let tunnel = Tunn::new(
            (*id.private).into(),
            key.into(),
            None,
            None,
            i as u32 + 1,
            None,
        );
        peers.insert(
            relay::hash(&p.key),
            Peer {
                ip,
                name: p.name.split('.').next().unwrap_or_default().into(),
                tunnel,
            },
        );
    }
    Ok(peers)
}

fn allowed(rules: &[Rule], ip: Ipv4Addr, direction: i32, port: u16) -> bool {
    let mut accept = false;
    for r in rules {
        if r.direction != direction || !matches!(r.protocol, 1 | 3) {
            continue;
        }
        let matches = if r.sources.is_empty() {
            r.ip == "0.0.0.0" || r.ip.parse() == Ok(ip)
        } else {
            r.sources.iter().any(|src| match src.as_slice() {
                [a, b, c, d, bits] if *bits <= 32 => {
                    (u32::from(ip) ^ u32::from_be_bytes([*a, *b, *c, *d])).leading_zeros()
                        >= u32::from(*bits)
                }
                [prefix @ .., bits]
                    if prefix.len() == 16
                        && (96..=128).contains(bits)
                        && prefix[..12] == ip.to_ipv6_mapped().octets()[..12] =>
                {
                    let v = u128::from_be_bytes(prefix.try_into().unwrap());
                    (u128::from(ip.to_ipv6_mapped()) ^ v).leading_zeros() >= u32::from(*bits)
                }
                _ => {
                    src.as_slice() == ip.octets() || src.as_slice() == ip.to_ipv6_mapped().octets()
                }
            })
        };
        if !matches {
            continue;
        }
        let port_ok = if let Some(info) = &r.info {
            if let Some(p) = info.port {
                p == port as u32
            } else {
                info.range
                    .as_ref()
                    .is_some_and(|range| (range.start..=range.end).contains(&(port as u32)))
            }
        } else {
            r.port.is_empty() || r.port.parse() == Ok(port)
        };
        if port_ok {
            if r.action != 0 {
                return false;
            }
            accept = true
        }
    }
    accept
}
fn local_ip(map: &Network, login: &wire::Response) -> Result<Ipv4Addr> {
    Ok(map
        .local
        .as_ref()
        .or(login.local.as_ref())
        .context("no NetBird address")?
        .address
        .split('/')
        .next()
        .unwrap_or_default()
        .parse()?)
}
pub struct Engine {
    pub local: SocketAddr,
    to: mpsc::Sender<Datagram>,
    from: Mutex<mpsc::Receiver<(SocketAddrV4, Vec<u8>, u8)>>,
    current: watch::Receiver<Vec<PeerEndpoint>>,
    worker: JoinHandle<Result<()>>,
}
impl Engine {
    pub async fn open(params: StartParams) -> Result<Self> {
        let dir = Path::new(&params.state_dir);
        let id = Identity::load(dir)?;
        let get = |k: &str| params.driver_config.get(k).and_then(|v| v.as_str());
        let nested = get("setup_key_file").filter(|s| !s.is_empty());
        let inline = get("setup_key").unwrap_or("").trim();
        ensure!(
            nested.is_none() || inline.is_empty(),
            "ambiguous NetBird setup key"
        );
        let key = zeroize::Zeroizing::new(match nested {
            Some(path) => std::fs::read_to_string(path).context("cannot read setup key")?,
            None => inline.to_owned(),
        });
        ensure!(
            params
                .driver_config
                .get("management_url")
                .is_none_or(|v| v.is_string()),
            "invalid management URL"
        );
        let mut session = tokio::time::timeout(
            std::time::Duration::from_secs(35),
            Session::start(
                id,
                &params.node_name,
                key.trim(),
                get("management_url").unwrap_or("https://api.netbird.io:443"),
            ),
        )
        .await??;
        let mut initial =
            tokio::time::timeout(std::time::Duration::from_secs(12), session.next()).await??;
        let map = initial.map.take().context("no NetBird network map")?;
        let ip = local_ip(&map, &session.login)?;
        ensure!(
            params.listen_port != 0 && !ip.is_unspecified(),
            "invalid UDP endpoint"
        );
        let local = SocketAddrV4::new(ip, params.listen_port);
        let mut cfg = initial
            .config
            .filter(|c| c.relay.is_some())
            .or_else(|| session.login.config.clone())
            .context("missing relay credentials")?;
        if let Some(login) = &session.login.config {
            if cfg.signal.is_none() {
                cfg.signal = login.signal.clone();
            }
            if cfg.auth.is_empty() {
                cfg.auth.clone_from(&login.auth);
            }
        }
        session.login.config = Some(cfg.clone());
        // A cloud pair can select the same home relay when geo-DNS splits the peers.
        if let Some(region) = get("cloud_relay") {
            ensure!(
                get("management_url").is_none()
                    && region.len() <= 63
                    && !region.is_empty()
                    && region
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "invalid NetBird cloud relay"
            );
            cfg.relay
                .as_mut()
                .context("no relay configuration")?
                .urls
                .insert(0, format!("rels://{region}.relay.netbird.io:443"));
        }
        let (socket, version, addr) = relay::connect(&cfg, &session.id).await?;
        let (to, out) = mpsc::channel(128);
        let (input, from) = mpsc::channel(128);
        let (tx, current) = watch::channel(Vec::new());
        let (keys, rx) = watch::channel(map.peers.iter().map(|p| p.key.clone()).collect());
        let mode = get("ice_mode").unwrap_or("auto");
        ensure!(
            matches!(mode, "auto" | "relay" | "direct"),
            "invalid ice_mode"
        );
        let relay_only = mode == "relay";
        let paths = ice::Paths::new(&cfg, mode).await?;
        let candidates = paths.candidates.clone();
        let (updates, changes) = mpsc::channel(64);
        let signal_id = session.id.clone();
        let worker = tokio::spawn(async move {
            let traffic = run(
                session, map, local, socket, version, out, input, paths, changes, tx, keys,
            );
            if let Some(host) = cfg.signal.filter(|_| !relay_only) {
                tokio::select! {result=traffic=>result,result=signal::run(signal_id,host,cfg.auth,addr,candidates,updates,rx)=>result}
            } else {
                traffic.await
            }
        });
        Ok(Self {
            local: local.into(),
            to,
            from: Mutex::new(from),
            current,
            worker,
        })
    }
    pub fn peers(&self) -> PeersResult {
        PeersResult {
            peers: self.current.borrow().clone(),
        }
    }
    pub fn status(&self) -> (bool, &'static str) {
        if self.worker.is_finished() {
            (false, "NetBird disconnected")
        } else {
            (true, "NetBird management and relay connected")
        }
    }
    pub async fn send(&self, data: &[u8], peer: SocketAddr) -> Result<()> {
        let SocketAddr::V4(peer) = peer else {
            anyhow::bail!("NetBird requires IPv4")
        };
        ensure!(data.len() <= 8192, "oversized NetBird datagram");
        self.to
            .try_send((peer, data.to_vec()))
            .map_err(|_| anyhow::anyhow!("NetBird unavailable"))
    }
    pub async fn recv(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr, u8)> {
        let (addr, packet, flags) = self
            .from
            .lock()
            .await
            .recv()
            .await
            .context("NetBird stream ended")?;
        ensure!(packet.len() <= buf.len(), "short receive buffer");
        buf[..packet.len()].copy_from_slice(&packet);
        Ok((packet.len(), addr.into(), flags))
    }
    pub async fn stop(&mut self) -> Result<()> {
        self.worker.abort();
        let _ = (&mut self.worker).await;
        Ok(())
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

async fn run(
    mut session: Session,
    mut map: Network,
    local: SocketAddrV4,
    mut ws: relay::Socket,
    version: u8,
    mut out: mpsc::Receiver<Datagram>,
    input: mpsc::Sender<(SocketAddrV4, Vec<u8>, u8)>,
    mut paths: ice::Paths,
    mut changes: mpsc::Receiver<ice::Update>,
    tx: watch::Sender<Vec<PeerEndpoint>>,
    keys: watch::Sender<std::collections::HashSet<String>>,
) -> Result<()> {
    let mut routes = peers(&map, &session.id)?;
    enum Event {
        Sync(Result<wire::Response>),
        Send(Option<Datagram>),
        Frame(Option<std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>),
        Tick,
        Packet([u8; 36], Vec<u8>, u8),
    }
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut last = tokio::time::Instant::now();
    let mut udp = vec![0; 9000];
    let mut pulse = tokio::time::interval(Duration::from_millis(25));
    let mut scratch = vec![0u8; 65536];
    loop {
        let event = tokio::select! {
            Some(change)=changes.recv()=>{if routes.contains_key(&relay::hash(&change.0)){let _=paths.update(&session.id.public,change);}continue},
            _=pulse.tick()=>{paths.tick().await;continue},
            r=paths.socket.recv_from(&mut udp)=>{
                let (len,src)=r?;
                let Some(key)=paths.receive(src,&udp[..len]) else{continue};
                Event::Packet(key,udp[..len].to_vec(),0)
            },
            update=session.next()=>Event::Sync(update),
            data=out.recv()=>Event::Send(data),
            msg=ws.next()=>Event::Frame(msg),
            _=tick.tick()=>Event::Tick,
        };
        let event = if let Event::Frame(msg) = event {
            last = tokio::time::Instant::now();
            let frame = match msg.context("relay closed")?? {
                Message::Binary(data) => data,
                Message::Close(_) => anyhow::bail!("relay closed"),
                Message::Ping(_) => {
                    ws.flush().await?;
                    continue;
                }
                _ => continue,
            };
            if frame.len() < 2 || frame[0] != version {
                continue;
            }
            match frame[1] {
                4 => anyhow::bail!("relay disconnected"),
                5 => {
                    ws.send(Message::Binary(vec![version, 5].into())).await?;
                    continue;
                }
                3 if (39..=8820).contains(&frame.len()) => {}
                _ => continue,
            }
            let key: [u8; 36] = frame[2..38].try_into()?;
            if paths.strict {
                continue;
            }
            Event::Packet(key, frame[38..].to_vec(), FLAG_RELAY_PATH)
        } else {
            event
        };
        match event {
            Event::Sync(update) => {
                let update = update?;
                if let Some(config) = update.config {
                    if let Some(original) = &session.login.config {
                        ensure!(
                            config.auth == original.auth
                                && config.relay == original.relay
                                && config.signal == original.signal,
                            "NetBird credentials changed; reconnect"
                        );
                    }
                }
                if let Some(next) = update.map {
                    ensure!(
                        next.serial >= map.serial
                            && local_ip(&next, &session.login)? == *local.ip(),
                        "NetBird network changed"
                    );
                    keys.send_replace(next.peers.iter().map(|p| p.key.clone()).collect());
                    let mut updated = peers(&next, &session.id)?;
                    for (key, p) in &mut updated {
                        if let Some(old) = routes.remove(key) {
                            if old.ip == p.ip {
                                p.tunnel = old.tunnel;
                            }
                        }
                    }
                    routes = updated;
                    paths.retain(&routes);
                    map = next;
                }
            }
            Event::Send(data) => {
                let Some((peer, bytes)) = data else {
                    return Ok(());
                };
                if !allowed(&map.rules, *peer.ip(), 1, peer.port()) {
                    continue;
                }
                let Some((key, p)) = routes.iter_mut().find(|(_, p)| p.ip == *peer.ip()) else {
                    continue;
                };
                if let TunnResult::WriteToNetwork(packet) = p
                    .tunnel
                    .encapsulate(&braid_udp4::encode(local, peer, &bytes), &mut scratch)
                {
                    paths.send(&mut ws, version, key, packet).await?;
                }
            }
            Event::Frame(_) => unreachable!(),
            Event::Packet(key, data, flags) => {
                let Some(p) = routes.get_mut(&key) else {
                    continue;
                };
                let mut packet = &data[..];
                loop {
                    match p.tunnel.decapsulate(None, packet, &mut scratch) {
                        TunnResult::WriteToNetwork(bytes) => {
                            paths.send(&mut ws, version, &key, bytes).await?
                        }
                        TunnResult::WriteToTunnelV4(ip, src) if src == p.ip => {
                            if let Some((sender, data)) = braid_udp4::decode(ip, local) {
                                if sender.ip() == &p.ip
                                    && allowed(&map.rules, p.ip, 0, local.port())
                                {
                                    let _ = input.try_send((sender, data.to_vec(), flags));
                                }
                            }
                            break;
                        }
                        _ => break,
                    }
                    packet = &[];
                }
            }
            Event::Tick => {
                ensure!(
                    last.elapsed() < Duration::from_secs(120),
                    "relay idle timeout"
                );
                for (key, p) in &mut routes {
                    if paths.strict && paths.remote(key).is_none() {
                        continue;
                    }
                    if p.tunnel
                        .time_since_last_handshake()
                        .is_none_or(|age| age.as_secs() >= 120)
                        && allowed(&map.rules, p.ip, 1, local.port())
                    {
                        if let TunnResult::WriteToNetwork(bytes) =
                            p.tunnel.format_handshake_initiation(&mut scratch, false)
                        {
                            paths.send(&mut ws, version, key, bytes).await?;
                        }
                    }
                    if let TunnResult::WriteToNetwork(bytes) = p.tunnel.update_timers(&mut scratch)
                    {
                        paths.send(&mut ws, version, key, bytes).await?;
                    }
                }
                tx.send_replace(
                    routes
                        .iter()
                        .map(|(key, p)| PeerEndpoint {
                            underlay_ip: p.ip.into(),
                            port: local.port(),
                            hostname: p.name.clone(),
                            online: p
                                .tunnel
                                .time_since_last_handshake()
                                .is_some_and(|t| t.as_secs() < 180),
                            path: if paths.remote(key).is_some() {
                                PathKind::Direct
                            } else {
                                PathKind::Relay
                            },
                            rtt_ms: None,
                        })
                        .collect(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_source_prefixes() {
        let mut r = Rule {
            protocol: 3,
            sources: vec![vec![100, 64, 1, 0, 24]],
            ..Default::default()
        };
        let ip = Ipv4Addr::new(100, 64, 1, 99);
        assert!(allowed(std::slice::from_ref(&r), ip, 0, 7733));
        assert!(!allowed(
            std::slice::from_ref(&r),
            Ipv4Addr::new(100, 64, 2, 99),
            0,
            7733
        ));
        r.sources = vec![vec![0, 0, 0, 0, 0]];
        assert!(allowed(std::slice::from_ref(&r), ip, 0, 7733));
        r.sources = vec![vec![100, 64, 1, 99, 33]];
        assert!(!allowed(&[r], ip, 0, 7733));
    }
    #[test]
    fn deny_by_default_and_scope_by_port_and_direction() {
        let ip = Ipv4Addr::LOCALHOST;
        let rule = Rule {
            ip: ip.to_string(),
            port: "80".into(),
            protocol: 3,
            ..Default::default()
        };
        let rules = &[rule];
        assert!(!allowed(&[], ip, 0, 80));
        assert!(allowed(rules, ip, 0, 80));
        assert!(!allowed(rules, ip, 1, 80));
        assert!(!allowed(rules, ip, 0, 81));
        assert!(!allowed(rules, Ipv4Addr::UNSPECIFIED, 0, 80));
    }
    #[test]
    fn deny_wins_and_sources_override_wildcard() {
        let ip = Ipv4Addr::LOCALHOST;
        let mut rule = Rule {
            ip: "0.0.0.0".into(),
            protocol: 1,
            ..Default::default()
        };
        let mut deny = rule.clone();
        deny.action = 1;
        assert!(!allowed(&[deny.clone(), rule.clone()], ip, 0, 80));
        assert!(!allowed(&[rule.clone(), deny], ip, 0, 80));
        rule.sources = vec![vec![10, 0, 0, 1]];
        assert!(!allowed(&[rule], ip, 0, 80));
    }
}
