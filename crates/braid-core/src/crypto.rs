//! Authenticated handshakes, encrypted peer sessions, and replay protection.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use braid_proto::replay::ReplayWindow;
use braid_proto::wire::{
    glare_is_local_initiator, EncryptedHeader, FrameType, HandshakeInit, HandshakeResp, WireError,
    ENCRYPTED_HEADER_LEN, ENCRYPTED_OVERHEAD, HANDSHAKE_INIT_LEN, HANDSHAKE_MAX_CLOCK_SKEW_MS,
    HANDSHAKE_RESP_LEN,
};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use ed25519_dalek::{Signature, VerifyingKey};
use hkdf::Hkdf;
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey, SharedSecret, StaticSecret};

use crate::identity::Identity;

pub const REKEY_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
pub const PREVIOUS_SESSION_GRACE: Duration = Duration::from_secs(30);
const ATTEMPT_LIFETIME: Duration = Duration::from_secs(5);
const HANDSHAKE_CACHE_LIFETIME: Duration = Duration::from_millis(HANDSHAKE_MAX_CLOCK_SKEW_MS * 2);
const MAX_RECEIVED_HANDSHAKES: usize = 64;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error(transparent)]
    Wire(#[from] WireError),
    #[error("encrypted frame is too short")]
    TruncatedFrame,
    #[error("frame authentication failed")]
    Authentication,
    #[error("replayed frame")]
    Replay,
    #[error("no matching peer session")]
    UnknownSession,
    #[error("outbound session sequence numbers exhausted")]
    SequenceExhausted,
}

/// Return the wall clock used in v1 handshake timestamps.
pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

struct ReceiveSession {
    id: u32,
    cipher: ChaCha20Poly1305,
    replay: ReplayWindow,
}

impl ReceiveSession {
    fn decrypt(&mut self, header: EncryptedHeader, frame: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if self.id != header.session_id {
            return Err(CryptoError::UnknownSession);
        }
        let (aad, ciphertext_and_tag) = frame.split_at(ENCRYPTED_HEADER_LEN);
        let (ciphertext, tag) = ciphertext_and_tag.split_at(frame.len() - ENCRYPTED_OVERHEAD);
        let mut payload = ciphertext.to_vec();
        self.cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&header.aead_nonce()),
                aad,
                &mut payload,
                tag.into(),
            )
            .map_err(|_| CryptoError::Authentication)?;
        if !self.replay.check_and_accept(header.seq) {
            return Err(CryptoError::Replay);
        }
        Ok(payload)
    }
}

/// All links to the same peer share these keys, sequence counter, and replay window.
pub struct PeerSession {
    remote_id: u32,
    tx: ChaCha20Poly1305,
    rx: ReceiveSession,
    tx_seq: u64,
    established_at: Instant,
}

impl PeerSession {
    fn new(
        local_id: u32,
        remote_id: u32,
        tx: ChaCha20Poly1305,
        rx: ChaCha20Poly1305,
        now: Instant,
    ) -> Self {
        Self {
            remote_id,
            tx,
            rx: ReceiveSession {
                id: local_id,
                cipher: rx,
                replay: ReplayWindow::new(),
            },
            tx_seq: 0,
            established_at: now,
        }
    }

    pub fn session_ids(&self) -> (u32, u32) {
        (self.rx.id, self.remote_id)
    }

    pub fn encrypt(
        &mut self,
        kind: FrameType,
        link_epoch: u32,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let header = EncryptedHeader {
            version_type: kind,
            session_id: self.remote_id,
            link_epoch,
            seq: self.tx_seq,
        };
        let aad = header.encode()?;
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .ok_or(CryptoError::SequenceExhausted)?;

        let mut frame = Vec::with_capacity(plaintext.len() + ENCRYPTED_OVERHEAD);
        frame.extend_from_slice(&aad);
        frame.extend_from_slice(plaintext);
        let tag = self
            .tx
            .encrypt_in_place_detached(
                Nonce::from_slice(&header.aead_nonce()),
                &aad,
                &mut frame[ENCRYPTED_HEADER_LEN..],
            )
            .map_err(|_| CryptoError::Authentication)?;
        frame.extend_from_slice(&tag);
        Ok(frame)
    }

