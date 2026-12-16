//! Shared Sidecar JSON-RPC schemas, loopback UDP IPC framing, Braid wire frames,
//! 2048-bit replay/dedup window, and IPv4/TCP MSS clamping & traffic classification.

pub mod control;
pub mod ipc;
pub mod packet;
pub mod replay;
pub mod rpc;
pub mod wire;
