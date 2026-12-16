use crate::{
    relay,
    wire::{Config, Offer},
};
use anyhow::{Context, Result};
use is::{
    stun::{StunMessage, StunPacket},
    Candidate, IceAgent, IceAgentEvent, IceCreds, Protocol,
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::net::UdpSocket;

type Key = [u8; 36];
pub type Update = (String, IceCreds, Offer);
struct Check {
    agent: IceAgent,
    remote: Option<SocketAddr>,
}
pub struct Paths {
    pub socket: UdpSocket,
    pub candidates: Vec<Candidate>,
    checks: HashMap<Key, Check>,
    pub strict: bool,
}
async fn gather(cfg: &Config) -> Result<(UdpSocket, Vec<Candidate>)> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    let mut servers = Vec::new();
    for host in cfg.stuns.iter().take(3) {
        let uri = host
            .uri
            .strip_prefix("stun:")
            .unwrap_or(&host.uri)
            .trim_start_matches('/');
        if let Ok(Ok(mut list)) =
            tokio::time::timeout(Duration::from_millis(800), tokio::net::lookup_host(uri)).await
        {
            if let Some(addr) = list.find(SocketAddr::is_ipv4) {
                servers.push(addr);
            }
        }
    }
    let route = UdpSocket::bind("0.0.0.0:0").await?;
    route
        .connect(
            servers
                .first()
                .copied()
                .unwrap_or("192.0.2.1:3478".parse()?),
        )
        .await?;
    let addr = SocketAddr::new(route.local_addr()?.ip(), socket.local_addr()?.port());
    let mut list = vec![Candidate::host(addr, Protocol::Udp)?];
    let mut buf = [0u8; 1500];
    for server in servers {
        let mut req = [
            0, 1, 0, 0, 33, 18, 164, 66, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        req[8..].copy_from_slice(&rand::random::<[u8; 12]>());
        if socket.send_to(&req, server).await.is_err() {
            continue;
        }
        if let Ok(Ok((len, src))) =
            tokio::time::timeout(Duration::from_millis(750), socket.recv_from(&mut buf)).await
        {
            if src != server || len < 20 || buf[8..20] != req[8..] {
                continue;
            }
            if let Some(mapped) = binding(&buf[..len]).filter(|a| *a != addr) {
                list.push(Candidate::server_reflexive(mapped, addr, Protocol::Udp)?);
                break;
            }
        }
    }
    Ok((socket, list))
}
impl Paths {
    pub async fn new(cfg: &Config, mode: &str) -> Result<Self> {
        let strict = mode == "direct";
        let (socket, candidates) = match if mode == "relay" {
            Err(anyhow::anyhow!("disabled"))
        } else {
            gather(cfg).await
        } {
            Ok(v) => v,
            _ if strict => anyhow::bail!("no ICE interface"),
            _ => (UdpSocket::bind("127.0.0.1:0").await?, Vec::new()),
        };
        Ok(Self {
            socket,
            candidates,
            strict,
            checks: HashMap::new(),
        })
    }
    pub fn update(&mut self, me: &str, (who, local, msg): Update) -> Result<()> {
        let key = relay::hash(&who);
        if msg.kind == 2 {
            let check = self.checks.get_mut(&key).context("no ICE offer")?;
            let c = Candidate::from_sdp_string(&format!(
                "candidate:{}",
                msg.credentials.trim_start_matches("candidate:")
            ))?;
            let addr = c.addr();
            if c.proto() == Protocol::Udp
                && addr.is_ipv4()
                && !addr.ip().is_loopback()
                && addr.port() >= 1024
                && check.agent.remote_candidates().count() < 16
            {
                check.agent.add_remote_candidate(c);
            }
        } else {
            let (u, p) = msg.credentials.split_once(':').context("credentials")?;
            if u.len() < 4 || p.len() < 22 || p.len() > 256 || u.len() > 256 {
                self.checks.remove(&key);
                return Ok(());
            }
            if self
                .checks
                .get(&key)
                .and_then(|a| a.agent.remote_credentials())
                .is_some_and(|r| r.ufrag == u && r.pass == p)
            {
                return Ok(());
            }
            let mut agent = IceAgent::new(local);
            agent.set_controlling(me > who.as_str());
            agent.set_remote_credentials(IceCreds {
                ufrag: u.into(),
                pass: p.into(),
            });
            for c in &self.candidates {
                agent.add_local_candidate(c.clone());
            }
            self.checks.insert(
                key,
                Check {
                    agent,
                    remote: None,
                },
            );
        }
        Ok(())
    }
    pub fn retain(&mut self, routes: &crate::Peers) {
        self.checks.retain(|k, _| routes.contains_key(k));
    }
    pub fn remote(&self, key: &Key) -> Option<SocketAddr> {
        self.checks.get(key)?.remote
    }
    pub fn receive(&mut self, src: SocketAddr, data: &[u8]) -> Option<Key> {
        if data.get(4..8) == Some(&[33, 18, 164, 66]) {
            let msg = StunMessage::parse(data).ok()?;
            let destination = self.candidates.first()?.addr();
            for c in self.checks.values_mut() {
                if c.agent.accepts_message(&msg) {
                    c.agent.handle_packet(
                        Instant::now(),
                        StunPacket {
                            proto: Protocol::Udp,
                            source: src,
                            destination,
                            message: msg,
                        },
                    );
                    break;
                }
            }
            return None;
        }
        self.checks
            .iter()
            .find_map(|(k, c)| (c.remote == Some(src)).then_some(*k))
    }
    pub async fn tick(&mut self) {
        let now = Instant::now();
        for c in self.checks.values_mut() {
            if c.agent.poll_timeout().is_none_or(|t| t <= now) {
                c.agent.handle_timeout(now);
            }
            while let Some(t) = c.agent.poll_transmit() {
                let _ = self.socket.send_to(&t.contents, t.destination).await;
            }
            while let Some(event) = c.agent.poll_event() {
                match event {
                    IceAgentEvent::NominatedSend { destination, .. } => {
                        c.remote = Some(destination)
                    }
                    IceAgentEvent::IceConnectionStateChange(s) if s.is_disconnected() => {
                        c.remote = None
                    }
                    _ => {}
                }
            }
        }
    }
    pub async fn send(
        &self,
        ws: &mut relay::Socket,
        version: u8,
        key: &Key,
        packet: &[u8],
    ) -> Result<()> {
        if let Some(addr) = self.remote(key) {
            if self.socket.send_to(packet, addr).await.is_ok() {
                return Ok(());
            }
        }
        if !self.strict {
            relay::send(ws, version, key, packet).await?;
        }
        Ok(())
    }
}

// Public discovery servers return unsigned bindings. Peer checks require ICE integrity.
fn binding(data: &[u8]) -> Option<SocketAddr> {
    let header = data.get(..20)?;
    if header[..2] != [1, 1]
        || header[4..8] != [33, 18, 164, 66]
        || data.len() != 20 + u16::from_be_bytes([header[2], header[3]]) as usize
    {
        return None;
    }
    let mut attrs = &data[20..];
    while attrs.len() >= 4 {
        let n = u16::from_be_bytes([attrs[2], attrs[3]]) as usize;
        let value = attrs.get(4..4 + n)?;
        if attrs[..2] == [0, 32] && n == 8 && value[1] == 1 {
            let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
            let ip = std::net::Ipv4Addr::from(
                u32::from_be_bytes(value[4..].try_into().ok()?) ^ 0x2112a442,
            );
            return (port > 0).then_some(SocketAddr::new(ip.into(), port));
        }
        attrs = attrs.get(4 + n.next_multiple_of(4)..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_rejects_truncated_bindings() {
        let mut data = vec![1, 1, 0, 12, 33, 18, 164, 66];
        data.extend([0; 12]);
        data.extend([0, 32, 0, 8, 0, 1, 0x21, 0x13, 0xe1, 0x12, 0xa6, 0x40]);
        assert_eq!(binding(&data), Some("192.0.2.2:1".parse().unwrap()));
        for n in 0..data.len() {
            assert_eq!(binding(&data[..n]), None);
        }
    }
    #[tokio::test]
    #[ignore = "requires internet access to the public NetBird STUN service"]
    async fn public_stun() {
        let cfg = Config {
            stuns: [443, 5555]
                .into_iter()
                .map(|p| crate::wire::Host {
                    uri: format!("stun:stun.netbird.io:{p}"),
                    protocol: 0,
                })
                .collect(),
            ..Default::default()
        };
        let (_, list) = gather(&cfg).await.unwrap();
        assert_eq!(list.len(), 2, "no reflexive address returned");
        assert_ne!(list[0].addr(), list[1].addr());
    }
}
