//! Decentralized, end-to-end encrypted gossip for node metadata (notes & tags)
//! and mesh peer membership over `FrameType::Control`.

use crate::config::{valid_node_name, DriverKind};
use crate::identity::{format_public_key, parse_public_key, Identity};
use crate::update::SignedReleaseManifest;
use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};

/// Keep control messages comfortably below the default 1200-byte overlay MTU.
pub const MAX_CONTROL_PAYLOAD_LEN: usize = 1024;
pub const MAX_NOTE_CHARS: usize = 120;
pub const MAX_TAGS: usize = 12;
pub const MAX_TAG_CHARS: usize = 24;
pub const MAX_SYNCED_PEERS: usize = 128;

const META_DOMAIN: &[u8] = b"braid-meta-v1\0";
const PEER_DOMAIN: &[u8] = b"braid-peer-v1\0";
const EXIT_DOMAIN: &[u8] = b"braid-exit-v1\0";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    MembershipHave {
        network_id: String,
        revision: u64,
        signature: String,
        request_ack: bool,
    },
    MembershipPart { network_id: String, revision: u64, index: usize, total: usize, data: String },
    MembershipProposal { network_id: String, revision: u64, change: crate::membership::Change },
    MetaUpdate(SignedMeta),
    PeerAnnounce(SignedPeer),
    ExitCap(SignedExitCap),
    ReleaseAnnounce(ReleaseOffer),
    SyncReq,
    Candidate {
        addr: SocketAddr,
        reply: bool,
    },
    ChannelAddresses {
        paths: BTreeMap<DriverKind, SocketAddr>,
    },
}

/// The authenticated sending peer offers its own overlay port for this signed binary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseOffer {
    pub manifest: SignedReleaseManifest,
    pub serve_port: u16,
}

/// A node's self-signed exit capability can be relayed without trusting the relay.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedExitCap {
    pub node_pubkey: String,
    pub advertise: bool,
    pub exit_proxy_port: u16,
    pub updated_ms: u64,
    pub signature: String,
}

impl SignedExitCap {
    pub fn sign(
        identity: &Identity,
        advertise: bool,
        exit_proxy_port: u16,
        updated_ms: u64,
    ) -> Result<Self> {
        let mut record = Self {
            node_pubkey: identity.public_key_string(),
            advertise,
            exit_proxy_port,
            updated_ms,
            signature: String::new(),
        };
        let sig = identity.sign(&record.transcript()?);
        record.signature = STANDARD.encode(sig.to_bytes());
        Ok(record)
    }

    /// Authenticate the capability and return the node key to look up in mesh membership.
    pub fn verify(&self) -> Result<VerifyingKey> {
        let key = parse_public_key(&self.node_pubkey).context("invalid exit node public key")?;
        key.verify_strict(&self.transcript()?, &decode_signature(&self.signature)?)
            .context("invalid exit capability signature")?;
        Ok(key)
    }

    fn transcript(&self) -> Result<Vec<u8>> {
        ensure!(
            self.updated_ms > 0,
            "exit capability timestamp must be positive"
        );
        ensure!(self.exit_proxy_port != 0, "exit proxy port must be nonzero");
        let mut bytes = Vec::from(EXIT_DOMAIN);
        push_str(&mut bytes, &self.node_pubkey);
        bytes.push(u8::from(self.advertise));
        bytes.extend_from_slice(&self.exit_proxy_port.to_be_bytes());
        bytes.extend_from_slice(&self.updated_ms.to_be_bytes());
        Ok(bytes)
    }
}

impl ControlMessage {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).context("encode control message")?;
        ensure!(
            bytes.len() <= MAX_CONTROL_PAYLOAD_LEN,
            "control message exceeds {MAX_CONTROL_PAYLOAD_LEN} bytes ({} bytes)",
            bytes.len()
        );
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_CONTROL_PAYLOAD_LEN,
            "control message has invalid length {}",
            bytes.len()
        );
        serde_json::from_slice(bytes).context("decode control message")
    }
}

/// Signed node metadata (note + tags) using LWW `(updated_ms, signer_pubkey)` ordering.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedMeta {
    pub target_pubkey: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_ms: u64,
    pub signer_pubkey: String,
    pub signature: String,
}

