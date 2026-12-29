//! IPv4 packet classification and TCP MSS clamping for the Braid data plane.

use std::net::Ipv4Addr;

const IPV4_MIN_HEADER_LEN: usize = 20;
const IPV4_FRAGMENT_MASK: u16 = 0x3fff; // More Fragments and fragment offset.
const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const TCP_MIN_HEADER_LEN: usize = 20;
const TCP_CHECKSUM_OFFSET: usize = 16;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_ACK: u8 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Summary {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub proto: u8,
    pub header_len: usize,
    /// Bytes following the IPv4 header within the declared total length.
    pub payload_len: usize,
    pub tcp_flags: Option<u8>,
    /// Bytes after the TCP header and its options.
    pub tcp_payload_len: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketClass {
    Icmp,
    TcpControl,
    SmallInteractive,
    Bulk,
    /// An IPv4 fragment whose complete transport payload is unavailable.
    Other,
}

/// Classifies an IPv4 packet from its declared headers and lengths.
///
/// The threshold applies to TCP data or, for other unfragmented protocols,
/// the IPv4 payload. ICMP is identified directly from the IPv4 protocol field.
pub fn classify_ipv4_packet(
    packet: &[u8],
    small_payload_threshold: usize,
) -> Option<(Ipv4Summary, PacketClass)> {
    let ipv4 = Ipv4Header::parse(packet)?;
    let payload = &packet[ipv4.header_len..ipv4.total_len];
    let mut summary = Ipv4Summary {
        src: Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]),
        dst: Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]),
        proto: ipv4.proto,
        header_len: ipv4.header_len,
        payload_len: payload.len(),
        tcp_flags: None,
        tcp_payload_len: None,
    };

    if ipv4.proto == IP_PROTO_ICMP {
        return Some((summary, PacketClass::Icmp));
    }
    if ipv4.fragmented {
        return Some((summary, PacketClass::Other));
    }

    if ipv4.proto == IP_PROTO_TCP {
        let tcp_payload_len = payload.len() - tcp_header_len(payload)?;
        let flags = payload[13];
        summary.tcp_flags = Some(flags);
        summary.tcp_payload_len = Some(tcp_payload_len);
        if flags & (TCP_SYN | TCP_FIN | TCP_RST) != 0 || (flags == TCP_ACK && tcp_payload_len == 0)
        {
            return Some((summary, PacketClass::TcpControl));
        }
    }

    let payload_len = summary.tcp_payload_len.unwrap_or(summary.payload_len);
    let class = if payload_len <= small_payload_threshold {
        PacketClass::SmallInteractive
    } else {
        PacketClass::Bulk
    };
    Some((summary, class))
}

/// Reduces the TCP MSS on an unfragmented IPv4 SYN and updates its checksum.
///
/// Returns `true` when the MSS and checksum were updated.
pub fn clamp_tcp_mss(packet: &mut [u8], max_mss: u16) -> bool {
    let Some(ipv4) = Ipv4Header::parse(packet) else {
        return false;
    };
    if ipv4.proto != IP_PROTO_TCP || ipv4.fragmented {
        return false;
    }

    let tcp = &mut packet[ipv4.header_len..ipv4.total_len];
    let Some(header_len) = tcp_header_len(tcp) else {
        return false;
    };
    if tcp[13] & TCP_SYN == 0 {
        return false;
    }

    let Some(offset) = mss_offset(&tcp[..header_len]) else {
        return false;
    };
    let mss = read_u16(tcp, offset);
    if mss <= max_mss {
        return false;
    }

    let new_mss = max_mss.to_be_bytes();
    let checksum = read_u16(tcp, TCP_CHECKSUM_OFFSET);
    let checksum = if offset & 1 == 0 {
        replace_checksum_word(checksum, mss, max_mss)
    } else {
        // An odd MSS offset spans two aligned words inside the TCP header.
        let old_left = read_u16(tcp, offset - 1);
        let old_right = read_u16(tcp, offset + 1);
        let new_left = u16::from_be_bytes([tcp[offset - 1], new_mss[0]]);
        let new_right = u16::from_be_bytes([new_mss[1], tcp[offset + 2]]);
        let checksum = replace_checksum_word(checksum, old_left, new_left);
        replace_checksum_word(checksum, old_right, new_right)
    };
    tcp[offset..offset + 2].copy_from_slice(&new_mss);
    tcp[TCP_CHECKSUM_OFFSET..TCP_CHECKSUM_OFFSET + 2].copy_from_slice(&checksum.to_be_bytes());
    true
}

struct Ipv4Header {
    header_len: usize,
    total_len: usize,
    proto: u8,
    fragmented: bool,
}

impl Ipv4Header {
    fn parse(packet: &[u8]) -> Option<Self> {
        if packet.len() < IPV4_MIN_HEADER_LEN || packet[0] >> 4 != 4 {
            return None;
        }
        let header_len = usize::from(packet[0] & 0x0f) * 4;
        let total_len = usize::from(read_u16(packet, 2));
        if header_len < IPV4_MIN_HEADER_LEN || total_len < header_len || total_len > packet.len() {
            return None;
        }

        Some(Self {
            header_len,
            total_len,
            proto: packet[9],
            fragmented: read_u16(packet, 6) & IPV4_FRAGMENT_MASK != 0,
        })
    }
}

