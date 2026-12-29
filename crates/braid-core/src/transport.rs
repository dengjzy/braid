//! Direct UDP and in-process channel settings.

use braid_proto::rpc::StartResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io;

use std::path::PathBuf;

pub use braid_direct::{DirectTransport, BRAID_FWMARK};

/// Read one bounded NDJSON record, keeping partial bytes across cancellation.
/// The caller clears the buffer after consuming a complete record.
pub(crate) async fn read_ndjson_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> io::Result<bool> {
    use braid_proto::rpc::MAX_NDJSON_LINE_LEN;
    use tokio::io::AsyncBufReadExt;

    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return if line.is_empty() {
                Ok(false)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unterminated NDJSON line",
                ))
            };
        }
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let bytes = newline.map_or(chunk.len(), |index| index + 1);
        if line.len() + bytes - usize::from(newline.is_some()) > MAX_NDJSON_LINE_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "NDJSON line exceeds 1 MiB",
            ));
        }
        line.extend_from_slice(&chunk[..bytes]);
        reader.consume(bytes);
        if newline.is_some() {
            return Ok(true);
        }
    }
}

/// Runtime options for one configured channel.
#[derive(Clone)]
pub struct ChannelOptions {
    pub sha256: Option<String>,
    pub node_name: String,
    pub state_dir: PathBuf,
    pub listen_port: u16,
    pub driver_config: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ChannelSnapshot {
    pub pid: Option<u32>,
    pub start: Option<StartResult>,
    pub restart_count: u64,
    pub restart_delay_ms: Option<u64>,
    pub last_error: Option<String>,
    pub sha256: Option<String>,
    /// Credential expiry reported by the engine (RFC 3339), when it has one.
    pub key_expiry: Option<String>,
}
