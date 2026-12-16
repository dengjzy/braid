//! Packets exchanged between the router and channel libraries.
use std::net::SocketAddr;
pub const FLAG_TCP_FALLBACK: u8 = 0x01;
pub const FLAG_RELAY_PATH: u8 = 0x02;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelPacket {
    pub flags: u8,
    pub peer_addr: SocketAddr,
    pub payload: Vec<u8>,
}
