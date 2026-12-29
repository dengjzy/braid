//! Signed, independently versioned releases of the core and channel binaries.

mod feed;
mod install;
pub(crate) use feed::{feed_url, fetch_index, fetch_indexed_artifact, index_cache, save_index};
pub use feed::{ReleaseChannel, ReleasePolicy, SignedIndex};
mod store;
pub(crate) use store::open_no_follow;

pub(crate) use install::stage_profile_upgrade;
pub use install::{
    check_pending_core_upgrade, check_pending_core_upgrade_for_executable,
    check_pending_for_profile, confirm_core_upgrade_if_matches, confirm_pending_core_upgrade,
    install_recovery_launcher, last_upgrade, prepare_service_boot, rollback_failed_boot,
    rollback_local, service_boot_pending, stage_and_swap_core, BinarySwap, PendingCoreUpgrade,
    RollbackOutcome, UpgradeBaseline, UpgradeResult, UpgradeSummary,
};
pub use store::{component_binary, InstalledLedger, InstalledRecord, LocalRelease, ReleaseStore};

use crate::config::DriverKind;
use crate::identity::{parse_public_key, Identity};
use crate::sync::{ControlMessage, ReleaseOffer};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr, sync::OnceLock};

pub const CORE_PROTO_ABI: u16 = 1;
pub const SIDECAR_PROTO_ABI: u16 = 1;
pub const MAX_RELEASE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_RELEASE_NOTES_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentKind {
    Core,
    Tailscale,
    Netbird,
    Easytier,
    Zerotier,
    Vnt,
}

impl ComponentKind {
    pub const fn all() -> [Self; 6] {
        [
            Self::Core,
            Self::Tailscale,
            Self::Netbird,
            Self::Easytier,
            Self::Zerotier,
            Self::Vnt,
        ]
    }

    /// The wire format still recognizes every component from older nodes.
    /// Only components with their own executable may be installed locally.
    pub const fn independently_updatable(self) -> bool {
        matches!(self, Self::Core)
    }

    pub fn installable() -> impl Iterator<Item = Self> {
        Self::all()
            .into_iter()
            .filter(|kind| kind.independently_updatable())
    }

    pub fn require_independent_update(self) -> Result<()> {
        ensure!(
            self.independently_updatable(),
            "{self} is built into Braid. Update core and restart Braid to update all channels."
        );
        Ok(())
    }

    pub const fn driver(self) -> Option<DriverKind> {
        Some(match self {
            Self::Core => return None,
            Self::Tailscale => DriverKind::Tailscale,
            Self::Netbird => DriverKind::Netbird,
            Self::Easytier => DriverKind::Easytier,
            Self::Zerotier => DriverKind::Zerotier,
            Self::Vnt => DriverKind::Vnt,
        })
    }

    pub const fn binary_name(self) -> &'static str {
        match self.driver() {
            Some(driver) => driver.binary_name(),
            None => DriverKind::Direct.binary_name(),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self.driver() {
            Some(driver) => driver.as_str(),
            None => "core",
        }
    }

    pub const fn supported_proto_abi(self) -> u16 {
        match self {
            Self::Core => CORE_PROTO_ABI,
            _ => SIDECAR_PROTO_ABI,
        }
    }
}

impl fmt::Display for ComponentKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ComponentKind {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        Self::all()
            .into_iter()
            .find(|k| k.as_str() == value)
            .with_context(|| format!("unknown release component {value:?}"))
    }
}

pub fn current_target() -> &'static str {
    use std::env::consts::{ARCH, OS};
    match (OS, ARCH) {
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => {
            static TARGET: OnceLock<String> = OnceLock::new();
            TARGET.get_or_init(|| format!("{OS}-{ARCH}"))
        }
    }
}

pub fn core_build_version() -> (String, u64, u16) {
    (
        env!("CARGO_PKG_VERSION").into(),
        option_env!("BRAID_BUILD_RANK")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1),
        CORE_PROTO_ABI,
    )
}

pub fn parse_semver(value: &str) -> Result<(u64, u64, u64)> {
    let mut parts = value.split('.');
    let mut next = || -> Result<u64> {
        let part = parts.next().context("expected MAJOR.MINOR.PATCH")?;
        ensure!(
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0')),
            "invalid semver component"
        );
        Ok(part.parse()?)
    };
    let version = (next()?, next()?, next()?);
    ensure!(parts.next().is_none(), "expected MAJOR.MINOR.PATCH");
    Ok(version)
}

pub fn is_higher_version(
    semver: &str,
    rank: u64,
    current_semver: &str,
    current_rank: u64,
) -> Result<bool> {
    Ok((parse_semver(semver)?, rank) > (parse_semver(current_semver)?, current_rank))
}