impl SignedMeta {
    pub fn sign(
        identity: &Identity,
        target_pubkey: VerifyingKey,
        note: Option<&str>,
        tags: &[String],
        updated_ms: u64,
    ) -> Result<Self> {
        let (clean_note, clean_tags) = normalize_meta(note, tags)?;
        let target_str = format_public_key(&target_pubkey);
        let signer_str = identity.public_key_string();
        let note_str = clean_note.unwrap_or_default();
        let transcript =
            meta_transcript(&target_str, updated_ms, &note_str, &clean_tags, &signer_str);
        let sig = identity.sign(&transcript);
        Ok(Self {
            target_pubkey: target_str,
            note: note_str,
            tags: clean_tags,
            updated_ms,
            signer_pubkey: signer_str,
            signature: STANDARD.encode(sig.to_bytes()),
        })
    }

    /// Verify Ed25519 signature and payload invariants, returning `(target_key, signer_key)`.
    pub fn verify(&self) -> Result<(VerifyingKey, VerifyingKey)> {
        ensure!(self.updated_ms > 0, "metadata timestamp must be positive");
        let target_key = parse_public_key(&self.target_pubkey).context("invalid target_pubkey")?;
        let signer_key = parse_public_key(&self.signer_pubkey).context("invalid signer_pubkey")?;
        validate_meta_fields(
            (!self.note.is_empty()).then_some(self.note.as_str()),
            &self.tags,
        )?;
        let sig = decode_signature(&self.signature)?;
        let transcript = meta_transcript(
            &self.target_pubkey,
            self.updated_ms,
            &self.note,
            &self.tags,
            &self.signer_pubkey,
        );
        signer_key
            .verify(&transcript, &sig)
            .context("invalid metadata signature")?;
        Ok((target_key, signer_key))
    }

    pub fn note_option(&self) -> Option<String> {
        (!self.note.trim().is_empty()).then(|| self.note.trim().to_owned())
    }
}

/// Signed peer membership announcement for server-less mesh discovery.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedPeer {
    pub name: String,
    pub ip: Ipv4Addr,
    pub public_key: String,
    #[serde(default)]
    pub static_direct: Vec<SocketAddr>,
    #[serde(default)]
    pub underlay: BTreeMap<DriverKind, Vec<SocketAddr>>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_ms: u64,
    pub signer_pubkey: String,
    pub signature: String,
}

