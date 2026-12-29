//! IPv4 address resolution for Ethernet peers. An ARP packet is never
//! evidence of membership or ownership of an address.
use super::{group, Id, Ipv4Addr};

// ZeroTierOne MAC::fromAddress, with the network bytes in little-endian order.
fn mac(net: u64, id: Id) -> [u8; 6] {
    let net = net.to_le_bytes();
    let first = (net[0] & 0xfe) | 2;
    let mut out = [0; 6];
    out[0] = if first == 0x52 { 0x32 } else { first };
    for i in 0..5 {
        out[i + 1] = id[i] ^ net[i + 1];
    }
    out
}

const ARP: [u8; 2] = [8, 6];
const IPV4_ETHERNET: [u8; 6] = [0, 1, 8, 0, 6, 4];

/// MULTICAST_FRAME for the target's IPv4 address resolution group. Only
/// addressed to specific candidates returned by a matching GATHER response.
pub(super) fn query(net: u64, me: Id, local: Ipv4Addr, target: Ipv4Addr) -> Vec<u8> {
    let mut out = group(net, target);
    out.insert(8, 0);
    out.extend(ARP);
    out.extend(IPV4_ETHERNET);
    out.extend([0, 1]);
    out.extend(mac(net, me));
    out.extend(local.octets());
    out.extend([0; 6]);
    out.extend(target.octets());
    out
}

#[derive(Debug, PartialEq)]
pub(super) enum Request {
    NeedCredentials,
    Verified(Ipv4Addr),
}

/// Only accept requests for our own IP. The caller supplies the address
/// verified against the controller's ownership certificate, if available.
pub(super) fn request(
    verb: u8,
    data: &[u8],
    net: u64,
    peer: Id,
    local: Ipv4Addr,
    owner: Option<Ipv4Addr>,
) -> Option<Request> {
    if data.get(..8)? != net.to_be_bytes() {
        return None;
    }
    let mut rest = &data[8..];
    let sender = mac(net, peer);
    match verb {
        6 => {}
        14 => {
            let flags = *rest.first()?;
            if flags & !0x06 != 0 {
                return None; // no inline COM, bridging or replication
            }
            rest = &rest[1..];
            if flags & 2 != 0 {
                rest = rest.get(4..)?; // optional implicit gather limit
            }
            if flags & 4 != 0 {
                if rest.get(..6)? != sender {
                    return None;
                }
                rest = &rest[6..];
            }
            if rest.get(..6)? != [255; 6] || rest.get(6..10)? != local.octets() {
                return None;
            }
            rest = &rest[10..];
        }
        _ => return None,
    }
    if rest.get(..2)? != ARP {
        return None;
    }
    let body = &rest[2..];
    if !(28..=46).contains(&body.len())
        || body[..6] != IPV4_ETHERNET
        || body[6..8] != [0, 1]
        || body[8..14] != sender
        || body[24..28] != local.octets()
    {
        return None;
    }
    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&body[14..18]).ok()?);
    if ip == local || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return None;
    }
    match owner {
        Some(addr) if addr == ip => Some(Request::Verified(addr)),
        None => Some(Request::NeedCredentials),
        _ => None,
    }
}

/// A unicast FRAME containing the answer for a verified network member.
pub(super) fn reply(net: u64, me: Id, local: Ipv4Addr, peer: Id, owner: Ipv4Addr) -> Vec<u8> {
    let mut out = net.to_be_bytes().to_vec();
    out.extend(ARP);
    out.extend(IPV4_ETHERNET);
    out.extend([0, 2]);
    out.extend(mac(net, me));
    out.extend(local.octets());
    out.extend(mac(net, peer));
    out.extend(owner.octets());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    const NET: u64 = 0x1122_3344_5566_7753;
    const PEER: Id = [1, 2, 3, 4, 5];
    const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
    const REMOTE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 7);

    #[test]
    fn arp_requires_verified_ownership_and_the_correct_group() {
        let q = query(NET, PEER, REMOTE, LOCAL);
        let parse = |bytes: &[u8]| request(14, bytes, NET, PEER, LOCAL, Some(REMOTE));
        assert_eq!(parse(&q), Some(Request::Verified(REMOTE)));
        assert_eq!(
            request(14, &q, NET, PEER, LOCAL, None),
            Some(Request::NeedCredentials)
        );
        assert_eq!(request(14, &q, NET, PEER, LOCAL, Some(LOCAL)), None);
        for end in 0..q.len() {
            assert_eq!(parse(&q[..end]), None);
        }
        for offset in [0, 8, 9, 15, 20, 21, 28, 29, 35, 45] {
            let mut invalid = q.clone();
            invalid[offset] ^= 1;
            assert_eq!(parse(&invalid), None);
        }
        let mut extended = q;
        extended[8] = 6;
        extended.splice(9..9, 4u32.to_be_bytes().into_iter().chain(mac(NET, PEER)));
        assert_eq!(parse(&extended), Some(Request::Verified(REMOTE)));
        extended[13] ^= 1;
        assert_eq!(parse(&extended), None);
    }

    #[test]
    fn unicast_arp_and_network_specific_mac() {
        let q = query(NET, PEER, REMOTE, LOCAL);
        let unicast = [&q[..8], &q[19..]].concat();
        assert_eq!(
            request(6, &unicast, NET, PEER, LOCAL, Some(REMOTE)),
            Some(Request::Verified(REMOTE))
        );
        let frame = reply(NET, [3; 5], LOCAL, PEER, REMOTE);
        assert_eq!(frame[8..10], ARP);
        assert_eq!(frame[16..18], [0, 2]);
        assert_eq!(frame[24..28], LOCAL.octets());
        assert_eq!(frame[28..34], [0x32, 0x76, 0x64, 0x56, 0x40, 0x36]);
        assert_eq!(frame[34..], REMOTE.octets());
        assert_eq!(request(6, &frame, NET, [3; 5], REMOTE, Some(LOCAL)), None);
    }
}