    pub fn decrypt(&mut self, frame: &[u8]) -> Result<(EncryptedHeader, Vec<u8>), CryptoError> {
        let header = decode_header(frame)?;
        self.rx
            .decrypt(header, frame)
            .map(|payload| (header, payload))
    }
}

fn decode_header(frame: &[u8]) -> Result<EncryptedHeader, CryptoError> {
    if frame.len() < ENCRYPTED_OVERHEAD {
        return Err(CryptoError::TruncatedFrame);
    }
    Ok(EncryptedHeader::decode(&frame[..ENCRYPTED_HEADER_LEN])?)
}

struct InitiatorHandshake {
    init: HandshakeInit,
    secret: StaticSecret,
    created: Instant,
}

struct CachedHandshake {
    init: HandshakeInit,
    response: [u8; HANDSHAKE_RESP_LEN],
    created: Instant,
}

struct PreviousSession {
    rx: ReceiveSession,
    expires: Instant,
}

/// Manages handshakes and key rollover for one configured peer.
pub struct PeerCrypto {
    peer: VerifyingKey,
    outbound: Option<InitiatorHandshake>,
    received: HashMap<(u32, [u8; 8]), CachedHandshake>,
    current: Option<PeerSession>,
    candidate: Option<PeerSession>,
    previous: Option<PreviousSession>,
}

impl PeerCrypto {
    pub fn new(peer: VerifyingKey) -> Self {
        Self {
            peer,
            outbound: None,
            received: HashMap::new(),
            current: None,
            candidate: None,
            previous: None,
        }
    }

    pub fn has_session(&self) -> bool {
        self.current.is_some()
    }

    pub fn session_ids(&self) -> Option<(u32, u32)> {
        self.current.as_ref().map(PeerSession::session_ids)
    }

    pub fn accepts_session(&self, id: u32, now: Instant) -> bool {
        self.current
            .as_ref()
            .is_some_and(|session| session.rx.id == id)
            || self
                .candidate
                .as_ref()
                .is_some_and(|session| session.rx.id == id)
            || self
                .previous
                .as_ref()
                .is_some_and(|session| session.rx.id == id && now < session.expires)
    }

    pub fn needs_handshake(&self, now: Instant) -> bool {
        self.current.as_ref().is_none_or(|session| {
            now.saturating_duration_since(session.established_at) >= REKEY_INTERVAL
        })
    }

    /// Reuse an in-flight initiation so sending it on multiple links opens one session.
    pub fn begin_handshake(
        &mut self,
        local: &Identity,
        now: Instant,
        now_ms: u64,
    ) -> Option<[u8; HANDSHAKE_INIT_LEN]> {
        self.expire_previous(now);
        let local_key = local.public_key();
        if !self.needs_handshake(now) {
            return None;
        }
        if !self.has_session()
            && self.candidate.as_ref().is_some_and(|candidate| {
                now.saturating_duration_since(candidate.established_at) < ATTEMPT_LIFETIME
            })
        {
            // Give the initiator time to confirm before retrying our own handshake.
            return None;
        }
        if self.has_session()
            && !glare_is_local_initiator(local_key.as_bytes(), self.peer.as_bytes())
        {
            return None;
        }
        self.expire_attempt(now);
        if let Some(attempt) = &self.outbound {
            return attempt.init.encode().ok();
        }

        let secret = StaticSecret::random_from_rng(OsRng);
        let mut init = HandshakeInit {
            initiator_session_id: self.new_session_id(),
            initiator_ed25519_pubkey: local_key.to_bytes(),
            initiator_ephemeral_x25519_pubkey: PublicKey::from(&secret).to_bytes(),
            timestamp_ms: now_ms,
            handshake_nonce: rand::random(),
            ed25519_signature: [0; 64],
        };
        init.ed25519_signature = local
            .sign(&init.signing_transcript(self.peer.as_bytes()))
            .to_bytes();
        let frame = init.encode().ok()?;
        self.outbound = Some(InitiatorHandshake {
            init,
            secret,
            created: now,
        });
        Some(frame)
    }