impl SignedPeer {
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        identity: &Identity,
        name: String,
        ip: Ipv4Addr,
        peer_pubkey: VerifyingKey,
        mut static_direct: Vec<SocketAddr>,
        mut underlay: BTreeMap<DriverKind, Vec<SocketAddr>>,
        note: Option<&str>,
        tags: &[String],
        updated_ms: u64,
    ) -> Result<Self> {
        ensure!(valid_node_name(&name), "invalid node name {name:?}");
        let (clean_note, clean_tags) = normalize_meta(note, tags)?;
        let note_str = clean_note.unwrap_or_default();
        let pub_str = format_public_key(&peer_pubkey);
        let signer_str = identity.public_key_string();

        // Deduplicate endpoints and bound total count so the signed packet stays <= 1024 bytes.
        dedup_addrs(&mut static_direct);
        for addrs in underlay.values_mut() {
            dedup_addrs(addrs);
        }
        underlay.retain(|_, addrs| !addrs.is_empty());

        loop {
            let transcript = peer_transcript(
                &name,
                ip,
                &pub_str,
                updated_ms,
                &note_str,
                &clean_tags,
                &static_direct,
                &underlay,
                &signer_str,
            );
            let sig = identity.sign(&transcript);
            let record = Self {
                name: name.clone(),
                ip,
                public_key: pub_str.clone(),
                static_direct: static_direct.clone(),
                underlay: underlay.clone(),
                note: note_str.clone(),
                tags: clean_tags.clone(),
                updated_ms,
                signer_pubkey: signer_str.clone(),
                signature: STANDARD.encode(sig.to_bytes()),
            };
            if ControlMessage::PeerAnnounce(record.clone())
                .encode()
                .is_ok()
            {
                return Ok(record);
            }
            // Trim excess endpoints to guarantee single-UDP-frame delivery.
            if let Some((_, list)) = underlay.iter_mut().max_by_key(|(_, l)| l.len()) {
                if list.len() > 1 {
                    list.pop();
                    continue;
                }
            }
            if static_direct.len() > 1 {
                static_direct.pop();
                continue;
            }
            if !underlay.is_empty() {
                if let Some(last_key) = underlay.keys().next_back().copied() {
                    underlay.remove(&last_key);
                    continue;
                }
            }
            if !static_direct.is_empty() {
                static_direct.pop();
                continue;
            }
            bail!(
                "peer announcement exceeds {MAX_CONTROL_PAYLOAD_LEN} bytes even without endpoints"
            );
        }
    }

    /// Verify Ed25519 signature and payload invariants, returning `(peer_key, signer_key)`.
    pub fn verify(&self) -> Result<(VerifyingKey, VerifyingKey)> {
        ensure!(
            valid_node_name(&self.name),
            "invalid node name {:?}",
            self.name
        );
        let peer_key = parse_public_key(&self.public_key).context("invalid peer public_key")?;
        let signer_key = parse_public_key(&self.signer_pubkey).context("invalid signer_pubkey")?;
        validate_meta_fields(
            (!self.note.is_empty()).then_some(self.note.as_str()),
            &self.tags,
        )?;
        let sig = decode_signature(&self.signature)?;
        let transcript = peer_transcript(
            &self.name,
            self.ip,
            &self.public_key,
            self.updated_ms,
            &self.note,
            &self.tags,
            &self.static_direct,
            &self.underlay,
            &self.signer_pubkey,
        );
        signer_key
            .verify(&transcript, &sig)
            .context("invalid peer announcement signature")?;
        Ok((peer_key, signer_key))
    }

    pub fn note_option(&self) -> Option<String> {
        (!self.note.trim().is_empty()).then(|| self.note.trim().to_owned())
    }
}

/// Normalize and strictly validate user-supplied node metadata.
pub fn normalize_meta(
    note: Option<&str>,
    tags: &[String],
) -> Result<(Option<String>, Vec<String>)> {
    let clean_note = note
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if let Some(ref text) = clean_note {
        ensure!(
            text.chars().count() <= MAX_NOTE_CHARS,
            "note must be at most {MAX_NOTE_CHARS} characters"
        );
    }
    let mut seen = HashSet::new();
    let mut clean_tags = Vec::new();
    for raw in tags {
        let trimmed = raw.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        ensure!(
            trimmed.chars().count() <= MAX_TAG_CHARS,
            "tag {trimmed:?} exceeds {MAX_TAG_CHARS} characters"
        );
        if seen.insert(trimmed.to_owned()) {
            clean_tags.push(trimmed.to_owned());
        }
    }
    ensure!(
        clean_tags.len() <= MAX_TAGS,
        "at most {MAX_TAGS} tags are allowed per node"
    );
    Ok((clean_note, clean_tags))
}

pub fn validate_meta_fields(note: Option<&str>, tags: &[String]) -> Result<()> {
    if let Some(text) = note {
        ensure!(
            text.chars().count() <= MAX_NOTE_CHARS,
            "note must be at most {MAX_NOTE_CHARS} characters"
        );
    }
    ensure!(
        tags.len() <= MAX_TAGS,
        "at most {MAX_TAGS} tags are allowed per node"
    );
    for tag in tags {
        let trimmed = tag.trim();
        ensure!(!trimmed.is_empty(), "tags must not be empty");
        ensure!(
            trimmed.chars().count() <= MAX_TAG_CHARS,
            "tag {trimmed:?} exceeds {MAX_TAG_CHARS} characters"
        );
    }
    Ok(())
}

/// LWW comparison: strictly newer timestamp wins; equal timestamps break ties by signer pubkey bytes.
pub fn is_meta_newer(
    incoming_ms: u64,
    incoming_signer: &[u8; 32],
    current_ms: u64,
    current_signer: Option<&[u8; 32]>,
) -> bool {
    if incoming_ms != current_ms {
        return incoming_ms > current_ms;
    }
    match current_signer {
        Some(existing) => incoming_signer > existing,
        None => incoming_ms > 0,
    }
}

