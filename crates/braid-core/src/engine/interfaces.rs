//! Only authenticated round trips can select an outgoing interface.
use super::*;

#[derive(Default)]
pub(super) struct Interfaces {
    pub socket: std::sync::Weak<DirectTransport>,
    pub links: Vec<(u32, Ipv4Addr, Ipv4Addr)>,
    pending: HashMap<u64, (SocketAddr, u32, Instant)>,
    winners: HashMap<SocketAddr, (u32, Instant, Duration)>,
}

impl Interfaces {
    pub fn new(socket: Option<&Arc<DirectTransport>>) -> Self {
        Self {
            socket: socket.map(Arc::downgrade).unwrap_or_default(),
            ..Self::default()
        }
    }
    pub fn refresh(&mut self, now: Instant) {
        self.pending
            .retain(|_, (_, _, sent)| now.duration_since(*sent) < Duration::from_secs(3));
        self.winners.retain(|addr, (idx, t, _)| {
            if now.duration_since(*t) < Duration::from_secs(25)
                && self.links.iter().any(|l| l.0 == *idx)
            {
                return true;
            }
            if let Some(socket) = self.socket.upgrade() {
                socket.prefer(*addr, None);
            }
            false
        });
    }
    pub fn ack(&mut self, seq: u64, addr: SocketAddr, now: Instant) {
        let Some((target, index, sent)) = self.pending.remove(&seq) else {
            return;
        };
        let elapsed = now.saturating_duration_since(sent);
        if target != addr || elapsed > Duration::from_secs(3) {
            return;
        }
        if let Some((_, last, best)) = self.winners.get(&addr) {
            if *last > sent || (*last == sent && *best <= elapsed) {
                return;
            }
        }
        if !self.links.iter().any(|l| l.0 == index) {
            return;
        }
        if let Some(socket) = self.socket.upgrade() {
            socket.prefer(addr, Some(index));
            self.winners.insert(addr, (index, sent, elapsed));
            tracing::debug!(index, ?elapsed, "authenticated interface selected");
        }
    }
}
impl EngineActor {
    pub(super) fn race_interfaces(&mut self, name: &str, addr: SocketAddr, now: Instant) {
        let IpAddr::V4(ip) = addr.ip() else { return };
        if self.interfaces.links.len() < 2 || self.interfaces.pending.len() >= 512 {
            return;
        }
        for (index, local, mask) in self.interfaces.links.clone() {
            if ip.is_private() && (u32::from(ip) ^ u32::from(local)) & u32::from(mask) != 0 {
                continue;
            }
            let Some((seq, frame)) = self.admin_probe(name, now) else {
                return;
            };
            if self
                .interfaces
                .socket
                .upgrade()
                .is_some_and(|s| s.try_via(&frame, addr, index).is_ok())
            {
                self.interfaces.pending.insert(seq, (addr, index, now));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_matching_fresh_responses_can_pin_an_interface() {
        let socket = Arc::new(
            DirectTransport::bind("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap(),
        );
        let mut routes = Interfaces::new(Some(&socket));
        let addr = "192.168.1.8:7733".parse().unwrap();
        let t = Instant::now();
        for i in 1..=4 {
            routes
                .links
                .push((i, Ipv4Addr::LOCALHOST, Ipv4Addr::BROADCAST));
            routes.pending.insert(i.into(), (addr, i, t));
        }
        routes.ack(1, "192.168.1.9:7733".parse().unwrap(), t);
        assert!(routes.winners.is_empty());
        routes.ack(2, addr, t + Duration::from_millis(3));
        routes.ack(3, addr, t + Duration::from_millis(9));
        routes.ack(4, addr, t + Duration::from_secs(4));
        assert_eq!(routes.winners[&addr].0, 2);
        routes.links.clear();
        routes.refresh(t + Duration::from_secs(5));
        assert!(routes.winners.is_empty());
    }
}