pub fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug)]
pub struct ReleaseSpec {
    pub component: ComponentKind,
    pub target: String,
    pub semver: String,
    pub rank: u64,
    pub proto_abi: u16,
    pub notes: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseManifest {
    pub component: ComponentKind,
    pub target: String,
    pub semver: String,
    pub rank: u64,
    pub proto_abi: u16,
    pub sha256: String,
    pub size: u64,
    pub signer_pubkey: String,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<ReleasePolicy>,
    pub signature: String,
}

impl SignedReleaseManifest {
    pub fn sign(
        identity: &Identity,
        spec: &ReleaseSpec,
        sha256: String,
        size: u64,
        created_ms: u64,
    ) -> Result<Self> {
        Self::sign_with_policy(identity, spec, sha256, size, created_ms, None)
    }

    pub fn sign_with_policy(
        identity: &Identity,
        spec: &ReleaseSpec,
        sha256: String,
        size: u64,
        created_ms: u64,
        policy: Option<ReleasePolicy>,
    ) -> Result<Self> {
        let mut manifest = Self {
            component: spec.component,
            target: spec.target.clone(),
            semver: spec.semver.clone(),
            rank: spec.rank,
            proto_abi: spec.proto_abi,
            sha256,
            size,
            signer_pubkey: identity.public_key_string(),
            created_ms,
            notes: spec.notes.clone(),
            policy,
            signature: String::new(),
        };
        manifest.signature = STANDARD.encode(identity.sign(&manifest.transcript()?).to_bytes());
        manifest.ensure_offer_fits()?;
        Ok(manifest)
    }

    pub fn verify(&self, trusted_signers: &[VerifyingKey]) -> Result<()> {
        let key = parse_public_key(&self.signer_pubkey)?;
        ensure!(trusted_signers.contains(&key), "untrusted release signer");
        self.verify_with_key(&key)
    }

    pub fn verify_signature_only(&self) -> Result<VerifyingKey> {
        let key = parse_public_key(&self.signer_pubkey)?;
        self.verify_with_key(&key)?;
        Ok(key)
    }

    fn verify_with_key(&self, key: &VerifyingKey) -> Result<()> {
        let signature = Signature::from_slice(&STANDARD.decode(&self.signature)?)?;
        key.verify_strict(&self.transcript()?, &signature)
            .context("invalid release signature")?;
        self.ensure_offer_fits()
    }

    fn ensure_offer_fits(&self) -> Result<()> {
        ControlMessage::ReleaseAnnounce(ReleaseOffer {
            manifest: self.clone(),
            serve_port: u16::MAX,
        })
        .encode()?;
        Ok(())
    }

    fn transcript(&self) -> Result<Vec<u8>> {
        // Targets are normalized OS-architecture pairs; neither component may contain a path.
        let valid_part = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        };
        ensure!(
            self.target.len() <= 64
                && self
                    .target
                    .split_once('-')
                    .is_some_and(|(os, arch)| valid_part(os) && valid_part(arch)),
            "invalid release target"
        );
        parse_semver(&self.semver)?;
        ensure!(self.proto_abi > 0, "invalid release protocol ABI");
        ensure!(
            valid_sha256(&self.sha256),
            "expected a lowercase SHA-256 digest"
        );
        ensure!(
            (1..=MAX_RELEASE_BYTES).contains(&self.size),
            "invalid release size"
        );
        if let Some(notes) = &self.notes {
            ensure!(
                notes.chars().count() <= MAX_RELEASE_NOTES_CHARS,
                "release notes too long"
            );
        }
        fn string(bytes: &mut Vec<u8>, value: &str) {
            bytes.extend_from_slice(&(value.len() as u32).to_be_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        let mut bytes = match &self.policy {
            Some(policy) => {
                policy.validate(self)?;
                Vec::from(b"braid-release-v2\0".as_slice())
            }
            None => Vec::from(b"braid-release-v1\0".as_slice()),
        };
        string(&mut bytes, self.component.as_str());
        string(&mut bytes, &self.target);
        string(&mut bytes, &self.semver);
        bytes.extend_from_slice(&self.rank.to_be_bytes());
        bytes.extend_from_slice(&self.proto_abi.to_be_bytes());
        string(&mut bytes, &self.sha256);
        bytes.extend_from_slice(&self.size.to_be_bytes());
        string(&mut bytes, &self.signer_pubkey);
        bytes.extend_from_slice(&self.created_ms.to_be_bytes());
        bytes.push(u8::from(self.notes.is_some()));
        if let Some(notes) = &self.notes {
            string(&mut bytes, notes);
        }
        if let Some(policy) = &self.policy {
            string(&mut bytes, &serde_json::to_string(policy)?);
        }
        Ok(bytes)
    }

    fn check_installable(&self, trusted: &[VerifyingKey]) -> Result<()> {
        self.verify(trusted)?;
        self.component.require_independent_update()?;
        if let Some(policy) = &self.policy {
            ensure!(
                policy.expires_ms > crate::crypto::unix_time_ms(),
                "release expired"
            );
        }
        if self.target != current_target() {
            bail!(
                "release target {} differs from {}",
                self.target,
                current_target()
            );
        }
        ensure!(
            self.proto_abi <= self.component.supported_proto_abi(),
            "incompatible release protocol ABI"
        );
        Ok(())
    }
}
