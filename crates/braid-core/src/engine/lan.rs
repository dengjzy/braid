//! Signed, short-lived LAN hints. Only normal authenticated data probes establish a link.
use super::*;
use ed25519_dalek::VerifyingKey;
use socket2::{Domain, Socket, Type};
use std::net::UdpSocket;
const PORT: u16 = 37734;
const MAX_SEEN: usize = 512;
const SEEN_LIFETIME_MS: u64 = 60_000;
const MAX_FAILED_SRC: usize = 256;
const FAILED_SRC_COOLDOWN: Duration = Duration::from_secs(2);
const MAX_VERIFY_PER_TICK: usize = 64;

pub(super) struct Discovery {
    socket: UdpSocket,
    listen: SocketAddr,
    next: Instant,
    nets: Vec<(Ipv4Addr, Ipv4Addr)>,
    local_ips: Vec<Ipv4Addr>,
    seen: HashMap<(String, Ipv4Addr), u64>,
    failed_src: HashMap<Ipv4Addr, Instant>,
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
            local_ips: Vec::new(),
            seen: HashMap::new(),
            failed_src: HashMap::new(),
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
    fn record_seen(&mut self, name: &str, ip: Ipv4Addr, timestamp: u64, now_ms: u64) {
        self.seen
            .retain(|_, seen| seen.abs_diff(now_ms) <= SEEN_LIFETIME_MS);
        if self.seen.len() >= MAX_SEEN {
            if let Some(oldest) = self
                .seen
                .iter()
                .min_by_key(|(_, timestamp)| **timestamp)
                .map(|(key, _)| key.clone())
            {
                self.seen.remove(&oldest);
            }
        }
        self.seen.insert((name.to_string(), ip), timestamp);
    }
    fn record_failed_src(&mut self, ip: Ipv4Addr, now: Instant) {
        self.failed_src.retain(|_, until| *until > now);
        if self.failed_src.len() >= MAX_FAILED_SRC && !self.failed_src.contains_key(&ip) {
            if let Some(oldest) = self
                .failed_src
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(ip, _)| *ip)
            {
                self.failed_src.remove(&oldest);
            }
        }
        self.failed_src.insert(ip, now + FAILED_SRC_COOLDOWN);
    }
    fn process_beacon(
        &mut self,
        peers: &[(String, VerifyingKey)],
        src: SocketAddr,
        packet: &[u8],
        now: Instant,
        verify_budget: &mut usize,
    ) -> Option<(String, SocketAddr)> {
        if packet.len() != 85 || &packet[..7] != b"BRLAN01" {
            return None;
        }
        let timestamp = u64::from_be_bytes(packet[7..15].try_into().unwrap());
        let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&packet[15..19]).unwrap());
        let port = u16::from_be_bytes([packet[19], packet[20]]);
        if src.ip() != IpAddr::V4(ip) || port == 0 {
            return None;
        }
        // Our own broadcast loops back to the shared listening socket.
        if self.local_ips.contains(&ip) {
            return None;
        }
        if !self.on_link(ip) {
            return None;
        }
        if self.failed_src.get(&ip).is_some_and(|until| now < *until) {
            return None;
        }
        let now_ms = unix_time_ms();
        if timestamp.abs_diff(now_ms) > 30000 {
            return None;
        }
        let sig = ed25519_dalek::Signature::from_slice(&packet[21..85]).unwrap();
        let mut attempts = 0usize;
        let mut budget_exhausted = false;
        for (name, pubkey) in peers {
            if self
                .seen
                .get(&(name.clone(), ip))
                .copied()
                .unwrap_or_default()
                >= timestamp
            {
                continue;
            }
            if *verify_budget == 0 {
                budget_exhausted = true;
                break;
            }
            *verify_budget -= 1;
            attempts += 1;
            if pubkey.verify_strict(&packet[..21], &sig).is_ok() {
                self.record_seen(name, ip, timestamp, now_ms);
                return Some((name.clone(), SocketAddr::from((ip, port))));
            }
        }
        if attempts > 0 && !budget_exhausted {
            self.record_failed_src(ip, now);
        }
        None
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
        lan.failed_src.retain(|_, until| *until > now);
        let mut candidates = Vec::new();
        if now >= lan.next {
            lan.next = now + Duration::from_secs(8);
            lan.nets.clear();
            lan.local_ips.clear();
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
                lan.local_ips.push(v.ip);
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
        let peer_keys: Vec<(String, VerifyingKey)> = self
            .config
            .peers
            .iter()
            .map(|(name, peer)| (name.clone(), peer.pubkey))
            .collect();
        let mut verify_budget = MAX_VERIFY_PER_TICK;
        for _ in 0..4 {
            let mut b = [0; 86];
            let Ok((n, src)) = lan.socket.recv_from(&mut b) else {
                break;
            };
            let Some((name, addr)) =
                lan.process_beacon(&peer_keys, src, &b[..n], now, &mut verify_budget)
            else {
                continue;
            };
            self.attach_peer_endpoint(&name, DriverKind::Direct, addr, now);
            break;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    fn discovery() -> Discovery {
        Discovery {
            socket: UdpSocket::bind("127.0.0.1:0").unwrap(),
            listen: SocketAddr::from(([0, 0, 0, 0], 7933)),
            next: Instant::now(),
            nets: vec![(
                Ipv4Addr::new(192, 168, 1, 1),
                Ipv4Addr::new(255, 255, 255, 0),
            )],
            local_ips: Vec::new(),
            seen: HashMap::new(),
            failed_src: HashMap::new(),
        }
    }

    fn beacon(signer: &Identity, timestamp: u64, ip: Ipv4Addr, port: u16) -> Vec<u8> {
        let mut b = b"BRLAN01".to_vec();
        b.extend(timestamp.to_be_bytes());
        b.extend(ip.octets());
        b.extend(port.to_be_bytes());
        b.extend(signer.sign(&b).to_bytes());
        b
    }

    #[test]
    fn multi_nic_same_millisecond_beacons_are_both_accepted() {
        let peer = Identity::from_seed([3; 32]);
        let peers = vec![("peer".to_string(), peer.public_key())];
        let mut d = discovery();
        let now = Instant::now();
        let timestamp = unix_time_ms();
        let mut budget = MAX_VERIFY_PER_TICK;

        let first_ip = Ipv4Addr::new(192, 168, 1, 10);
        let second_ip = Ipv4Addr::new(192, 168, 1, 11);
        let first = beacon(&peer, timestamp, first_ip, 7933);
        let second = beacon(&peer, timestamp, second_ip, 7933);

        assert_eq!(
            d.process_beacon(
                &peers,
                SocketAddr::from((first_ip, 7933)),
                &first,
                now,
                &mut budget
            ),
            Some(("peer".to_string(), SocketAddr::from((first_ip, 7933))))
        );
        assert_eq!(
            d.process_beacon(
                &peers,
                SocketAddr::from((second_ip, 7933)),
                &second,
                now,
                &mut budget
            ),
            Some(("peer".to_string(), SocketAddr::from((second_ip, 7933))))
        );
        assert_eq!(d.seen.len(), 2);
        assert_eq!(budget, MAX_VERIFY_PER_TICK - 2);
    }

    #[test]
    fn self_originated_beacon_is_skipped_without_verifying_peers() {
        let peer = Identity::from_seed([3; 32]);
        let peers = vec![("peer".to_string(), peer.public_key())];
        let mut d = discovery();
        let now = Instant::now();
        let local_ip = Ipv4Addr::new(192, 168, 1, 20);
        d.local_ips.push(local_ip);
        let mut budget = MAX_VERIFY_PER_TICK;
        let packet = beacon(&peer, unix_time_ms(), local_ip, 7933);

        assert_eq!(
            d.process_beacon(
                &peers,
                SocketAddr::from((local_ip, 7933)),
                &packet,
                now,
                &mut budget
            ),
            None
        );
        assert_eq!(budget, MAX_VERIFY_PER_TICK);
        assert!(d.seen.is_empty());
        assert!(d.failed_src.is_empty());
    }

    #[test]
    fn spoofed_source_enters_cooldown_without_reverifying() {
        let peer = Identity::from_seed([3; 32]);
        let spoof = Identity::from_seed([9; 32]);
        let peers = vec![("peer".to_string(), peer.public_key())];
        let mut d = discovery();
        let now = Instant::now();
        let timestamp = unix_time_ms();
        let spoofed_ip = Ipv4Addr::new(192, 168, 1, 50);
        let src = SocketAddr::from((spoofed_ip, 7933));
        let mut budget = MAX_VERIFY_PER_TICK;

        let bad = beacon(&spoof, timestamp, spoofed_ip, 7933);
        assert_eq!(d.process_beacon(&peers, src, &bad, now, &mut budget), None);
        assert_eq!(budget, MAX_VERIFY_PER_TICK - 1);
        assert!(d.failed_src.contains_key(&spoofed_ip));

        let valid = beacon(&peer, timestamp, spoofed_ip, 7933);
        let cooldown_budget = budget;
        assert_eq!(
            d.process_beacon(
                &peers,
                src,
                &valid,
                now + Duration::from_millis(500),
                &mut budget
            ),
            None
        );
        assert_eq!(budget, cooldown_budget);

        assert_eq!(
            d.process_beacon(
                &peers,
                src,
                &valid,
                now + FAILED_SRC_COOLDOWN + Duration::from_millis(1),
                &mut budget
            ),
            Some(("peer".to_string(), SocketAddr::from((spoofed_ip, 7933))))
        );
        assert_eq!(budget, cooldown_budget - 1);
    }
}
