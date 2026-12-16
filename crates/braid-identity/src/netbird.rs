//! NetBird control messages use a 24-byte nonce followed by NaCl box bytes.
use anyhow::{anyhow, ensure, Result};
use crypto_box::{
    aead::{Aead, AeadCore, OsRng},
    PublicKey, SalsaBox, SecretKey,
};
use x25519_dalek::StaticSecret;

fn channel(peer: [u8; 32], local: [u8; 32]) -> Result<SalsaBox> {
    let dh = StaticSecret::from(local).diffie_hellman(&peer.into());
    ensure!(dh.was_contributory(), "invalid NetBird peer key");
    Ok(SalsaBox::new(
        &PublicKey::from(peer),
        &SecretKey::from(local),
    ))
}
pub fn seal(msg: &[u8], peer: [u8; 32], local: [u8; 32]) -> Result<Vec<u8>> {
    let cipher = channel(peer, local)?;
    let nonce = SalsaBox::generate_nonce(&mut OsRng);
    let body = cipher
        .encrypt(&nonce, msg)
        .map_err(|_| anyhow!("encryption failed"))?;
    let mut packet = Vec::with_capacity(24 + body.len());
    packet.extend_from_slice(&nonce);
    packet.extend_from_slice(&body);
    Ok(packet)
}
pub fn open(packet: &[u8], peer: [u8; 32], local: [u8; 32]) -> Result<Vec<u8>> {
    ensure!(packet.len() >= 40, "short NetBird message");
    channel(peer, local)?
        .decrypt((&packet[..24]).into(), &packet[24..])
        .map_err(|_| anyhow!("invalid NetBird message"))
}

#[test]
fn authenticated_round_trip() {
    let a = [1; 32];
    let b = [2; 32];
    let pa = SecretKey::from(a).public_key().to_bytes();
    let pb = SecretKey::from(b).public_key().to_bytes();
    assert!(seal(b"", [0; 32], a).is_err());
    for data in [&b""[..], b"test"] {
        let mut packet = seal(data, pb, a).unwrap();
        assert_eq!(open(&packet, pa, b).unwrap(), data);
        assert!(open(&packet[..39], pa, b).is_err());
        packet[24] ^= 1;
        assert!(open(&packet, pa, b).is_err());
    }
}