    /// Authenticate a configured peer and answer once per initiation, including retransmissions.
    pub fn receive_init(
        &mut self,
        local: &Identity,
        init: HandshakeInit,
        now: Instant,
        now_ms: u64,
    ) -> Option<[u8; HANDSHAKE_RESP_LEN]> {
        let local_key = local.public_key();
        if init.initiator_ed25519_pubkey != self.peer.to_bytes()
            || init.initiator_session_id == 0
            || init.validate_timestamp(now_ms).is_err()
        {
            return None;
        }

        self.received.retain(|_, cached| {
            now.saturating_duration_since(cached.created) <= HANDSHAKE_CACHE_LIFETIME
        });
        let cache_key = (init.initiator_session_id, init.handshake_nonce);
        if let Some(cached) = self.received.get(&cache_key) {
            return (init == cached.init).then_some(cached.response);
        }

        self.peer
            .verify_strict(
                &init.signing_transcript(local_key.as_bytes()),
                &Signature::from_bytes(&init.ed25519_signature),
            )
            .ok()?;
        self.expire_attempt(now);
        if self.outbound.is_some()
            && glare_is_local_initiator(local_key.as_bytes(), self.peer.as_bytes())
        {
            return None;
        }

        let secret = StaticSecret::random_from_rng(OsRng);
        let shared =
            secret.diffie_hellman(&PublicKey::from(init.initiator_ephemeral_x25519_pubkey));
        let mut resp = HandshakeResp {
            responder_session_id: self.new_session_id(),
            initiator_session_id: init.initiator_session_id,
            responder_ed25519_pubkey: local_key.to_bytes(),
            responder_ephemeral_x25519_pubkey: PublicKey::from(&secret).to_bytes(),
            handshake_nonce: init.handshake_nonce,
            ed25519_signature: [0; 64],
        };
        let (i2r, r2i) = derive_ciphers(&init, &resp, &shared)?;
        resp.ed25519_signature = local
            .sign(&resp.signing_transcript(
                self.peer.as_bytes(),
                &init.initiator_ephemeral_x25519_pubkey,
            ))
            .to_bytes();
        let response = resp.encode().ok()?;

        self.outbound = None;
        let session = PeerSession::new(
            resp.responder_session_id,
            resp.initiator_session_id,
            r2i,
            i2r,
            now,
        );
        // Wait for the initiator to authenticate a frame under the new key.
        self.candidate = Some(session);
        if self.received.len() >= MAX_RECEIVED_HANDSHAKES {
            if let Some(oldest) = self
                .received
                .iter()
                .min_by_key(|(_, cached)| cached.created)
                .map(|(key, _)| *key)
            {
                self.received.remove(&oldest);
            }
        }
        self.received.insert(
            cache_key,
            CachedHandshake {
                init,
                response,
                created: now,
            },
        );
        Some(response)
    }

    pub fn receive_response(&mut self, resp: HandshakeResp, now: Instant) -> bool {
        self.expire_attempt(now);
        let Some(attempt) = &self.outbound else {
            return false;
        };
        let init = &attempt.init;
        if resp.responder_ed25519_pubkey != self.peer.to_bytes()
            || resp.responder_session_id == 0
            || resp.initiator_session_id != init.initiator_session_id
            || resp.handshake_nonce != init.handshake_nonce
            || self
                .peer
                .verify_strict(
                    &resp.signing_transcript(
                        &init.initiator_ed25519_pubkey,
                        &init.initiator_ephemeral_x25519_pubkey,
                    ),
                    &Signature::from_bytes(&resp.ed25519_signature),
                )
                .is_err()
        {
            return false;
        }

        let shared = attempt
            .secret
            .diffie_hellman(&PublicKey::from(resp.responder_ephemeral_x25519_pubkey));
        let Some((i2r, r2i)) = derive_ciphers(init, &resp, &shared) else {
            return false;
        };
        self.install(
            PeerSession::new(
                resp.initiator_session_id,
                resp.responder_session_id,
                i2r,
                r2i,
                now,
            ),
            now,
        );
        self.outbound = None;
        self.candidate = None;
        true
    }

