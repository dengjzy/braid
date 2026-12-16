//! Local management responses and channel state.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};

/// Maximum number of JSON bytes in one NDJSON line, before the LF delimiter.
pub const MAX_NDJSON_LINE_LEN: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
enum Version {
    #[serde(rename = "2.0")]
    V2,
}

/// A JSON-RPC request ID, also used by the corresponding response.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum RpcId {
    Number(Number),
    String(String),
    Null,
}

impl From<u64> for RpcId {
    fn from(id: u64) -> Self {
        Self::Number(id.into())
    }
}

impl From<i32> for RpcId {
    fn from(id: i32) -> Self {
        Self::Number(id.into())
    }
}

impl From<String> for RpcId {
    fn from(id: String) -> Self {
        Self::String(id)
    }
}

impl From<&str> for RpcId {
    fn from(id: &str) -> Self {
        Self::String(id.to_owned())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Response<T = Value> {
    jsonrpc: Version,
    pub id: RpcId,
    #[serde(flatten)]
    pub payload: ResponsePayload<T>,
}

impl<T> Response<T> {
    pub fn success(id: impl Into<RpcId>, result: T) -> Self {
        Self {
            jsonrpc: Version::V2,
            id: id.into(),
            payload: ResponsePayload::Success { result },
        }
    }

    pub fn error(id: impl Into<RpcId>, error: Error) -> Self {
        Self {
            jsonrpc: Version::V2,
            id: id.into(),
            payload: ResponsePayload::Failure { error },
        }
    }

    pub fn into_result(self) -> Result<T, Error> {
        match self.payload {
            ResponsePayload::Success { result } => Ok(result),
            ResponsePayload::Failure { error } => Err(error),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ResponsePayload<T> {
    Success { result: T },
    Failure { error: Error },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Error {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct StartParams {
    pub node_name: String,
    pub state_dir: String,
    pub listen_port: u16,
    pub driver_config: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct StartResult {
    pub driver: String,
    pub version: String,
    pub sidecar_data_addr: SocketAddr,
    pub self_underlay_ip: IpAddr,
    pub listen_port: u16,
    pub capabilities: DriverCapabilities,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct DriverCapabilities {
    pub udp: bool,
    pub tcp_fallback: bool,
    pub userspace_no_tun: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct StatusResult {
    pub online: bool,
    pub self_underlay_ip: IpAddr,
    pub sidecar_data_addr: SocketAddr,
    pub version: String,
    pub detail: String,
    /// RFC 3339 expiry of the channel credential, when the engine reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_expiry: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PeersResult {
    pub peers: Vec<PeerEndpoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PeerEndpoint {
    pub underlay_ip: IpAddr,
    pub port: u16,
    pub hostname: String,
    pub online: bool,
    pub path: PathKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    Direct,
    Relay,
    Unknown,
}

#[derive(Debug, thiserror::Error)]
pub enum NdjsonError {
    #[error("NDJSON line exceeds 1 MiB")]
    LineTooLong,
    #[error("NDJSON line is missing its LF delimiter")]
    MissingDelimiter,
    #[error("expected exactly one NDJSON line")]
    MultipleLines,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Serialize one JSON message followed by LF.
pub fn encode_ndjson<T: Serialize + ?Sized>(message: &T) -> Result<Vec<u8>, NdjsonError> {
    let mut line = LineBuffer::default();
    let result = serde_json::to_writer(&mut line, message);
    if line.too_long {
        return Err(NdjsonError::LineTooLong);
    }
    result?;
    line.bytes.push(b'\n');
    Ok(line.bytes)
}

/// Decode a single LF-terminated line, checking its size before parsing JSON.
pub fn decode_ndjson<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, NdjsonError> {
    let terminated = line.strip_suffix(b"\n");
    if terminated.unwrap_or(line).len() > MAX_NDJSON_LINE_LEN {
        return Err(NdjsonError::LineTooLong);
    }
    let json = terminated.ok_or(NdjsonError::MissingDelimiter)?;
    if json.contains(&b'\n') {
        return Err(NdjsonError::MultipleLines);
    }
    Ok(serde_json::from_slice(json)?)
}

#[derive(Default)]
struct LineBuffer {
    bytes: Vec<u8>,
    too_long: bool,
}

impl Write for LineBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_NDJSON_LINE_LEN - self.bytes.len() {
            self.too_long = true;
            return Err(io::Error::other("NDJSON line exceeds 1 MiB"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn response_carries_either_result_or_error() {
        #[derive(Debug, Serialize, Deserialize)]
        struct StopResult {
            ok: bool,
        }
        let success = Response::success(7, StopResult { ok: true });
        assert_eq!(
            serde_json::to_value(&success).unwrap(),
            json!({ "jsonrpc": "2.0", "id": 7, "result": { "ok": true } })
        );
        assert!(
            decode_ndjson::<Response<StopResult>>(&encode_ndjson(&success).unwrap())
                .unwrap()
                .into_result()
                .unwrap()
                .ok
        );

        let error = Error {
            code: -32000,
            message: "start failed".into(),
            data: None,
        };
        let failure = Response::<StartResult>::error(RpcId::Null, error.clone());
        assert_eq!(
            serde_json::to_value(&failure).unwrap(),
            json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32000, "message": "start failed" } })
        );
        assert_eq!(
            decode_ndjson::<Response<StartResult>>(&encode_ndjson(&failure).unwrap())
                .unwrap()
                .into_result(),
            Err(error)
        );
        assert!(serde_json::from_value::<Response>(json!({
            "jsonrpc": "2.0", "id": 7, "result": null, "error": { "code": -32000, "message": "failed" }
        }))
        .is_err());
    }

    #[test]
    fn responses_require_ids() {
        assert!(serde_json::from_value::<Response>(json!({
            "jsonrpc": "2.0", "result": null
        }))
        .is_err());
    }

    #[test]
    fn ndjson_enforces_the_size_and_framing() {
        let value = "a".repeat(MAX_NDJSON_LINE_LEN - 2);
        let line = encode_ndjson(&value).unwrap();
        assert_eq!(line.len(), MAX_NDJSON_LINE_LEN + 1);
        assert_eq!(decode_ndjson::<&str>(&line).unwrap(), value);

        assert!(matches!(
            encode_ndjson(&(value + "a")),
            Err(NdjsonError::LineTooLong)
        ));
        let mut oversized = line;
        oversized.insert(1, b'a');
        assert!(matches!(
            decode_ndjson::<Value>(&oversized),
            Err(NdjsonError::LineTooLong)
        ));
        assert!(matches!(
            decode_ndjson::<Value>(b"{}"),
            Err(NdjsonError::MissingDelimiter)
        ));
        assert!(matches!(
            decode_ndjson::<Value>(b"{}\n{}\n"),
            Err(NdjsonError::MultipleLines)
        ));
        assert!(decode_ndjson::<Response>(
            b"{\"jsonrpc\":\"1.0\",\"id\":1,\"result\":{}}\n"
        )
        .is_err());
    }
}
