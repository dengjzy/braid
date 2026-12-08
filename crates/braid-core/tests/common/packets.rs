use std::net::Ipv4Addr;

pub const LAPTOP: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 20);
pub const NAS: Ipv4Addr = Ipv4Addr::new(10, 173, 0, 10);
pub const MTU: u16 = 1200;

pub fn packet_id(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[4], packet[5]])
}

fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, id: u16, protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![0; 20];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
    packet[4..6].copy_from_slice(&id.to_be_bytes());
    packet[6] = 0x40;
    packet[8] = 64;
    packet[9] = protocol;
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());
    let sum = checksum(&packet);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

pub fn icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, kind: u8) -> Vec<u8> {
    let mut echo = [
        kind, 0, 0, 0, 0xab, 0xcd, 0, 0, b'b', b'r', b'a', b'i', b'd',
    ];
    echo[6..8].copy_from_slice(&id.to_be_bytes());
    let sum = checksum(&echo);
    echo[2..4].copy_from_slice(&sum.to_be_bytes());
    ipv4(src, dst, id, 1, &echo)
}

pub fn tcp(id: u16, flags: u8, options: &[u8], data: &[u8]) -> Vec<u8> {
    let mut segment = vec![0; 20];
    segment[..4].copy_from_slice(&[0x12, 0x34, 0, 22]);
    segment[4..8].copy_from_slice(&u32::from(id).to_be_bytes());
    segment[12] = (((20 + options.len()) / 4) as u8) << 4;
    segment[13] = flags;
    segment[14..16].copy_from_slice(&4096_u16.to_be_bytes());
    segment.extend_from_slice(options);
    segment.extend_from_slice(data);
    let mut packet = ipv4(LAPTOP, NAS, id, 6, &segment);
    let sum = tcp_checksum(&packet);
    packet[36..38].copy_from_slice(&sum.to_be_bytes());
    packet
}

pub fn tcp_checksum(packet: &[u8]) -> u16 {
    let mut input = packet[12..20].to_vec();
    input.extend_from_slice(&[0, 6]);
    input.extend_from_slice(&((packet.len() - 20) as u16).to_be_bytes());
    input.extend_from_slice(&packet[20..]);
    checksum(&input)
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = bytes
        .chunks(2)
        .map(|word| {
            u32::from(u16::from_be_bytes([
                word[0],
                word.get(1).copied().unwrap_or(0),
            ]))
        })
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
