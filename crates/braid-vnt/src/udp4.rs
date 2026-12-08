// Shared by the two raw-IP engine adapters. No system interface or IP stack.
use pnet_packet::{
    ip::IpNextHeaderProtocols,
    ipv4::{self, Ipv4Packet, MutableIpv4Packet},
    udp::{self, MutableUdpPacket, UdpPacket},
    Packet,
};
use std::net::{SocketAddr, SocketAddrV4};

const IP_LEN: usize = 20;
const UDP_LEN: usize = 8;

pub fn encode(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let total = IP_LEN + UDP_LEN + payload.len();
    let mut bytes = vec![0; total];
    let mut ip = MutableIpv4Packet::new(&mut bytes).unwrap();
    ip.set_version(4);
    ip.set_header_length(5);
    ip.set_total_length(total as u16);
    ip.set_flags(ipv4::Ipv4Flags::DontFragment);
    ip.set_ttl(64);
    ip.set_next_level_protocol(IpNextHeaderProtocols::Udp);
    ip.set_source(*src.ip());
    ip.set_destination(*dst.ip());
    ip.set_checksum(ipv4::checksum(&ip.to_immutable()));
    let mut udp = MutableUdpPacket::new(&mut bytes[IP_LEN..]).unwrap();
    udp.set_source(src.port());
    udp.set_destination(dst.port());
    udp.set_length((UDP_LEN + payload.len()) as u16);
    udp.set_payload(payload);
    let sum = udp::ipv4_checksum(&udp.to_immutable(), src.ip(), dst.ip());
    udp.set_checksum(if sum == 0 { u16::MAX } else { sum });
    bytes
}

pub fn decode(bytes: &[u8], local: SocketAddrV4) -> Option<(SocketAddrV4, &[u8])> {
    let ip = Ipv4Packet::new(bytes)?;
    let header = usize::from(ip.get_header_length()) * 4;
    if ip.get_version() != 4
        || header < IP_LEN
        || header > bytes.len()
        || usize::from(ip.get_total_length()) != bytes.len()
        || ip.get_destination() != *local.ip()
        || ip.get_flags() & ipv4::Ipv4Flags::MoreFragments != 0
        || ip.get_fragment_offset() != 0
        || ip.get_next_level_protocol() != IpNextHeaderProtocols::Udp
        || ipv4::checksum(&ip) != ip.get_checksum()
    {
        return None;
    }
    let udp = UdpPacket::new(&bytes[header..])?;
    let sum = udp::ipv4_checksum(&udp, &ip.get_source(), local.ip());
    if udp.get_destination() != local.port()
        || udp.get_source() == 0
        || usize::from(udp.get_length()) != udp.packet().len()
        || (udp.get_checksum() != 0 && udp.get_checksum() != if sum == 0 { u16::MAX } else { sum })
    {
        return None;
    }
    Some((
        SocketAddrV4::new(ip.get_source(), udp.get_source()),
        &bytes[header + UDP_LEN..],
    ))
}

pub fn receive(bytes: &[u8], local: SocketAddrV4, out: &mut [u8]) -> Option<(usize, SocketAddr)> {
    let (peer, data) = decode(bytes, local)?;
    if data.len() > out.len() {
        return None;
    }
    out[..data.len()].copy_from_slice(data);
    Some((data.len(), peer.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_udp_endpoints_checksums_and_lengths() {
        let src = "10.1.2.3:4523".parse().unwrap();
        let dst = "10.1.2.8:998".parse().unwrap();
        for payload in [&b""[..], b"abc", &[0xa3; 1500]] {
            let mut packet = encode(src, dst, payload);
            assert_eq!(decode(&packet, dst), Some((src, payload)));
            assert_eq!(decode(&packet, src), None);
            assert_eq!(decode(&packet[..packet.len() - 1], dst), None);
            *packet.last_mut().unwrap() ^= 1;
            if !payload.is_empty() {
                assert_eq!(decode(&packet, dst), None);
            }
        }
    }
}
