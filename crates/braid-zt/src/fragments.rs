//! Reassemble ZeroTier transport datagrams before the normal authenticated
//! decode. Network configuration chunks and IP fragments are separate layers.
use super::{Duration, HashMap, Id, Instant, SocketAddr};

const MAX_FRAGMENTS: usize = 7;
const MAX_PENDING: usize = 64;
pub(super) const MAX_PACKET: usize = 8192;
const TTL: Duration = Duration::from_secs(3);

struct Partial {
    started: Instant,
    total: usize,
    size: usize,
    pieces: [Vec<u8>; MAX_FRAGMENTS],
}

// The continuation header carries the packet ID and destination but no
// sender identity. Only combine pieces from the same physical socket.
#[derive(Default)]
pub(super) struct Packets(HashMap<(SocketAddr, [u8; 8]), Partial>);

impl Packets {
    pub(super) fn expire(&mut self) {
        self.0.retain(|_, p| p.started.elapsed() < TTL);
    }

    /// Returns an intact, still unauthenticated packet, or nothing. The
    /// original fragmentation flag is part of the authenticated header.
    pub(super) fn accept(&mut self, me: Id, src: SocketAddr, raw: &[u8]) -> Option<Vec<u8>> {
        if raw.len() > MAX_PACKET || raw.get(8..13)? != me {
            return None;
        }
        let (index, total, body) = if *raw.get(13)? == 0xff {
            let count = (*raw.get(14)? >> 4) as usize;
            let index = (raw[14] & 15) as usize;
            if !(2..=MAX_FRAGMENTS).contains(&count)
                || !(1..count).contains(&index)
                || raw.len() <= 16
                || raw[15] > 7
            {
                return None;
            }
            (index, count, &raw[16..])
        } else {
            if raw.len() < 28 {
                return None;
            }
            if raw[18] & 0x40 == 0 {
                return Some(raw.to_vec());
            }
            // The head alone does not specify how many pieces to expect.
            (0, 0, raw)
        };
        let key = (src, raw[..8].try_into().ok()?);
        self.expire();
        if self.0.len() >= MAX_PENDING && !self.0.contains_key(&key) {
            return None;
        }
        let packet = self.0.entry(key).or_insert_with(|| Partial {
            started: Instant::now(),
            total,
            size: 0,
            pieces: Default::default(),
        });
        if total != 0 && packet.total != 0 && total != packet.total {
            return None;
        }
        if !packet.pieces[index].is_empty() || packet.size + body.len() > MAX_PACKET {
            return None;
        }
        packet.total = packet.total.max(total);
        packet.size += body.len();
        packet.pieces[index] = body.to_vec();
        if packet.total == 0 || packet.pieces[..packet.total].iter().any(Vec::is_empty) {
            return None;
        }
        let packet = self.0.remove(&key)?;
        Some(packet.pieces[..packet.total].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{armor, decode, Zeroizing};

    const ME: Id = [1; 5];
    fn pieces() -> (Vec<u8>, Vec<u8>) {
        let mut packet = vec![0; 1446];
        packet[8..13].copy_from_slice(&ME);
        packet[13..18].copy_from_slice(&[2; 5]);
        packet[18] = 0x40;
        packet[27] = 6;
        packet[1445] = 42;
        armor(&mut packet, &[7; 32], true);
        let mut tail = packet[..13].to_vec();
        tail.extend([0xff, 0x21, 0]);
        tail.extend(packet.split_off(1432));
        (packet, tail)
    }

    #[test]
    fn out_of_order_fragments_still_require_whole_packet_authentication() {
        let mut rx = Packets::default();
        let src = SocketAddr::from(([127, 0, 0, 1], 9993));
        let other = SocketAddr::from(([127, 0, 0, 1], 9994));
        let (head, mut tail) = pieces();
        let key = Zeroizing::new([7; 32]);
        assert_eq!((head.len(), tail.len()), (1432, 30));
        assert!(rx.accept(ME, src, &tail).is_none());
        assert!(rx.accept(ME, src, &tail).is_none());
        assert!(rx.accept(ME, other, &head).is_none());
        assert!(rx.accept([2; 5], src, &head).is_none());
        let mut packet = rx.accept(ME, src, &head).unwrap();
        decode(&mut packet, &key).unwrap();
        assert_eq!(packet[1445], 42);
        tail[16] ^= 1;
        let mut corrupted = rx.accept(ME, other, &tail).unwrap();
        assert!(decode(&mut corrupted, &key).is_err());
        assert!(rx.0.is_empty());
    }

    #[test]
    fn incomplete_fragments_are_bounded_and_expire() {
        let mut rx = Packets::default();
        let src = SocketAddr::from(([127, 0, 0, 1], 9993));
        let (mut head, mut tail) = pieces();
        for n in 0..=16 {
            assert!(rx.accept(ME, src, &tail[..n]).is_none());
        }
        for invalid in [0, 0x11, 0x20, 0x22, 0x23, 0x81] {
            tail[14] = invalid;
            assert!(rx.accept(ME, src, &tail).is_none());
        }
        assert!(rx.0.is_empty());
        tail[14] = 0x21;
        for i in 0..=MAX_PENDING {
            tail[0] = i as u8;
            assert!(rx.accept(ME, src, &tail).is_none());
        }
        assert_eq!(rx.0.len(), MAX_PENDING);
        for partial in rx.0.values_mut() {
            partial.started -= TTL;
        }
        rx.expire();
        assert!(rx.0.is_empty());
        tail[0] = 0;
        head.resize(MAX_PACKET, 0);
        assert!(rx.accept(ME, src, &head).is_none());
        assert!(rx.accept(ME, src, &tail).is_none());
    }
}
