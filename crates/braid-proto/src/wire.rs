//! Braid v1 handshake frames, encrypted frame headers, and probe payloads.

use thiserror::Error;

pub const PROTOCOL_VERSION: u8 = 0x1;
pub const HANDSHAKE_INIT_LEN: usize = 149;
pub const HANDSHAKE_RESP_LEN: usize = 145;
pub const ENCRYPTED_HEADER_LEN: usize = 16;
pub const AEAD_TAG_LEN: usize = 16;
pub const ENCRYPTED_OVERHEAD: usize = ENCRYPTED_HEADER_LEN + AEAD_TAG_LEN;
pub const PROBE_PAYLOAD_LEN: usize = 16;
pub const HANDSHAKE_MAX_CLOCK_SKEW_MS: u64 = 60_000;

const HANDSHAKE_INIT_PREFIX_LEN: usize = 85;
const HANDSHAKE_RESP_PREFIX_LEN: usize = 81;
const INIT_TRANSCRIPT_LABEL: &[u8] = b"braid-hs-init-v1";
const RESP_TRANSCRIPT_LABEL: &[u8] = b"braid-hs-resp-v1";
const MAX_LINK_EPOCH: u32 = 0xFF_FFFF;

/// The complete wire byte, including the protocol version in the high nibble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    HandshakeInit = 0x10,
    HandshakeResp = 0x11,
    Data = 0x12,
    ProbeReq = 0x13,
    ProbeResp = 0x14,
    Control = 0x15,
}

impl FrameType {
    pub const fn is_encrypted(self) -> bool {
        matches!(
            self,
            Self::Data | Self::ProbeReq | Self::ProbeResp | Self::Control
        )
    }
}

impl TryFrom<u8> for FrameType {
    type Error = WireError;

