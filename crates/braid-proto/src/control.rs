//! Versioned control payloads carried inside authenticated Braid frames.

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use thiserror::Error;

pub const CONTROL_VERSION: u8 = 1;
pub const MAX_CONTROL_LEN: usize = 1024;

const WAKE: u8 = 1;
const WAKE_ACK: u8 = 2;
const LEASE: u8 = 3;
const LEASE_ACK: u8 = 4;
const PROBE_SYNC: u8 = 5;

/// Stable transport identifiers used in the control protocol.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "u8", into = "u8")]
#[repr(u8)]
pub enum DriverId {
    Direct = 0,
    Tailscale = 1,
    Netbird = 2,
    Easytier = 3,
    Vnt = 4,
    Zerotier = 5,
}

impl From<DriverId> for u8 {
    fn from(id: DriverId) -> Self {
        id as Self
    }
}

impl TryFrom<u8> for DriverId {
    type Error = ControlError;

    fn try_from(id: u8) -> Result<Self, Self::Error> {
        match id {
            0 => Ok(Self::Direct),
            1 => Ok(Self::Tailscale),
            2 => Ok(Self::Netbird),
            3 => Ok(Self::Easytier),
            4 => Ok(Self::Vnt),
            5 => Ok(Self::Zerotier),
            _ => Err(ControlError::UnknownDriver(id)),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeReason {
    Proactive,
    Probe,
    Manual,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ControlMessage {
    Wake {
        nonce: u64,
        drivers: Vec<DriverId>,
        reason: WakeReason,
    },
    WakeAck {
        nonce: u64,
        driver: DriverId,
        addrs: Vec<SocketAddr>,
    },
    Lease {
        epoch: u64,
        drivers: Vec<DriverId>,
        ttl_secs: u32,
    },
    LeaseAck {
        epoch: u64,
        drivers: Vec<DriverId>,
    },
    ProbeSync {
        nonce: u64,
        drivers: Vec<DriverId>,
        window_secs: u32,
    },
}

impl ControlMessage {
    pub fn encode(&self) -> Result<Vec<u8>, ControlError> {
        let mut bytes = vec![CONTROL_VERSION, self.kind()];
        serde_json::to_writer(&mut bytes, self)?;
        check_size(bytes.len())?;
        Ok(bytes)
    }

    /// Returns `None` for extensions from unrecognized versions or kinds.
    pub fn decode(bytes: &[u8]) -> Result<Option<Self>, ControlError> {
        if bytes
            .first()
            .is_some_and(|version| *version != CONTROL_VERSION)
        {
            return Ok(None);
        }
        let [_, kind, payload @ ..] = bytes else {
            return Err(ControlError::MissingEnvelope);
        };
        if !matches!(*kind, WAKE | WAKE_ACK | LEASE | LEASE_ACK | PROBE_SYNC) {
            return Ok(None);
        }
        check_size(bytes.len())?;
        let message: Self = serde_json::from_slice(payload)?;
        if message.kind() != *kind {
            return Err(ControlError::KindMismatch(*kind));
        }
        Ok(Some(message))
    }

    fn kind(&self) -> u8 {
        match self {
            Self::Wake { .. } => WAKE,
            Self::WakeAck { .. } => WAKE_ACK,
            Self::Lease { .. } => LEASE,
            Self::LeaseAck { .. } => LEASE_ACK,
            Self::ProbeSync { .. } => PROBE_SYNC,
        }
    }
}

fn check_size(len: usize) -> Result<(), ControlError> {
    if len > MAX_CONTROL_LEN {
        return Err(ControlError::TooLong(len));
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ControlError {
    #[error("control envelope is missing its version or kind")]
    MissingEnvelope,
    #[error("control frame is {0} bytes, exceeding the {MAX_CONTROL_LEN}-byte limit")]
    TooLong(usize),
    #[error("unknown control driver ID {0}")]
    UnknownDriver(u8),
    #[error("control payload does not match kind {0}")]
    KindMismatch(u8),
    #[error("invalid control payload: {0}")]
    Payload(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_control_messages_round_trip() {
        let drivers = (0..=5)
            .map(|id| DriverId::try_from(id).unwrap())
            .collect::<Vec<_>>();
        let messages = [
            ControlMessage::Wake {
                nonce: u64::MAX,
                drivers: drivers.clone(),
                reason: WakeReason::Proactive,
            },
            ControlMessage::WakeAck {
                nonce: 4,
                driver: DriverId::Vnt,
                addrs: vec![
                    "127.0.0.1:7733".parse().unwrap(),
                    "[::1]:12".parse().unwrap(),
                ],
            },
            ControlMessage::Lease {
                epoch: 7,
                drivers: drivers.clone(),
                ttl_secs: 120,
            },
            ControlMessage::LeaseAck {
                epoch: 7,
                drivers: drivers.clone(),
            },
            ControlMessage::ProbeSync {
                nonce: 2,
                drivers,
                window_secs: 50,
            },
        ];
        for (kind, message) in (1..=5).zip(messages) {
            let encoded = message.encode().unwrap();
            assert_eq!(&encoded[..2], &[1, kind]);
            assert_eq!(ControlMessage::decode(&encoded).unwrap(), Some(message));
        }
    }

    #[test]
    fn wire_uses_numeric_driver_ids_and_json_body() {
        let message = ControlMessage::Wake {
            nonce: 4,
            drivers: vec![DriverId::Tailscale, DriverId::Zerotier],
            reason: WakeReason::Manual,
        };
        assert_eq!(
            message.encode().unwrap(),
            b"\x01\x01{\"nonce\":4,\"drivers\":[1,5],\"reason\":\"manual\"}"
        );
    }

    #[test]
    fn unknown_envelopes_are_ignored_and_known_payloads_validated() {
        for unknown in [b"\x02\x01not JSON".as_slice(), b"\x01\x06not JSON", b"\xff"] {
            assert_eq!(ControlMessage::decode(unknown).unwrap(), None);
        }
        for malformed in [
            b"".as_slice(),
            b"\x01",
            b"\x01\x02",
            b"\x01\x04{\"epoch\":1,\"drivers\":[6]}",
            b"\x01\x04{\"epoch\":1,\"drivers\":[],\"extra\":true}",
            b"\x01\x03{\"epoch\":1,\"drivers\":[]}",
        ] {
            assert!(ControlMessage::decode(malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn control_length_limit_includes_the_envelope() {
        let mut bytes = ControlMessage::LeaseAck {
            epoch: 1,
            drivers: vec![],
        }
        .encode()
        .unwrap();
        bytes.resize(MAX_CONTROL_LEN, b' ');
        assert!(ControlMessage::decode(&bytes).unwrap().is_some());
        bytes.push(b' ');
        assert!(matches!(
            ControlMessage::decode(&bytes),
            Err(ControlError::TooLong(_))
        ));

        let oversized = ControlMessage::WakeAck {
            nonce: 1,
            driver: DriverId::Easytier,
            addrs: vec!["127.0.0.1:7733".parse().unwrap(); 100],
        };
        assert!(matches!(oversized.encode(), Err(ControlError::TooLong(_))));
    }
}
