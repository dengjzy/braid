//! ZeroTier type-0 identity. The work function is part of the wire format.
use anyhow::{ensure, Result};
use rand::{rngs::OsRng, RngCore};
use salsa20::{
    cipher::{KeyIvInit, StreamCipher},
    Salsa20,
};
use sha2::{Digest, Sha512};
use std::{io::Write, path::Path};
use zeroize::Zeroizing;

fn address(public: &[u8; 64], memory: &mut [[u8; 64]]) -> Option<[u8; 5]> {
    let mut digest: [u8; 64] = Sha512::digest(public).into();
    let mut stream = Salsa20::new_from_slices(&digest[..32], &digest[32..40]).unwrap();
    let mut last = [0; 64];
    for block in memory.iter_mut() {
        stream.apply_keystream(&mut last);
        *block = last;
    }
    for i in 0..memory.len() * 4 {
        let offset = i % 4 * 16;
        let pair = &memory[i / 4][offset..offset + 16];
        let a = (pair[7] as usize & 7) * 8;
        let b = (u64::from_be_bytes(pair[8..].try_into().unwrap()) as usize) % (memory.len() * 8);
        let j = b % 8 * 8;
        digest[a..a + 8].swap_with_slice(&mut memory[b / 8][j..j + 8]);
        stream.apply_keystream(&mut digest);
    }
    let id: [u8; 5] = digest[59..].try_into().unwrap();
    (digest[0] < 17 && id[0] != 255 && id != [0; 5]).then_some(id)
}
fn public(secret: &[u8; 64]) -> [u8; 64] {
    let mut out = [0; 64];
    let dh = x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(&secret[..32]).unwrap());
    out[..32].copy_from_slice(x25519_dalek::PublicKey::from(&dh).as_bytes());
    let signer = ed25519_dalek::SigningKey::from_bytes(secret[32..].try_into().unwrap());
    out[32..].copy_from_slice(signer.verifying_key().as_bytes());
    out
}
pub fn validate(text: &str) -> Result<[u8; 5]> {
    let mut fields = text.trim().split(':');
    let id = fields.next().unwrap_or_default();
    ensure!(fields.next() == Some("0"), "unsupported ZeroTier identity");
    let pk = fields.next().unwrap_or_default();
    let mut secret = Zeroizing::new([0u8; 64]);
    hex::decode_to_slice(fields.next().unwrap_or_default(), &mut secret[..])?;
    let key = public(&secret);
    ensure!(
        fields.next().is_none() && pk.eq_ignore_ascii_case(&hex::encode(key)),
        "ZeroTier key mismatch"
    );
    let addr = address(&key, &mut vec![[0; 64]; 32768])
        .ok_or_else(|| anyhow::anyhow!("invalid ZeroTier proof"))?;
    ensure!(
        id.eq_ignore_ascii_case(&hex::encode(addr)),
        "ZeroTier address mismatch"
    );
    Ok(addr)
}

pub fn prepare(dir: &Path) -> Result<[u8; 5]> {
    let path = dir.join("identity.secret");
    if path.try_exists()? {
        return validate(&Zeroizing::new(std::fs::read_to_string(path)?));
    }
    ensure!(
        !dir.join("identity.public").try_exists()?,
        "missing ZeroTier secret for existing public identity"
    );
    let mut memory = vec![[0; 64]; 32768];
    let mut secret = Zeroizing::new([0u8; 64]);
    loop {
        OsRng.try_fill_bytes(&mut secret[..])?;
        let key = public(&secret);
        if let Some(id) = address(&key, &mut memory) {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            let encoded = Zeroizing::new(hex::encode(&secret[..]));
            write!(
                tmp,
                "{}:0:{}:{}",
                hex::encode(id),
                hex::encode(key),
                encoded.as_str()
            )?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&path)?;
            return Ok(id);
        }
    }
}

#[test]
fn persists_and_rejects_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let id = prepare(dir.path()).unwrap();
    assert_eq!(prepare(dir.path()).unwrap(), id);
    let path = dir.path().join("identity.secret");
    std::fs::write(&path, b"broken").unwrap();
    assert!(prepare(dir.path()).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"broken");
}

#[test]
fn reference_planet_address() {
    let planet = include_bytes!("../../braid-zt/src/planet.bin");
    let root = &planet[178..249];
    let mut memory = vec![[0; 64]; 32768];
    let id = address(root[6..70].try_into().unwrap(), &mut memory).unwrap();
    assert_eq!(id, root[..5]);
}

#[test]
#[ignore = "requires the official zerotier-idtool for independent validation"]
fn reference_identity_interop() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path()).unwrap();
    let secret = dir.path().join("identity.secret");
    assert!(Command::new("zerotier-idtool")
        .arg("validate")
        .arg(&secret)
        .output()
        .unwrap()
        .status
        .success());
    let reference = dir.path().join("reference.secret");
    assert!(Command::new("zerotier-idtool")
        .arg("generate")
        .arg(&reference)
        .output()
        .unwrap()
        .status
        .success());
    validate(&Zeroizing::new(std::fs::read_to_string(reference).unwrap())).unwrap();
}