    fn try_from(version_type: u8) -> Result<Self, Self::Error> {
        match version_type {
            0x10 => Ok(Self::HandshakeInit),
            0x11 => Ok(Self::HandshakeResp),
            0x12 => Ok(Self::Data),
            0x13 => Ok(Self::ProbeReq),
            0x14 => Ok(Self::ProbeResp),
            0x15 => Ok(Self::Control),
            _ => Err(WireError::InvalidVersionType(version_type)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum WireError {
    #[error("wire frame has length {actual}, expected {expected}")]
    InvalidLength { expected: usize, actual: usize },
    #[error("invalid version/type byte {0:#04x}")]
    InvalidVersionType(u8),
    #[error("unexpected frame type {0:?}")]
    UnexpectedFrameType(FrameType),
    #[error("handshake session IDs must be nonzero")]
    ZeroSessionId,
    #[error("handshake timestamp {timestamp_ms} is outside the allowed window around {now_ms}")]
    HandshakeTimestampOutOfWindow { timestamp_ms: u64, now_ms: u64 },
    #[error("link epoch {0} exceeds 24 bits")]
    LinkEpochOutOfRange(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeInit {
    pub initiator_session_id: u32,
    pub initiator_ed25519_pubkey: [u8; 32],
    pub initiator_ephemeral_x25519_pubkey: [u8; 32],
    pub timestamp_ms: u64,
    pub handshake_nonce: [u8; 8],
    pub ed25519_signature: [u8; 64],
}

impl HandshakeInit {
    pub fn encode(&self) -> Result<[u8; HANDSHAKE_INIT_LEN], WireError> {
        if self.initiator_session_id == 0 {
            return Err(WireError::ZeroSessionId);
        }

        let mut bytes = [0; HANDSHAKE_INIT_LEN];
        bytes[..HANDSHAKE_INIT_PREFIX_LEN].copy_from_slice(&self.encode_prefix());
        bytes[HANDSHAKE_INIT_PREFIX_LEN..].copy_from_slice(&self.ed25519_signature);
        Ok(bytes)
    }

    /// Decodes the frame's fields. Use `decode_at` to also check freshness against a clock.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, HANDSHAKE_INIT_LEN)?;
        let frame_type = FrameType::try_from(bytes[0])?;
        if frame_type != FrameType::HandshakeInit {
            return Err(WireError::UnexpectedFrameType(frame_type));
        }

        let initiator_session_id = u32::from_be_bytes(read_field(bytes, 1));
        if initiator_session_id == 0 {
            return Err(WireError::ZeroSessionId);
        }

        Ok(Self {
            initiator_session_id,
            initiator_ed25519_pubkey: read_field(bytes, 5),
            initiator_ephemeral_x25519_pubkey: read_field(bytes, 37),
            timestamp_ms: u64::from_be_bytes(read_field(bytes, 69)),
            handshake_nonce: read_field(bytes, 77),
            ed25519_signature: read_field(bytes, HANDSHAKE_INIT_PREFIX_LEN),
        })
    }

    /// Decodes an incoming frame and validates its timestamp against Unix epoch milliseconds.
    pub fn decode_at(bytes: &[u8], now_ms: u64) -> Result<Self, WireError> {
        let frame = Self::decode(bytes)?;
        frame.validate_timestamp(now_ms)?;
        Ok(frame)
    }

    pub fn validate_timestamp(&self, now_ms: u64) -> Result<(), WireError> {
        if now_ms.abs_diff(self.timestamp_ms) > HANDSHAKE_MAX_CLOCK_SKEW_MS {
            return Err(WireError::HandshakeTimestampOutOfWindow {
                timestamp_ms: self.timestamp_ms,
                now_ms,
            });
        }
        Ok(())
    }

    pub fn signing_transcript(&self, responder_ed25519: &[u8; 32]) -> Vec<u8> {
        let mut transcript = Vec::with_capacity(
            INIT_TRANSCRIPT_LABEL.len() + HANDSHAKE_INIT_PREFIX_LEN + responder_ed25519.len(),
        );
        transcript.extend_from_slice(INIT_TRANSCRIPT_LABEL);
        transcript.extend_from_slice(&self.encode_prefix());
        transcript.extend_from_slice(responder_ed25519);
        transcript
    }

    fn encode_prefix(&self) -> [u8; HANDSHAKE_INIT_PREFIX_LEN] {
        let mut bytes = [0; HANDSHAKE_INIT_PREFIX_LEN];
        bytes[0] = FrameType::HandshakeInit as u8;
        bytes[1..5].copy_from_slice(&self.initiator_session_id.to_be_bytes());
        bytes[5..37].copy_from_slice(&self.initiator_ed25519_pubkey);
        bytes[37..69].copy_from_slice(&self.initiator_ephemeral_x25519_pubkey);
        bytes[69..77].copy_from_slice(&self.timestamp_ms.to_be_bytes());
        bytes[77..85].copy_from_slice(&self.handshake_nonce);
        bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeResp {
    pub responder_session_id: u32,
    pub initiator_session_id: u32,
    pub responder_ed25519_pubkey: [u8; 32],
    pub responder_ephemeral_x25519_pubkey: [u8; 32],
    pub handshake_nonce: [u8; 8],
    pub ed25519_signature: [u8; 64],
}

impl HandshakeResp {
    pub fn encode(&self) -> Result<[u8; HANDSHAKE_RESP_LEN], WireError> {
        if self.responder_session_id == 0 || self.initiator_session_id == 0 {
            return Err(WireError::ZeroSessionId);
        }

        let mut bytes = [0; HANDSHAKE_RESP_LEN];
        bytes[..HANDSHAKE_RESP_PREFIX_LEN].copy_from_slice(&self.encode_prefix());
        bytes[HANDSHAKE_RESP_PREFIX_LEN..].copy_from_slice(&self.ed25519_signature);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, HANDSHAKE_RESP_LEN)?;
        let frame_type = FrameType::try_from(bytes[0])?;
        if frame_type != FrameType::HandshakeResp {
            return Err(WireError::UnexpectedFrameType(frame_type));
        }

        let responder_session_id = u32::from_be_bytes(read_field(bytes, 1));
        let initiator_session_id = u32::from_be_bytes(read_field(bytes, 5));
        if responder_session_id == 0 || initiator_session_id == 0 {
            return Err(WireError::ZeroSessionId);
        }

        Ok(Self {
            responder_session_id,
            initiator_session_id,
            responder_ed25519_pubkey: read_field(bytes, 9),
            responder_ephemeral_x25519_pubkey: read_field(bytes, 41),
            handshake_nonce: read_field(bytes, 73),
            ed25519_signature: read_field(bytes, HANDSHAKE_RESP_PREFIX_LEN),
        })
    }

    pub fn signing_transcript(
        &self,
        initiator_ed25519: &[u8; 32],
        initiator_ephemeral_x25519: &[u8; 32],
    ) -> Vec<u8> {
        let mut transcript = Vec::with_capacity(
            RESP_TRANSCRIPT_LABEL.len()
                + HANDSHAKE_RESP_PREFIX_LEN
                + initiator_ed25519.len()
                + initiator_ephemeral_x25519.len(),
        );
        transcript.extend_from_slice(RESP_TRANSCRIPT_LABEL);
        transcript.extend_from_slice(&self.encode_prefix());
        transcript.extend_from_slice(initiator_ed25519);
        transcript.extend_from_slice(initiator_ephemeral_x25519);
        transcript
    }

    fn encode_prefix(&self) -> [u8; HANDSHAKE_RESP_PREFIX_LEN] {
        let mut bytes = [0; HANDSHAKE_RESP_PREFIX_LEN];
        bytes[0] = FrameType::HandshakeResp as u8;
        bytes[1..5].copy_from_slice(&self.responder_session_id.to_be_bytes());
        bytes[5..9].copy_from_slice(&self.initiator_session_id.to_be_bytes());
        bytes[9..41].copy_from_slice(&self.responder_ed25519_pubkey);
        bytes[41..73].copy_from_slice(&self.responder_ephemeral_x25519_pubkey);
        bytes[73..81].copy_from_slice(&self.handshake_nonce);
        bytes
    }
}

/// The 16-byte header used as associated data for the encrypted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncryptedHeader {
    pub version_type: FrameType,
    pub session_id: u32,
    pub link_epoch: u32,
    pub seq: u64,
}

impl EncryptedHeader {
    pub fn encode(&self) -> Result<[u8; ENCRYPTED_HEADER_LEN], WireError> {
        if !self.version_type.is_encrypted() {
            return Err(WireError::UnexpectedFrameType(self.version_type));
        }
        if self.link_epoch > MAX_LINK_EPOCH {
            return Err(WireError::LinkEpochOutOfRange(self.link_epoch));
        }

        let mut bytes = [0; ENCRYPTED_HEADER_LEN];
        bytes[0] = self.version_type as u8;
        bytes[1..5].copy_from_slice(&self.session_id.to_be_bytes());
        bytes[5..8].copy_from_slice(&self.link_epoch.to_be_bytes()[1..]);
        bytes[8..16].copy_from_slice(&self.seq.to_be_bytes());
        Ok(bytes)
    }

    /// Decodes exactly the header bytes preceding the ciphertext and tag.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, ENCRYPTED_HEADER_LEN)?;
        let version_type = FrameType::try_from(bytes[0])?;
        if !version_type.is_encrypted() {
            return Err(WireError::UnexpectedFrameType(version_type));
        }

        Ok(Self {
            version_type,
            session_id: u32::from_be_bytes(read_field(bytes, 1)),
            link_epoch: u32::from_be_bytes([0, bytes[5], bytes[6], bytes[7]]),
            seq: u64::from_be_bytes(read_field(bytes, 8)),
        })
    }

    pub fn aead_nonce(&self) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..12].copy_from_slice(&self.seq.to_be_bytes());
        nonce
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbePayload {
    pub probe_seq: u64,
    pub sent_time_us: u64,
}

impl ProbePayload {
    pub fn encode(&self) -> [u8; PROBE_PAYLOAD_LEN] {
        let mut bytes = [0; PROBE_PAYLOAD_LEN];
        bytes[0..8].copy_from_slice(&self.probe_seq.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.sent_time_us.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check_len(bytes, PROBE_PAYLOAD_LEN)?;
        Ok(Self {
            probe_seq: u64::from_be_bytes(read_field(bytes, 0)),
            sent_time_us: u64::from_be_bytes(read_field(bytes, 8)),
        })
    }
}

pub fn glare_is_local_initiator(local_ed25519: &[u8; 32], peer_ed25519: &[u8; 32]) -> bool {
    local_ed25519 > peer_ed25519
}

fn check_len(bytes: &[u8], expected: usize) -> Result<(), WireError> {
    if bytes.len() != expected {
        return Err(WireError::InvalidLength {
            expected,
            actual: bytes.len(),
        });
    }
    Ok(())
}

fn read_field<const LEN: usize>(bytes: &[u8], offset: usize) -> [u8; LEN] {
    bytes[offset..offset + LEN]
        .try_into()
        .expect("field size is fixed after checking the frame length")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_init_matches_wire_bytes_and_transcript() {
        let frame = HandshakeInit {
            initiator_session_id: 0x0102_0304,
            initiator_ed25519_pubkey: [0x21; 32],
            initiator_ephemeral_x25519_pubkey: [0x42; 32],
            timestamp_ms: 0x1112_1314_1516_1718,
            handshake_nonce: [0x63; 8],
            ed25519_signature: [0x84; 64],
        };
        let prefix = [
            &[0x10, 1, 2, 3, 4][..],
            &[0x21; 32],
            &[0x42; 32],
            &[0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18],
            &[0x63; 8],
        ]
        .concat();
        let expected_bytes = [&prefix[..], &[0x84; 64]].concat();
        let expected_transcript = [&b"braid-hs-init-v1"[..], &prefix, &[0xA5; 32]].concat();

        assert_eq!(frame.encode().unwrap().as_slice(), expected_bytes);
        assert_eq!(HandshakeInit::decode(&expected_bytes).unwrap(), frame);
        assert_eq!(frame.signing_transcript(&[0xA5; 32]), expected_transcript);
    }

    #[test]
    fn handshake_resp_matches_wire_bytes_and_transcript() {
        let frame = HandshakeResp {
            responder_session_id: 0x0102_0304,
            initiator_session_id: 0x0506_0708,
            responder_ed25519_pubkey: [0x11; 32],
            responder_ephemeral_x25519_pubkey: [0x22; 32],
            handshake_nonce: [0x33; 8],
            ed25519_signature: [0x44; 64],
        };
        let prefix = [
            &[0x11, 1, 2, 3, 4, 5, 6, 7, 8][..],
            &[0x11; 32],
            &[0x22; 32],
            &[0x33; 8],
        ]
        .concat();
        let expected_bytes = [&prefix[..], &[0x44; 64]].concat();
        let expected_transcript =
            [&b"braid-hs-resp-v1"[..], &prefix, &[0x55; 32], &[0x66; 32]].concat();

        assert_eq!(frame.encode().unwrap().as_slice(), expected_bytes);
        assert_eq!(HandshakeResp::decode(&expected_bytes).unwrap(), frame);
        assert_eq!(
            frame.signing_transcript(&[0x55; 32], &[0x66; 32]),
            expected_transcript
        );
    }

    #[test]
    fn handshake_decoders_reject_wrong_length_type_and_zero_session_ids() {
        let mut init_bytes = [0; HANDSHAKE_INIT_LEN];
        init_bytes[0] = 0x10;
        assert_eq!(
            HandshakeInit::decode(&init_bytes),
            Err(WireError::ZeroSessionId)
        );
        assert!(matches!(
            HandshakeInit::decode(&init_bytes[..HANDSHAKE_INIT_LEN - 1]),
            Err(WireError::InvalidLength { .. })
        ));
        init_bytes[0] = 0x11;
        assert_eq!(
            HandshakeInit::decode(&init_bytes),
            Err(WireError::UnexpectedFrameType(FrameType::HandshakeResp))
        );

        let mut resp_bytes = [0; HANDSHAKE_RESP_LEN + 1];
        resp_bytes[0] = 0x11;
        resp_bytes[4] = 1;
        assert!(matches!(
            HandshakeResp::decode(&resp_bytes),
            Err(WireError::InvalidLength { .. })
        ));
        assert_eq!(
            HandshakeResp::decode(&resp_bytes[..HANDSHAKE_RESP_LEN]),
            Err(WireError::ZeroSessionId)
        );
        resp_bytes[4] = 0;
        resp_bytes[8] = 1;
        assert_eq!(
            HandshakeResp::decode(&resp_bytes[..HANDSHAKE_RESP_LEN]),
            Err(WireError::ZeroSessionId)
        );
    }

    #[test]
    fn handshake_init_checks_both_edges_of_the_timestamp_window() {
        let timestamp_ms = 100_000;
        let frame = HandshakeInit {
            initiator_session_id: 1,
            initiator_ed25519_pubkey: [0; 32],
            initiator_ephemeral_x25519_pubkey: [0; 32],
            timestamp_ms,
            handshake_nonce: [0; 8],
            ed25519_signature: [0; 64],
        };
        let bytes = frame.encode().unwrap();

        for now_ms in [40_000, 160_000] {
            assert_eq!(HandshakeInit::decode_at(&bytes, now_ms).unwrap(), frame);
        }
        for now_ms in [39_999, 160_001, u64::MAX] {
            assert_eq!(
                HandshakeInit::decode_at(&bytes, now_ms),
                Err(WireError::HandshakeTimestampOutOfWindow {
                    timestamp_ms,
                    now_ms
                })
            );
        }
    }

    #[test]
    fn encrypted_headers_match_wire_bytes_and_nonce_for_each_encrypted_type() {
        for (version_type, wire_byte) in [
            (FrameType::Data, 0x12),
            (FrameType::ProbeReq, 0x13),
            (FrameType::ProbeResp, 0x14),
            (FrameType::Control, 0x15),
        ] {
            let header = EncryptedHeader {
                version_type,
                session_id: 0x0102_0304,
                link_epoch: 0x05_0607,
                seq: 0x0809_0A0B_0C0D_0E0F,
            };
            let expected_bytes = [wire_byte, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
            assert_eq!(wire_byte >> 4, PROTOCOL_VERSION);
            assert_eq!(header.encode().unwrap(), expected_bytes);
            assert_eq!(EncryptedHeader::decode(&expected_bytes).unwrap(), header);
            assert_eq!(
                header.aead_nonce(),
                [0, 0, 0, 0, 8, 9, 10, 11, 12, 13, 14, 15]
            );
        }
        assert_eq!(ENCRYPTED_OVERHEAD, 32);
    }

    #[test]
    fn encrypted_headers_reject_invalid_metadata() {
        let mut bytes = [0; ENCRYPTED_HEADER_LEN];
        bytes[0] = 0x20;
        assert_eq!(
            EncryptedHeader::decode(&bytes),
            Err(WireError::InvalidVersionType(0x20))
        );
        bytes[0] = 0x10;
        assert_eq!(
            EncryptedHeader::decode(&bytes),
            Err(WireError::UnexpectedFrameType(FrameType::HandshakeInit))
        );
        let header = EncryptedHeader {
            version_type: FrameType::Data,
            session_id: 1,
            link_epoch: 0x100_0000,
            seq: 0,
        };
        assert_eq!(
            header.encode(),
            Err(WireError::LinkEpochOutOfRange(0x100_0000))
        );
        let header = EncryptedHeader {
            link_epoch: 0xFF_FFFF,
            ..header
        };
        let bytes = header.encode().unwrap();
        assert_eq!(EncryptedHeader::decode(&bytes).unwrap(), header);
        assert_eq!(header.aead_nonce(), [0; 12]);
    }

    #[test]
    fn probe_payload_has_fixed_big_endian_layout() {
        let probe = ProbePayload {
            probe_seq: 0x0102_0304_0506_0708,
            sent_time_us: 0x090A_0B0C_0D0E_0F10,
        };
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        assert_eq!(probe.encode(), bytes);
        assert_eq!(ProbePayload::decode(&bytes).unwrap(), probe);
        assert!(matches!(
            ProbePayload::decode(&bytes[..15]),
            Err(WireError::InvalidLength { .. })
        ));
    }

    #[test]
    fn glare_prefers_the_first_differing_byte() {
        let mut local = [0; 32];
        local[0] = 1;
        let mut peer = [0; 32];
        peer[31] = 255;
        assert!(glare_is_local_initiator(&local, &peer));
        assert!(!glare_is_local_initiator(&peer, &local));
        assert!(!glare_is_local_initiator(&local, &local));
    }
}
