//! Signed, short-lived LAN hints. Only normal authenticated data probes establish a link.
use super::*;
use socket2::{Domain, Socket, Type};
use std::net::UdpSocket;
const PORT: u16 = 37734;
pub(super) struct Discovery {
    socket: UdpSocket,
    listen: SocketAddr,
    next: Instant,
    nets: Vec<(Ipv4Addr, Ipv4Addr)>,
    seen: HashMap<String, u64>,
}
impl Discovery {
    pub(super) fn refresh(&mut self) {
        self.next = Instant::now();
    }
    pub(super) fn open(listen: SocketAddr) -> std::io::Result<Self> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        s.set_reuse_address(true)?;
        s.set_broadcast(true)?;
        s.set_nonblocking(true)?;
        s.bind(&SocketAddr::from(([0, 0, 0, 0], PORT)).into())?;
        Ok(Self {
            socket: s.into(),
            listen,
            next: Instant::now(),
            nets: Vec::new(),
            seen: HashMap::new(),
        })
    }
    pub(super) fn on_link(&self, ip: Ipv4Addr) -> bool {
        ip.is_private()
            && self.nets.iter().any(|(local, mask)| {
                let host = u32::from(ip) & !u32::from(*mask);
                host != 0
                    && host != !u32::from(*mask)
                    && (u32::from(ip) ^ u32::from(*local)) & u32::from(*mask) == 0
            })
    }
}
impl EngineActor {
    pub(super) fn lan_candidate(&mut self, name: &str, addr: SocketAddr, now: Instant) -> bool {
        if addr.port() == 0
            || !self.lan.as_ref().is_some_and(|l| match addr.ip() {
                IpAddr::V4(ip) => l.on_link(ip),
                IpAddr::V6(ip) => l.listen.is_ipv6() && crate::ticket::usable_v6(ip),
            })
        {
            return false;
        }
        #[cfg(target_os = "linux")]
        self.race_interfaces(name, addr, now);
        if let Some((_, frame)) = self.admin_probe(name, now) {
            self.send(Path::new(DriverKind::Direct, addr), &frame);
        }
        true
    }
    pub(super) async fn lan_tick(&mut self, now: Instant) {
        let Some(lan) = self.lan.as_mut() else { return };
        if self.peers.is_empty() {
            return;
        }
        let mut candidates = Vec::new();
        if now >= lan.next {
            lan.next = now + Duration::from_secs(8);
            lan.nets.clear();
            #[cfg(target_os = "linux")]
            {
                self.interfaces.links.clear();
            }
            for interface in if_addrs::get_if_addrs().unwrap_or_default() {
                if let if_addrs::IfAddr::V6(ref v) = interface.addr {
                    if lan.listen.is_ipv6()
                        && crate::ticket::usable_v6(v.ip)
                        && (lan.listen.ip().is_unspecified() || lan.listen.ip() == IpAddr::V6(v.ip))
                    {
                        candidates.push(SocketAddr::from((v.ip, lan.listen.port())));
                    }
                }
                let if_addrs::IfAddr::V4(v) = interface.addr else {
                    continue;
                };
                let Some(broadcast) = v.broadcast else {
                    continue;
                };
                if !v.ip.is_private()
                    || self.config.overlay.cidr.contains(&v.ip)
                    || v.netmask.octets() == [255; 4]
                    || (!lan.listen.ip().is_unspecified() && lan.listen.ip() != IpAddr::V4(v.ip))
                {
                    continue;
                }
                #[cfg(target_os = "linux")]
                if lan.listen.ip().is_unspecified()
                    && !interface.is_p2p
                    && self.interfaces.links.len() < 8
                    && std::path::Path::new("/sys/class/net")
                        .join(&interface.name)
                        .join("device")
                        .exists()
                {
                    if let Some(index) = interface.index {
                        self.interfaces.links.push((index, v.ip, v.netmask));
                    }
                }
                lan.nets.push((v.ip, v.netmask));
                let mut b = b"BRLAN01".to_vec();
                b.extend(unix_time_ms().to_be_bytes());
                b.extend(v.ip.octets());
                b.extend(lan.listen.port().to_be_bytes());
                b.extend(self.identity.sign(&b).to_bytes());
                let _ = lan.socket.send_to(&b, (broadcast, PORT));
                candidates.push(SocketAddr::from((v.ip, lan.listen.port())));
            }
        }
        #[cfg(target_os = "linux")]
        if !candidates.is_empty() || self.interfaces.links.is_empty() {
            self.interfaces.refresh(now);
        }
        for _ in 0..4 {
            let mut b = [0; 86];
            let Ok((n, src)) = lan.socket.recv_from(&mut b) else {
                break;
            };
            if n != 85 || &b[..7] != b"BRLAN01" {
                continue;
            }
            let timestamp = u64::from_be_bytes(b[7..15].try_into().unwrap());
            let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&b[15..19]).unwrap());
            let port = u16::from_be_bytes([b[19], b[20]]);
            if timestamp.abs_diff(unix_time_ms()) > 30000
                || src.ip() != IpAddr::V4(ip)
                || port == 0
                || !lan.on_link(ip)
            {
                continue;
            }
            let sig = ed25519_dalek::Signature::from_slice(&b[21..85]).unwrap();
            if let Some((name, _)) = self.config.peers.iter().find(|(name, p)| {
                lan.seen.get(*name).copied().unwrap_or_default() < timestamp
                    && p.pubkey.verify_strict(&b[..21], &sig).is_ok()
            }) {
                lan.seen.insert(name.clone(), timestamp);
                let name = name.clone();
                let addr = SocketAddr::from((ip, port));
                self.attach_peer_endpoint(&name, DriverKind::Direct, addr, now);
                break;
            }
        }
        #[cfg(target_os = "linux")]
        if !candidates.is_empty() {
            let known: Vec<_> = self
                .peers
                .iter()
                .flat_map(|(name, peer)| {
                    peer.paths
                        .values()
                        .filter(|p| {
                            p.driver == DriverKind::Direct
                                && p.addr.port() != 0
                                && p.addr.ip().is_ipv4()
                                && !p.addr.ip().is_loopback()
                        })
                        .map(move |p| (name.clone(), p.addr))
                })
                .collect();
            for (name, addr) in known {
                self.race_interfaces(&name, addr, now);
            }
        }
        if candidates.is_empty() {
            return;
        }
        for name in self.mailboxes.keys().cloned().collect::<Vec<_>>() {
            if let Some(path) = self.control_path_for(&name) {
                for addr in candidates.iter().copied().take(4) {
                    self.send_control_on(
                        &name,
                        path,
                        &ControlMessage::Candidate { addr, reply: false },
                    )
                    .await;
                }
            }
        }
    }
}
