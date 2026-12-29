//! Long-term Ed25519 identities and their on-disk representation.

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use thiserror::Error;

const KEY_PREFIX: &str = "ed25519:";

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("Ed25519 key must start with {KEY_PREFIX}")]
    InvalidPrefix,
    #[error("Ed25519 key must contain 32 base64-encoded bytes")]
    InvalidEncoding,
    #[error("invalid Ed25519 public key")]
    InvalidPublicKey,
}

#[derive(Clone)]
pub struct Identity(SigningKey);

impl Identity {
    pub fn generate() -> Self {
        Self(SigningKey::generate(&mut OsRng))
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&seed))
    }

    pub fn public_key(&self) -> VerifyingKey {
        self.0.verifying_key()
    }

    pub fn public_key_string(&self) -> String {
        format_public_key(&self.public_key())
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let read = || -> Result<Self> {
            let contents = fs::read_to_string(path)?;
            Ok(Self::from_seed(decode_key(contents.trim())?))
        };
        read().with_context(|| format!("read private key {}", path.display()))
    }

    /// Create a new file, preserving any existing identity at the destination.
    pub fn write(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let write = || -> Result<()> {
            let directory = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            writeln!(file, "{KEY_PREFIX}{}", STANDARD.encode(self.0.as_bytes()))?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)?;
            Ok(())
        };
        write().with_context(|| format!("write private key {}", path.display()))
    }

    pub(crate) fn sign(&self, transcript: &[u8]) -> Signature {
        self.0.sign(transcript)
    }
}

pub fn format_public_key(key: &VerifyingKey) -> String {
    format!("{KEY_PREFIX}{}", STANDARD.encode(key.as_bytes()))
}

pub fn parse_public_key(value: &str) -> Result<VerifyingKey, IdentityError> {
    let key = VerifyingKey::from_bytes(&decode_key(value)?)
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    if key.is_weak() {
        return Err(IdentityError::InvalidPublicKey);
    }
    Ok(key)
}

fn decode_key(value: &str) -> Result<[u8; 32], IdentityError> {
    let encoded = value
        .strip_prefix(KEY_PREFIX)
        .ok_or(IdentityError::InvalidPrefix)?;
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .map_err(|_| IdentityError::InvalidEncoding)?;
    bytes.try_into().map_err(|_| IdentityError::InvalidEncoding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_file_and_public_key_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        let identity = Identity::generate();
        identity.write(&path).unwrap();
        assert!(Identity::generate().write(&path).is_err());
        let loaded = Identity::load(&path).unwrap();
        assert_eq!(loaded.public_key(), identity.public_key());
        assert_eq!(
            parse_public_key(&loaded.public_key_string()).unwrap(),
            identity.public_key()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