fn tcp_header_len(tcp: &[u8]) -> Option<usize> {
    let header_len = usize::from(*tcp.get(12)? >> 4) * 4;
    (TCP_MIN_HEADER_LEN..=tcp.len())
        .contains(&header_len)
        .then_some(header_len)
}

fn mss_offset(tcp_header: &[u8]) -> Option<usize> {
    let mut offset = TCP_MIN_HEADER_LEN;
    let mut mss = None;
    while let Some(&kind) = tcp_header.get(offset) {
        match kind {
            0 => break,       // End of option list.
            1 => offset += 1, // No operation.
            _ => {
                let len = usize::from(*tcp_header.get(offset + 1)?);
                if len < 2 || offset + len > tcp_header.len() {
                    return None;
                }
                if kind == 2 {
                    if len != 4 || mss.is_some() {
                        return None;
                    }
                    mss = Some(offset + 2);
                }
                offset += len;
            }
        }
    }
    mss
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn replace_checksum_word(checksum: u16, old_word: u16, new_word: u16) -> u16 {
    // RFC 1624, equation 3. Add the new word and the complement of the old word.
    let sum = u32::from(!checksum) + u32::from(!old_word) + u32::from(new_word);
    let sum = (sum & 0xffff) + (sum >> 16);
    !((sum + (sum >> 16)) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipv4_packet(proto: u8, ip_options: &[u8], payload: &[u8]) -> Vec<u8> {
        let ip_header_len = 20 + ip_options.len();
        let total_len = (ip_header_len + payload.len()) as u16;
        let mut packet = vec![0; 20];
        packet[0] = 0x40 | (ip_header_len / 4) as u8;
        packet[2..4].copy_from_slice(&total_len.to_be_bytes());
        packet[6] = 0x40; // Don't Fragment is valid for normal TCP packets.
        packet[8] = 64;
        packet[9] = proto;
        packet[12..20].copy_from_slice(&[10, 173, 0, 1, 10, 173, 0, 2]);
        packet.extend_from_slice(ip_options);
        packet.extend_from_slice(payload);
        let ip_checksum = internet_checksum(&packet[..ip_header_len]);
        packet[10..12].copy_from_slice(&ip_checksum.to_be_bytes());
        packet
    }

    fn tcp_packet(flags: u8, ip_options: &[u8], tcp_options: &[u8], data: &[u8]) -> Vec<u8> {
        let mut tcp = vec![0; 20];
        tcp[..4].copy_from_slice(&[0x12, 0x34, 0, 22]);
        tcp[12] = (((20 + tcp_options.len()) / 4) as u8) << 4;
        tcp[13] = flags;
        tcp[14..16].copy_from_slice(&8192_u16.to_be_bytes());
        tcp.extend_from_slice(tcp_options);
        tcp.extend_from_slice(data);

        let mut packet = ipv4_packet(6, ip_options, &tcp);
        let checksum = tcp_pseudo_header_checksum(&packet);
        let offset = 20 + ip_options.len() + 16;
        packet[offset..offset + 2].copy_from_slice(&checksum.to_be_bytes());
        packet
    }

    fn tcp_pseudo_header_checksum(packet: &[u8]) -> u16 {
        let header_len = usize::from(packet[0] & 15) * 4;
        let packet_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
        let segment = &packet[header_len..packet_len];
        let mut checksum_input = packet[12..20].to_vec();
        checksum_input.extend_from_slice(&[0, packet[9]]);
        checksum_input.extend_from_slice(&(segment.len() as u16).to_be_bytes());
        checksum_input.extend_from_slice(segment);
        internet_checksum(&checksum_input)
    }

    fn internet_checksum(bytes: &[u8]) -> u16 {
        let mut sum = 0_u32;
        for word in bytes.chunks(2) {
            sum += u32::from(word[0]) << 8;
            sum += u32::from(word.get(1).copied().unwrap_or(0));
        }
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }

    #[test]
    fn classifies_icmp_tcp_control_and_payload_sizes() {
        let icmp = ipv4_packet(1, &[], &[0; 8]);
        assert_eq!(classify_ipv4_packet(&icmp, 0).unwrap().1, PacketClass::Icmp);

        for flags in [TCP_SYN, TCP_FIN, TCP_RST, TCP_SYN | TCP_ACK] {
            let packet = tcp_packet(flags, &[], &[], &[1; 4]);
            assert_eq!(
                classify_ipv4_packet(&packet, 0).unwrap().1,
                PacketClass::TcpControl
            );
        }
        let pure_ack = tcp_packet(TCP_ACK, &[], &[], &[]);
        assert_eq!(
            classify_ipv4_packet(&pure_ack, 0).unwrap().1,
            PacketClass::TcpControl
        );
        let psh_ack = tcp_packet(0x08 | TCP_ACK, &[], &[], &[]);
        assert_eq!(
            classify_ipv4_packet(&psh_ack, 0).unwrap().1,
            PacketClass::SmallInteractive
        );

        let packet = tcp_packet(TCP_ACK, &[], &[], &[1; 4]);
        assert_eq!(
            classify_ipv4_packet(&packet, 4).unwrap().1,
            PacketClass::SmallInteractive
        );
        assert_eq!(
            classify_ipv4_packet(&packet, 3).unwrap().1,
            PacketClass::Bulk
        );
        let udp = ipv4_packet(17, &[], &[0; 12]);
        assert_eq!(
            classify_ipv4_packet(&udp, 12).unwrap().1,
            PacketClass::SmallInteractive
        );
        assert_eq!(classify_ipv4_packet(&udp, 11).unwrap().1, PacketClass::Bulk);
    }

    #[test]
    fn summarizes_ipv4_and_tcp_options_with_declared_lengths() {
        let mut packet = tcp_packet(TCP_ACK, &[1, 1, 0, 0], &[1, 1, 0, 0], &[0x17, 0x28]);
        packet.extend_from_slice(&[0xaa; 8]);
        let (summary, class) = classify_ipv4_packet(&packet, 2).unwrap();
        assert_eq!(
            summary,
            Ipv4Summary {
                src: Ipv4Addr::new(10, 173, 0, 1),
                dst: Ipv4Addr::new(10, 173, 0, 2),
                proto: 6,
                header_len: 24,
                payload_len: 26,
                tcp_flags: Some(TCP_ACK),
                tcp_payload_len: Some(2),
            }
        );
        assert_eq!(class, PacketClass::SmallInteractive);
    }

    #[test]
    fn rejects_malformed_headers_and_avoids_inspecting_tcp_fragments() {
        let packet = tcp_packet(TCP_SYN, &[], &[2, 4, 0x05, 0xb4], &[]);
        assert_eq!(classify_ipv4_packet(&packet[..packet.len() - 1], 512), None);
        for (index, byte) in [(0, 0x65), (0, 0x44), (3, 19), (32, 0x40), (32, 0x70)] {
            let mut malformed = packet.clone();
            malformed[index] = byte;
            assert_eq!(classify_ipv4_packet(&malformed, 512), None);
        }
        for fragment in [0x2000_u16, 0x0001] {
            let mut packet = packet.clone();
            packet[6..8].copy_from_slice(&fragment.to_be_bytes());
            let (summary, class) = classify_ipv4_packet(&packet, 512).unwrap();
            assert_eq!(class, PacketClass::Other);
            assert_eq!(summary.tcp_flags, None);
            assert_eq!(summary.tcp_payload_len, None);
            let before = packet.clone();
            assert!(!clamp_tcp_mss(&mut packet, 1160));
            assert_eq!(packet, before);
        }
    }

    #[test]
    fn clamps_aligned_and_unaligned_mss_with_valid_tcp_checksums() {
        let aligned = [2, 4, 0x05, 0xb4];
        let unaligned = [1, 2, 4, 0x05, 0xb4, 3, 3, 7];
        for (options, mss_index) in [(&aligned[..], 46), (&unaligned[..], 47)] {
            let mut packet = tcp_packet(TCP_SYN | TCP_ACK, &[1, 1, 0, 0], options, &[1, 2, 3]);
            assert_eq!(tcp_pseudo_header_checksum(&packet), 0);
            assert_eq!(read_u16(&packet, mss_index), 1460);
            let mut expected = packet.clone();
            expected[mss_index..mss_index + 2].copy_from_slice(&1160_u16.to_be_bytes());
            expected[40..42].fill(0);
            let checksum = tcp_pseudo_header_checksum(&expected);
            expected[40..42].copy_from_slice(&checksum.to_be_bytes());

            assert!(clamp_tcp_mss(&mut packet, 1160));
            assert_eq!(packet, expected);
            assert_eq!(tcp_pseudo_header_checksum(&packet), 0);
            assert!(!clamp_tcp_mss(&mut packet, 1160));
        }
    }

    #[test]
    fn leaves_inapplicable_packets_unchanged() {
        for (flags, options) in [
            (TCP_SYN, &[][..]),
            (TCP_SYN, &[2, 4, 0x04, 0x00]),
            (TCP_ACK, &[2, 4, 0x05, 0xb4]),
            (TCP_SYN, &[0, 2, 4, 0x05, 0xb4, 0, 0, 0]),
            (TCP_SYN, &[2, 4, 0x05, 0xb4, 3, 7, 0, 0]),
        ] {
            let mut packet = tcp_packet(flags, &[], options, &[]);
            let before = packet.clone();
            assert!(!clamp_tcp_mss(&mut packet, 1160));
            assert_eq!(packet, before);
            assert_eq!(tcp_pseudo_header_checksum(&packet), 0);
        }
    }
}