fn dedup_addrs(addrs: &mut Vec<SocketAddr>) {
    let mut seen = HashSet::new();
    addrs.retain(|addr| seen.insert(*addr));
}

fn decode_signature(encoded: &str) -> Result<Signature> {
    let raw = STANDARD
        .decode(encoded)
        .context("invalid base64 signature")?;
    let bytes: [u8; 64] = raw
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature must be 64 bytes"))?;
    Ok(Signature::from_bytes(&bytes))
}

fn push_str(buf: &mut Vec<u8>, value: &str) {
    buf.extend_from_slice(&(value.len() as u32).to_be_bytes());
    buf.extend_from_slice(value.as_bytes());
}

fn meta_transcript(
    target_pubkey: &str,
    updated_ms: u64,
    note: &str,
    tags: &[String],
    signer_pubkey: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(192);
    buf.extend_from_slice(META_DOMAIN);
    push_str(&mut buf, target_pubkey);
    buf.extend_from_slice(&updated_ms.to_be_bytes());
    push_str(&mut buf, note);
    buf.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for tag in tags {
        push_str(&mut buf, tag);
    }
    push_str(&mut buf, signer_pubkey);
    buf
}

#[allow(clippy::too_many_arguments)]
fn peer_transcript(
    name: &str,
    ip: Ipv4Addr,
    public_key: &str,
    updated_ms: u64,
    note: &str,
    tags: &[String],
    static_direct: &[SocketAddr],
    underlay: &BTreeMap<DriverKind, Vec<SocketAddr>>,
    signer_pubkey: &str,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(320);
    buf.extend_from_slice(PEER_DOMAIN);
    push_str(&mut buf, name);
    buf.extend_from_slice(&ip.octets());
    push_str(&mut buf, public_key);
    buf.extend_from_slice(&updated_ms.to_be_bytes());
    push_str(&mut buf, note);
    buf.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for tag in tags {
        push_str(&mut buf, tag);
    }
    buf.extend_from_slice(&(static_direct.len() as u32).to_be_bytes());
    for addr in static_direct {
        push_str(&mut buf, &addr.to_string());
    }
    buf.extend_from_slice(&(underlay.len() as u32).to_be_bytes());
    for (driver, addrs) in underlay {
        push_str(&mut buf, driver.as_str());
        buf.extend_from_slice(&(addrs.len() as u32).to_be_bytes());
        for addr in addrs {
            push_str(&mut buf, &addr.to_string());
        }
    }
    push_str(&mut buf, signer_pubkey);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_offer_authenticates_manifest_fields_within_the_control_budget() {
        use crate::update::{
            ComponentKind, ReleaseSpec, MAX_RELEASE_BYTES, MAX_RELEASE_NOTES_CHARS,
        };

        let signer = Identity::from_seed([7; 32]);
        let other = Identity::from_seed([8; 32]);
        let spec = ReleaseSpec {
            component: ComponentKind::Easytier,
            target: "windows-x86_64".into(),
            semver: "12.34.56".into(),
            rank: u64::MAX,
            proto_abi: u16::MAX,
            notes: Some("🧶".repeat(MAX_RELEASE_NOTES_CHARS)),
        };
        let signed = SignedReleaseManifest::sign(
            &signer,
            &spec,
            "ab".repeat(32),
            MAX_RELEASE_BYTES,
            u64::MAX,
        )
        .unwrap();
        let offer = ControlMessage::ReleaseAnnounce(ReleaseOffer {
            manifest: signed.clone(),
            serve_port: u16::MAX,
        });
        let wire = offer.encode().unwrap();
        assert!(wire.len() <= MAX_CONTROL_PAYLOAD_LEN);
        assert_eq!(ControlMessage::decode(&wire).unwrap(), offer);
        assert_eq!(signed.verify_signature_only().unwrap(), signer.public_key());
        signed.verify(&[signer.public_key()]).unwrap();
        assert!(signed.verify(&[other.public_key()]).is_err());
        assert!(signed.verify(&[]).is_err());

        let json = serde_json::to_value(&signed).unwrap();
        for (field, value) in [
            ("component", serde_json::json!("core")),
            ("target", serde_json::json!("darwin-arm64")),
            ("semver", serde_json::json!("12.34.57")),
            ("rank", serde_json::json!(1)),
            ("proto_abi", serde_json::json!(1)),
            ("sha256", serde_json::json!("cd".repeat(32))),
            ("size", serde_json::json!(1)),
            (
                "signer_pubkey",
                serde_json::json!(other.public_key_string()),
            ),
            ("created_ms", serde_json::json!(1)),
            ("notes", serde_json::json!("changed")),
            ("signature", serde_json::json!(STANDARD.encode([0; 64]))),
        ] {
            let mut changed = json.clone();
            changed[field] = value;
            let changed: SignedReleaseManifest = serde_json::from_value(changed).unwrap();
            assert!(
                changed
                    .verify(&[signer.public_key(), other.public_key()])
                    .is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn exit_cap_authenticates_the_owner_and_every_field_after_serialization() {
        let owner = Identity::from_seed([5; 32]);
        let other = Identity::from_seed([6; 32]);
        let record = SignedExitCap::sign(&owner, true, 7736, 123).unwrap();
        let message = ControlMessage::ExitCap(record.clone());
        let wire = message.encode().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&wire).unwrap()["type"],
            "exit_cap"
        );
        assert_eq!(ControlMessage::decode(&wire).unwrap(), message);
        assert_eq!(record.verify().unwrap(), owner.public_key());

        for forged in [
            SignedExitCap {
                advertise: false,
                ..record.clone()
            },
            SignedExitCap {
                exit_proxy_port: 7737,
                ..record.clone()
            },
            SignedExitCap {
                updated_ms: 124,
                ..record.clone()
            },
            SignedExitCap {
                node_pubkey: other.public_key_string(),
                ..record.clone()
            },
            SignedExitCap {
                node_pubkey: record.node_pubkey.trim_end_matches('=').to_owned(),
                ..record.clone()
            },
            SignedExitCap {
                signature: STANDARD.encode(other.sign(&record.transcript().unwrap()).to_bytes()),
                ..record
            },
        ] {
            assert!(forged.verify().is_err());
        }
    }

    #[test]
    fn meta_sign_verify_and_tamper_rejection() {
        let signer = Identity::from_seed([1; 32]);
        let target = Identity::from_seed([2; 32]);
        let signed = SignedMeta::sign(
            &signer,
            target.public_key(),
            Some("  客厅小主机  "),
            &["#家用".into(), "服务器".into(), "家用".into()],
            1_765_000_000_000,
        )
        .unwrap();
        assert_eq!(signed.note, "客厅小主机");
        assert_eq!(signed.tags, vec!["家用", "服务器"]);
        let (t, s) = signed.verify().unwrap();
        assert_eq!(t, target.public_key());
        assert_eq!(s, signer.public_key());

        let bytes = ControlMessage::MetaUpdate(signed.clone()).encode().unwrap();
        assert!(bytes.len() <= MAX_CONTROL_PAYLOAD_LEN);
        assert_eq!(
            ControlMessage::decode(&bytes).unwrap(),
            ControlMessage::MetaUpdate(signed.clone())
        );

        let mut tampered = signed;
        tampered.note = "篡改后的备注".into();
        assert!(tampered.verify().is_err());
    }

    #[test]
    fn peer_announce_sign_verify_and_trim_to_mtu_budget() {
        let signer = Identity::from_seed([3; 32]);
        let peer = Identity::from_seed([4; 32]);
        let many_direct: Vec<SocketAddr> = (0..40)
            .map(|i| format!("192.168.1.{}:7733", i + 1).parse().unwrap())
            .collect();
        let signed = SignedPeer::sign(
            &signer,
            "nas".into(),
            "10.173.0.40".parse().unwrap(),
            peer.public_key(),
            many_direct,
            BTreeMap::new(),
            Some("群晖 NAS"),
            &["家用".into(), "存储".into()],
            1_765_000_000_100,
        )
        .unwrap();
        let bytes = ControlMessage::PeerAnnounce(signed.clone())
            .encode()
            .unwrap();
        assert!(bytes.len() <= MAX_CONTROL_PAYLOAD_LEN);
        let (p, s) = signed.verify().unwrap();
        assert_eq!(p, peer.public_key());
        assert_eq!(s, signer.public_key());
    }
}
