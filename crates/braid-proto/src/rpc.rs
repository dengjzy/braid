//! JSON-RPC 2.0 messages for the sidecar control socket.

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
pub struct Request {
    jsonrpc: Version,
    pub id: RpcId,
    #[serde(flatten)]
    pub method: RequestMethod,
}

impl Request {
    pub fn new(id: impl Into<RpcId>, method: RequestMethod) -> Self {
        Self {
            jsonrpc: Version::V2,
            id: id.into(),
            method,
        }
    }

    pub fn start(id: impl Into<RpcId>, params: StartParams) -> Self {
        Self::new(id, RequestMethod::Start(params))
    }

    pub fn status(id: impl Into<RpcId>) -> Self {
        Self::new(id, RequestMethod::Status(EmptyParams {}))
    }

    pub fn peers(id: impl Into<RpcId>) -> Self {
        Self::new(id, RequestMethod::Peers(EmptyParams {}))
    }

    pub fn stop(id: impl Into<RpcId>) -> Self {
        Self::new(id, RequestMethod::Stop(EmptyParams {}))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum RequestMethod {
    Start(StartParams),
    Status(EmptyParams),
    Peers(EmptyParams),
    Stop(EmptyParams),
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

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
pub struct Notification {
    jsonrpc: Version,
    #[serde(
        rename = "id",
        default,
        skip_serializing,
        deserialize_with = "reject_notification_id"
    )]
    _id: (),
    #[serde(flatten)]
    pub method: NotificationMethod,
}

impl Notification {
    pub fn event(params: EventNotification) -> Self {
        Self {
            jsonrpc: Version::V2,
            _id: (),
            method: NotificationMethod::Event(params),
        }
    }

    pub fn log(params: LogNotification) -> Self {
        Self {
            jsonrpc: Version::V2,
            _id: (),
            method: NotificationMethod::Log(params),
        }
    }
}

fn reject_notification_id<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("notifications must omit id"))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum NotificationMethod {
    Event(EventNotification),
    Log(LogNotification),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct StartParams {
    pub node_name: String,
    pub state_dir: String,
    pub core_data_addr: SocketAddr,
    #[serde(with = "ipc_token_hex")]
    pub ipc_token_hex: String,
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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct StopResult {
    pub ok: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EventNotification {
    pub kind: EventKind,
    pub message: String,
    pub peers: Vec<PeerEndpoint>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Ready,
    Online,
    Offline,
    PeerChanged,
    PathChanged,
    Error,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct LogNotification {
    pub level: String,
    pub message: String,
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

mod ipc_token_hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(token: &str, serializer: S) -> Result<S::Ok, S::Error> {
        validate(token).map_err(serde::ser::Error::custom)?;
        serializer.serialize_str(token)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<String, D::Error> {
        let token = String::deserialize(deserializer)?;
        validate(&token).map_err(serde::de::Error::custom)?;
        Ok(token)
    }

    fn validate(token: &str) -> Result<(), &'static str> {
        if token.len() == 32
            && token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            Ok(())
        } else {
            Err("ipc_token_hex must be 32 lowercase hexadecimal characters")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn start_request_matches_control_protocol() {
        let expected = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "start",
            "params": {
                "node_name": "laptop",
                "state_dir": "/var/lib/braid/state/tailscale",
                "core_data_addr": "127.0.0.1:54321",
                "ipc_token_hex": "00112233445566778899aabbccddeeff",
                "listen_port": 7733,
                "driver_config": { "mock_loopback": true }
            }
        });
        let params = serde_json::from_value(expected["params"].clone()).unwrap();
        let request = Request::start(1, params);
        let line = encode_ndjson(&request).unwrap();
        assert_eq!(decode_ndjson::<Value>(&line).unwrap(), expected);
        assert_eq!(decode_ndjson::<Request>(&line).unwrap(), request);

        let mut invalid_token = expected;
        invalid_token["params"]["ipc_token_hex"] = json!("00112233445566778899AABBCCDDEEFF");
        assert!(serde_json::from_value::<Request>(invalid_token).is_err());
    }

    #[test]
    fn parameterless_requests_emit_empty_objects() {
        for (name, request) in [
            ("status", Request::status("status-id")),
            ("peers", Request::peers("status-id")),
            ("stop", Request::stop("status-id")),
        ] {
            assert_eq!(
                serde_json::to_value(&request).unwrap(),
                json!({ "jsonrpc": "2.0", "id": "status-id", "method": name, "params": {} })
            );
            let line = encode_ndjson(&request).unwrap();
            assert_eq!(decode_ndjson::<Request>(&line).unwrap(), request);
        }
    }

    #[test]
    fn response_carries_either_result_or_error() {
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
    fn requests_and_responses_require_ids() {
        assert!(serde_json::from_value::<Request>(json!({
            "jsonrpc": "2.0", "method": "status", "params": {}
        }))
        .is_err());
        assert!(serde_json::from_value::<Response>(json!({
            "jsonrpc": "2.0", "result": null
        }))
        .is_err());
    }

    #[test]
    fn notifications_have_no_id() {
        let notification = Notification::event(EventNotification {
            kind: EventKind::PathChanged,
            message: "using relay".into(),
            peers: vec![],
        });
        let mut value = serde_json::to_value(&notification).unwrap();
        assert_eq!(
            value,
            json!({ "jsonrpc": "2.0", "method": "event", "params": {
                "kind": "path_changed", "message": "using relay", "peers": []
            } })
        );
        assert_eq!(
            serde_json::from_value::<Notification>(value.clone()).unwrap(),
            notification
        );
        value["id"] = Value::Null;
        assert!(serde_json::from_value::<Notification>(value.clone()).is_err());
        value["id"] = json!(1);
        assert!(serde_json::from_value::<Notification>(value).is_err());

        let log = Notification::log(LogNotification {
            level: "info".into(),
            message: "first line\nsecond line".into(),
        });
        let line = encode_ndjson(&log).unwrap();
        assert_eq!(decode_ndjson::<Notification>(&line).unwrap(), log);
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
        assert!(decode_ndjson::<Request>(
            b"{\"jsonrpc\":\"1.0\",\"id\":1,\"method\":\"status\",\"params\":{}}\n"
        )
        .is_err());
    }
}
