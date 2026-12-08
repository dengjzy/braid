//! Binary framing for sidecar datagrams carried over loopback UDP.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use thiserror::Error;

pub const IPC_TOKEN_LEN: usize = 16;
pub const FLAG_TCP_FALLBACK: u8 = 0x01;
pub const FLAG_RELAY_PATH: u8 = 0x02;
pub const ADDR_FAMILY_V4: u8 = 0x04;
pub const ADDR_FAMILY_V6: u8 = 0x06;
pub const IPV4_HEADER_LEN: usize = 24;
pub const IPV6_HEADER_LEN: usize = 36;
pub const MAX_IPC_PAYLOAD: usize = 1500;

const VALID_FLAGS: u8 = FLAG_TCP_FALLBACK | FLAG_RELAY_PATH;
const FLAGS_OFFSET: usize = IPC_TOKEN_LEN;
const FAMILY_OFFSET: usize = FLAGS_OFFSET + 1;
const ADDRESS_OFFSET: usize = FAMILY_OFFSET + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IpcError {
    #[error("truncated IPC datagram header")]
    TruncatedHeader,
    #[error("unknown IPC address family {0:#04x}")]
    InvalidAddressFamily(u8),
    #[error("IPC flags have reserved bits set: {0:#04x}")]
    ReservedFlags(u8),
    #[error("IPC payload exceeds {MAX_IPC_PAYLOAD} bytes")]
    PayloadTooLarge,
    #[error("IPC token does not match")]
    TokenMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcDatagram {
    pub token: [u8; IPC_TOKEN_LEN],
    pub flags: u8,
    pub peer_addr: SocketAddr,
    pub payload: Vec<u8>,
}

impl IpcDatagram {
    /// Encode the peer's IP and port. IPv6 flow info and scope are local metadata.
    pub fn encode(&self) -> Result<Vec<u8>, IpcError> {
        validate_flags(self.flags)?;
        if self.payload.len() > MAX_IPC_PAYLOAD {
            return Err(IpcError::PayloadTooLarge);
        }

        let header_len = if self.peer_addr.is_ipv4() {
            IPV4_HEADER_LEN
        } else {
            IPV6_HEADER_LEN
        };
        let mut bytes = Vec::with_capacity(header_len + self.payload.len());
        bytes.extend_from_slice(&self.token);
        bytes.push(self.flags);
        match self.peer_addr.ip() {
            IpAddr::V4(ip) => {
                bytes.push(ADDR_FAMILY_V4);
                bytes.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                bytes.push(ADDR_FAMILY_V6);
                bytes.extend_from_slice(&ip.octets());
            }
        }
        bytes.extend_from_slice(&self.peer_addr.port().to_be_bytes());
        bytes.extend_from_slice(&self.payload);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, IpcError> {
        IpcDatagramRef::decode(bytes).map(IpcDatagramRef::into_owned)
    }

    /// Validate framing and the session's expected token before copying the payload.
    pub fn decode_with_token(
        bytes: &[u8],
        expected_token: &[u8; IPC_TOKEN_LEN],
    ) -> Result<Self, IpcError> {
        IpcDatagramRef::decode_with_token(bytes, expected_token).map(IpcDatagramRef::into_owned)
    }
}

/// A decoded datagram whose payload is borrowed directly from the receive buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcDatagramRef<'a> {
    pub token: [u8; IPC_TOKEN_LEN],
    pub flags: u8,
    pub peer_addr: SocketAddr,
    pub payload: &'a [u8],
}

impl<'a> IpcDatagramRef<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, IpcError> {
        if bytes.len() < IPV4_HEADER_LEN {
            return Err(IpcError::TruncatedHeader);
        }
        let flags = bytes[FLAGS_OFFSET];
        validate_flags(flags)?;

        let (ip, header_len) = match bytes[FAMILY_OFFSET] {
            ADDR_FAMILY_V4 => {
                let octets: [u8; 4] = bytes[ADDRESS_OFFSET..IPV4_HEADER_LEN - 2]
                    .try_into()
                    .expect("IPv4 address field is four bytes");
                (IpAddr::V4(Ipv4Addr::from(octets)), IPV4_HEADER_LEN)
            }
            ADDR_FAMILY_V6 => {
                if bytes.len() < IPV6_HEADER_LEN {
                    return Err(IpcError::TruncatedHeader);
                }
                let octets: [u8; 16] = bytes[ADDRESS_OFFSET..IPV6_HEADER_LEN - 2]
                    .try_into()
                    .expect("IPv6 address field is sixteen bytes");
                (IpAddr::V6(Ipv6Addr::from(octets)), IPV6_HEADER_LEN)
            }
            family => return Err(IpcError::InvalidAddressFamily(family)),
        };

        let payload = &bytes[header_len..];
        if payload.len() > MAX_IPC_PAYLOAD {
            return Err(IpcError::PayloadTooLarge);
        }
        let port = u16::from_be_bytes([bytes[header_len - 2], bytes[header_len - 1]]);
        let mut token = [0; IPC_TOKEN_LEN];
        token.copy_from_slice(&bytes[..IPC_TOKEN_LEN]);
        Ok(Self {
            token,
            flags,
            peer_addr: SocketAddr::new(ip, port),
            payload,
        })
    }

    pub fn decode_with_token(
        bytes: &'a [u8],
        expected_token: &[u8; IPC_TOKEN_LEN],
    ) -> Result<Self, IpcError> {
        let datagram = Self::decode(bytes)?;
        if &datagram.token != expected_token {
            return Err(IpcError::TokenMismatch);
        }
        Ok(datagram)
    }

    pub fn into_owned(self) -> IpcDatagram {
        IpcDatagram {
            token: self.token,
            flags: self.flags,
            peer_addr: self.peer_addr,
            payload: self.payload.to_vec(),
        }
    }
}