    pub fn encrypt(
        &mut self,
        kind: FrameType,
        link_epoch: u32,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        self.current
            .as_mut()
            .ok_or(CryptoError::UnknownSession)?
            .encrypt(kind, link_epoch, plaintext)
    }

    pub fn decrypt(
        &mut self,
        frame: &[u8],
        now: Instant,
    ) -> Result<(EncryptedHeader, Vec<u8>), CryptoError> {
        self.expire_previous(now);
        let header = decode_header(frame)?;
        if let Some(session) = self
            .current
            .as_mut()
            .filter(|session| session.rx.id == header.session_id)
        {
            return session
                .rx
                .decrypt(header, frame)
                .map(|payload| (header, payload));
        }
        if let Some(candidate) = self
            .candidate
            .as_mut()
            .filter(|session| session.rx.id == header.session_id)
        {
            let payload = candidate.rx.decrypt(header, frame)?;
            let session = self
                .candidate
                .take()
                .expect("authenticated candidate exists");
            self.install(session, now);
            return Ok((header, payload));
        }
        let previous = self.previous.as_mut().ok_or(CryptoError::UnknownSession)?;
        previous
            .rx
            .decrypt(header, frame)
            .map(|payload| (header, payload))
    }

    fn install(&mut self, session: PeerSession, now: Instant) {
        self.previous = self.current.replace(session).map(|prior| PreviousSession {
            rx: prior.rx,
            expires: now + PREVIOUS_SESSION_GRACE,
        });
    }

    fn expire_attempt(&mut self, now: Instant) {
        if self.outbound.as_ref().is_some_and(|attempt| {
            now.saturating_duration_since(attempt.created) >= ATTEMPT_LIFETIME
        }) {
            self.outbound = None;
        }
    }

    fn expire_previous(&mut self, now: Instant) {
        if self
            .previous
            .as_ref()
            .is_some_and(|previous| now >= previous.expires)
        {
            self.previous = None;
        }
    }

    fn new_session_id(&self) -> u32 {
        let reserved = [
            self.current.as_ref().map(|session| session.rx.id),
            self.candidate.as_ref().map(|session| session.rx.id),
            self.previous.as_ref().map(|session| session.rx.id),
            self.outbound
                .as_ref()
                .map(|attempt| attempt.init.initiator_session_id),
        ];
        loop {
            let id = OsRng.next_u32();
            if id != 0 && !reserved.contains(&Some(id)) {
                return id;
            }
        }
    }
}

