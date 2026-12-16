//! ZeroTier v1 Salsa20/12 packet codec. Routing, replay and network authorization
//! are the caller's responsibility. No controller policy is inferred from a MAC.
use poly1305::{universal_hash::KeyInit, Poly1305};
use rand::RngCore;
use salsa20::{
    cipher::{KeyIvInit, StreamCipher, StreamCipherSeek},
    Salsa12,
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

fn stream(data: &[u8], key: &[u8; 32]) -> (Salsa12, Poly1305) {
    let mut derived = Zeroizing::new(*key);
    for (d, b) in derived.iter_mut().zip(&data[..18]) {
        *d ^= b
    }
    derived[18] ^= data[18] & 0xf8;
    let len = (data.len() as u16).to_le_bytes();
    derived[19] ^= len[0];
    derived[20] ^= len[1];
    let mut cipher = Salsa12::new((&*derived).into(), data[..8].into());
    let mut mac = Zeroizing::new([0; 32]);
    cipher.apply_keystream(&mut *mac);
    cipher.seek(64u64);
    (cipher, Poly1305::new((&*mac).into()))
}
pub fn armor(packet: &mut [u8], key: &[u8; 32], encrypted: bool) {
    packet[18] = (packet[18] & 0x47) | if encrypted { 0x88 } else { 0 };
    let (mut cipher, mac) = stream(packet, key);
    if encrypted {
        cipher.apply_keystream(&mut packet[27..]);
    }
    let tag = mac.compute_unpadded(&packet[27..]);
    packet[19..27].copy_from_slice(&tag[..8]);
}
pub fn open(packet: &mut [u8], key: &[u8; 32]) -> bool {
    if !(28..=65535).contains(&packet.len()) || !matches!(packet[18] & 0xb8, 0 | 8 | 0x88) {
        return false;
    }
    let (mut cipher, mac) = stream(packet, key);
    let tag = mac.compute_unpadded(&packet[27..]);
    if !bool::from(tag[..8].ct_eq(&packet[19..27])) {
        return false;
    }
    if packet[18] & 8 != 0 {
        cipher.apply_keystream(&mut packet[27..]);
    }
    true
}
pub fn frame(
    from: [u8; 5],
    to: [u8; 5],
    network: u64,
    ipv4: &[u8],
    key: &[u8; 32],
) -> Option<Vec<u8>> {
    if !(20..=65535 - 38).contains(&ipv4.len()) || ipv4[0] >> 4 != 4 {
        return None;
    }
    let mut packet = vec![0; 38];
    rand::rngs::OsRng.fill_bytes(&mut packet[..8]);
    packet[8..13].copy_from_slice(&to);
    packet[13..18].copy_from_slice(&from);
    packet[27] = 6;
    packet[28..36].copy_from_slice(&network.to_be_bytes());
    packet[36..38].copy_from_slice(&0x0800u16.to_be_bytes());
    packet.extend_from_slice(ipv4);
    armor(&mut packet, key, true);
    Some(packet)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reference_packet_armor() {
        let key = std::array::from_fn(|i| i as u8);
        for (crypt,expected) in [(false,"0102030405060708090a0b0c0d0e0f1011120001a4311d6904d3951c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455"),(true,"0102030405060708090a0b0c0d0e0f101112887d35bc6d18ba7356959270eb23eee2cf851ab172854dea0d5e06de7c51a0cb05f8ecfb0a6345ffef812ab4360d9813cb547af1b09810796e6f7f678c983cc53284d0")]{
 let mut packet:Vec<u8>=(1..=85).collect();
 packet[18]=0;
 let plain=packet.clone();
 armor(&mut packet,&key,crypt);
 assert_eq!(hex::encode(&packet),expected);
 for pos in [0,8,13,19,27,84]{let mut bad=packet.clone();bad[pos]^=1;assert!(!open(&mut bad,&key));}
 packet[18]|=2;
 assert!(open(&mut packet,&key));
 assert_eq!(packet[27..],plain[27..]);
 }
    }
    #[test]
    fn roundtrip_frame() {
        let mut ip = [0; 20];
        ip[0] = 0x45;
        let mut p = frame([1; 5], [2; 5], 7, &ip, &[3; 32]).unwrap();
        assert!(!open(&mut p, &[4; 32]));
        assert!(open(&mut p, &[3; 32]));
        assert_eq!(p[27], 6);
        assert_eq!(p[28..36], 7u64.to_be_bytes());
        assert_eq!(p[38..], ip);
    }
}