fn validate_flags(flags: u8) -> Result<(), IpcError> {
    if flags & !VALID_FLAGS != 0 {
        return Err(IpcError::ReservedFlags(flags));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: [u8; IPC_TOKEN_LEN] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];

    fn datagram(peer_addr: &str, flags: u8, payload: Vec<u8>) -> IpcDatagram {
        IpcDatagram {
            token: TOKEN,
            flags,
            peer_addr: peer_addr.parse().unwrap(),
            payload,
        }
    }

    #[test]
    fn ipv4_exact_layout_and_borrowed_payload() {
        let datagram = datagram("192.0.2.7:7733", FLAG_TCP_FALLBACK, vec![0xde, 0xad]);
        let bytes = datagram.encode().unwrap();
        assert_eq!(&bytes[..16], &TOKEN);
        assert_eq!(
            &bytes[16..],
            &[0x01, 0x04, 192, 0, 2, 7, 0x1e, 0x35, 0xde, 0xad]
        );

        let borrowed = IpcDatagramRef::decode_with_token(&bytes, &TOKEN).unwrap();
        assert!(std::ptr::eq(borrowed.payload, &bytes[IPV4_HEADER_LEN..]));
        assert_eq!(borrowed.into_owned(), datagram);
        assert_eq!(IpcDatagram::decode_with_token(&bytes, &TOKEN), Ok(datagram));
        assert_eq!(
            IpcDatagram::decode_with_token(&bytes, &[0; IPC_TOKEN_LEN]),
            Err(IpcError::TokenMismatch)
        );
    }

    #[test]
    fn ipv6_exact_layout_with_empty_payload() {
        let datagram = datagram("[2001:db8::1234]:4660", FLAG_RELAY_PATH, vec![]);
        let bytes = datagram.encode().unwrap();
        assert_eq!(bytes.len(), IPV6_HEADER_LEN);
        assert_eq!(&bytes[..16], &TOKEN);
        assert_eq!(
            &bytes[16..],
            &[
                0x02, 0x06, 0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x34, 0x12,
                0x34,
            ]
        );
        assert_eq!(IpcDatagram::decode(&bytes), Ok(datagram));
    }

    #[test]
    fn rejects_truncation_invalid_family_and_reserved_flags() {
        for peer in ["127.0.0.1:65535", "[::1]:65535"] {
            let datagram = datagram(peer, 0, vec![]);
            let mut bytes = datagram.encode().unwrap();
            for len in 0..bytes.len() {
                assert_eq!(
                    IpcDatagram::decode(&bytes[..len]),
                    Err(IpcError::TruncatedHeader)
                );
            }

            bytes[FAMILY_OFFSET] = 5;
            assert_eq!(
                IpcDatagram::decode(&bytes),
                Err(IpcError::InvalidAddressFamily(5))
            );
            bytes[FAMILY_OFFSET] = if datagram.peer_addr.is_ipv4() {
                ADDR_FAMILY_V4
            } else {
                ADDR_FAMILY_V6
            };
            for bit in 2..8 {
                let flags = 1 << bit;
                bytes[FLAGS_OFFSET] = flags;
                assert_eq!(
                    IpcDatagram::decode(&bytes),
                    Err(IpcError::ReservedFlags(flags))
                );
                assert_eq!(
                    IpcDatagram {
                        flags,
                        ..datagram.clone()
                    }
                    .encode(),
                    Err(IpcError::ReservedFlags(flags))
                );
            }
        }
    }

    #[test]
    fn payload_limit_applies_to_both_families() {
        for peer in ["127.0.0.1:0", "[::1]:0"] {
            let mut datagram = datagram(peer, VALID_FLAGS, vec![0xab; MAX_IPC_PAYLOAD]);
            let mut bytes = datagram.encode().unwrap();
            assert_eq!(IpcDatagram::decode(&bytes).unwrap(), datagram);
            bytes.push(0);
            assert_eq!(IpcDatagram::decode(&bytes), Err(IpcError::PayloadTooLarge));
            datagram.payload.push(0);
            assert_eq!(datagram.encode(), Err(IpcError::PayloadTooLarge));
        }
    }
}