fn derive_ciphers(
    init: &HandshakeInit,
    resp: &HandshakeResp,
    shared: &SharedSecret,
) -> Option<(ChaCha20Poly1305, ChaCha20Poly1305)> {
    if !shared.was_contributory() {
        return None;
    }
    let mut salt = Sha256::new();
    salt.update(init.handshake_nonce);
    salt.update(init.initiator_ephemeral_x25519_pubkey);
    salt.update(resp.responder_ephemeral_x25519_pubkey);
    let hkdf = Hkdf::<Sha256>::new(Some(&salt.finalize()), shared.as_bytes());

    let derive = |label: &[u8]| {
        let info = [
            label,
            &init.initiator_ed25519_pubkey,
            &resp.responder_ed25519_pubkey,
        ];
        let mut key = [0; 32];
        hkdf.expand_multi_info(&info, &mut key).ok()?;
        Some(ChaCha20Poly1305::new((&key).into()))
    };
    Some((derive(b"braid-v1-i2r")?, derive(b"braid-v1-r2i")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL_TIME: u64 = 120_000;

    fn identities() -> (Identity, Identity) {
        let a = Identity::from_seed([1; 32]);
        let b = Identity::from_seed([2; 32]);
        if glare_is_local_initiator(a.public_key().as_bytes(), b.public_key().as_bytes()) {
            (a, b)
        } else {
            (b, a)
        }
    }

    #[test]
    fn simultaneous_initiations_converge_and_replays_are_per_session() {
        let (high, low) = identities();
        let mut a = PeerCrypto::new(low.public_key());
        let mut b = PeerCrypto::new(high.public_key());
        let now = Instant::now();
        let init = a.begin_handshake(&high, now, WALL_TIME).unwrap();
        let conflicting = b.begin_handshake(&low, now, WALL_TIME).unwrap();
        assert!(a
            .receive_init(
                &high,
                HandshakeInit::decode(&conflicting).unwrap(),
                now,
                WALL_TIME
            )
            .is_none());

        let init = HandshakeInit::decode(&init).unwrap();
        let resp = b.receive_init(&low, init.clone(), now, WALL_TIME).unwrap();
        assert!(b.outbound.is_none());
        assert_eq!(b.receive_init(&low, init, now, WALL_TIME), Some(resp));
        assert!(a.receive_response(HandshakeResp::decode(&resp).unwrap(), now));
        assert!(!a.receive_response(HandshakeResp::decode(&resp).unwrap(), now));
        let (a_local, a_remote) = a.session_ids().unwrap();
        assert!(!b.has_session());
        assert!(b.begin_handshake(&low, now, WALL_TIME).is_none());

        let first = a.encrypt(FrameType::Data, 10, b"packet").unwrap();
        let mut altered = first.clone();
        altered[7] ^= 1;
        assert!(matches!(
            b.decrypt(&altered, now),
            Err(CryptoError::Authentication)
        ));
        let (head, payload) = b.decrypt(&first, now).unwrap();
        assert_eq!(b.session_ids(), Some((a_remote, a_local)));
        assert_eq!((head.seq, payload.as_slice()), (0, b"packet".as_slice()));
        assert!(matches!(b.decrypt(&first, now), Err(CryptoError::Replay)));
        let second = a.encrypt(FrameType::Data, 11, b"next packet").unwrap();
        assert_eq!(b.decrypt(&second, now).unwrap().0.seq, 1);
        let reverse = b.encrypt(FrameType::Data, 12, b"reverse").unwrap();
        assert_eq!(a.decrypt(&reverse, now).unwrap().1, b"reverse");
    }

    #[test]
    fn handshake_checks_membership_signature_and_clock_skew() {
        let (high, low) = identities();
        let mut a = PeerCrypto::new(low.public_key());
        let mut b = PeerCrypto::new(high.public_key());
        let now = Instant::now();
        let init = a.begin_handshake(&high, now, WALL_TIME).unwrap();
        let init = HandshakeInit::decode(&init).unwrap();
        let mut tampered = init.clone();
        tampered.ed25519_signature[0] ^= 1;
        assert!(b.receive_init(&low, tampered, now, WALL_TIME).is_none());
        for offset in [60_001, -60_001] {
            assert!(b
                .receive_init(
                    &low,
                    init.clone(),
                    now,
                    WALL_TIME.checked_add_signed(offset).unwrap()
                )
                .is_none());
        }
        let mut unknown = PeerCrypto::new(Identity::from_seed([3; 32]).public_key());
        assert!(unknown
            .receive_init(&low, init.clone(), now, WALL_TIME)
            .is_none());
        assert!(b
            .receive_init(&low, init, now, WALL_TIME + 60_000)
            .is_some());
    }

    #[test]
    fn received_handshake_cache_is_bounded_and_dedupes_recent_replays() {
        let (high, low) = identities();
        let mut b = PeerCrypto::new(high.public_key());
        let now = Instant::now();
        let mut last = None;
        for i in 1u32..=(MAX_RECEIVED_HANDSHAKES as u32 + 24) {
            let secret = StaticSecret::random_from_rng(OsRng);
            let mut init = HandshakeInit {
                initiator_session_id: i,
                initiator_ed25519_pubkey: high.public_key().to_bytes(),
                initiator_ephemeral_x25519_pubkey: PublicKey::from(&secret).to_bytes(),
                timestamp_ms: WALL_TIME,
                handshake_nonce: (i as u64).to_be_bytes(),
                ed25519_signature: [0; 64],
            };
            init.ed25519_signature = high
                .sign(&init.signing_transcript(low.public_key().as_bytes()))
                .to_bytes();
            let response = b.receive_init(&low, init.clone(), now, WALL_TIME).unwrap();
            assert!(b.received.len() <= MAX_RECEIVED_HANDSHAKES);
            last = Some((init, response));
        }
        assert_eq!(b.received.len(), MAX_RECEIVED_HANDSHAKES);
        let (init, response) = last.unwrap();
        assert_eq!(b.receive_init(&low, init, now, WALL_TIME), Some(response));
        assert_eq!(b.received.len(), MAX_RECEIVED_HANDSHAKES);
    }

    #[test]
    fn rollover_waits_for_confirmation_and_accepts_late_frames_briefly() {
        let (high, low) = identities();
        let mut a = PeerCrypto::new(low.public_key());
        let mut b = PeerCrypto::new(high.public_key());
        let now = Instant::now();
        let init = a.begin_handshake(&high, now, WALL_TIME).unwrap();
        let resp = b
            .receive_init(&low, HandshakeInit::decode(&init).unwrap(), now, WALL_TIME)
            .unwrap();
        assert!(a.receive_response(HandshakeResp::decode(&resp).unwrap(), now));
        let initial_probe = a.encrypt(FrameType::ProbeReq, 0, b"confirm").unwrap();
        assert!(b.decrypt(&initial_probe, now).is_ok());
        let original_ids = a.session_ids().unwrap();
        let late = a.encrypt(FrameType::Data, 0, b"late").unwrap();
        let expired = a.encrypt(FrameType::Data, 0, b"expired").unwrap();

        let rolled = now + REKEY_INTERVAL;
        let wall = WALL_TIME + REKEY_INTERVAL.as_millis() as u64;
        assert!(b.begin_handshake(&low, rolled, wall).is_none());
        let init = a.begin_handshake(&high, rolled, wall).unwrap();
        let init = HandshakeInit::decode(&init).unwrap();
        let lost_response = b.receive_init(&low, init.clone(), rolled, wall).unwrap();
        let reverse = b
            .encrypt(FrameType::Data, 0, b"still on the original key")
            .unwrap();
        assert!(a.decrypt(&reverse, rolled).is_ok());
        assert_eq!(b.session_ids(), Some((original_ids.1, original_ids.0)));
        let response = b.receive_init(&low, init, rolled, wall).unwrap();
        assert_eq!(response, lost_response);
        assert!(a.receive_response(HandshakeResp::decode(&response).unwrap(), rolled));
        let confirm = a.encrypt(FrameType::ProbeReq, 0, b"confirm").unwrap();
        // A link outage can delay confirmation even after the initiator has rotated.
        let confirmed = rolled + Duration::from_secs(90);
        assert_eq!(b.decrypt(&confirm, confirmed).unwrap().1, b"confirm");
        let (new_local, new_remote) = a.session_ids().unwrap();
        assert_ne!(original_ids, (new_local, new_remote));
        assert_eq!(b.session_ids(), Some((new_remote, new_local)));
        assert_eq!(b.decrypt(&late, confirmed).unwrap().1, b"late");
        assert!(matches!(
            b.decrypt(&late, confirmed),
            Err(CryptoError::Replay)
        ));
        assert!(matches!(
            b.decrypt(&expired, confirmed + PREVIOUS_SESSION_GRACE),
            Err(CryptoError::UnknownSession)
        ));
    }
}
