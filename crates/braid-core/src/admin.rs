//! Local JSON-RPC administration over a Unix domain socket or Windows named pipe.

use crate::config::DriverKind;
use crate::engine::{EngineHandle, PingRound};
use crate::transport::read_ndjson_line;
use anyhow::{bail, ensure, Context, Result};
use braid_proto::rpc::{decode_ndjson, encode_ndjson, Error, Response, RpcId};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{chown, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinHandle, JoinSet};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
use windows::{connect, AdminListener};

const MAX_CLIENTS: usize = 32;

/// Where a serviced node puts its socket, so the CLI finds it regardless of HOME.
#[cfg(unix)]
pub const SERVICE_SOCKET: &str = "/var/run/braid/admin.sock";
#[cfg(windows)]
pub const SERVICE_SOCKET: &str = r"\\.\pipe\braid-admin";

#[cfg(unix)]
pub fn default_socket_path() -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime).join("braid/admin.sock"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".braid/sock/admin.sock"));
    }
    candidates.push(PathBuf::from(SERVICE_SOCKET));
    candidates
        .iter()
        .find(|path| path.exists())
        .cloned()
        .or_else(|| candidates.into_iter().next())
        .unwrap_or_else(|| PathBuf::from("sock/admin.sock"))
}

#[cfg(windows)]
pub fn default_socket_path() -> PathBuf {
    PathBuf::from(SERVICE_SOCKET)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AdminRequest {
    jsonrpc: String,
    id: RpcId,
    method: String,
    #[serde(default)]
    params: Value,
}

pub struct AdminServer {
    task: JoinHandle<()>,
    #[cfg(unix)]
    _socket: SocketFile,
}

#[derive(Deserialize, Serialize)]
pub struct PingResult {
    pub peer: String,
    pub rounds: Vec<PingRound>,
}

impl AdminServer {
    #[cfg(unix)]
    pub async fn start(path: impl AsRef<Path>, engine: EngineHandle) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            // 0755 so the operator can traverse to the socket; the socket itself is 0600.
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(parent)?;
        }
        let listener = bind(path)
            .await
            .with_context(|| format!("bind admin socket {}", path.display()))?;
        let metadata = fs::symlink_metadata(path)?;
        let socket = SocketFile {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        // A root daemon started through sudo should answer the user who started it,
        // not lock every CLI command behind another sudo.
        let owners = socket_owners(metadata.uid(), path);
        let task = tokio::spawn(serve(AdminListener { listener, owners }, engine));
        Ok(Self {
            task,
            _socket: socket,
        })
    }

    #[cfg(windows)]
    pub async fn start(path: impl AsRef<Path>, engine: EngineHandle) -> Result<Self> {
        let path = path.as_ref();
        let listener = AdminListener::bind(path)
            .with_context(|| format!("bind admin pipe {}", path.display()))?;
        Ok(Self {
            task: tokio::spawn(serve(listener, engine)),
        })
    }
}

impl Drop for AdminServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(unix)]
struct SocketFile {
    path: PathBuf,
    device: u64,
    inode: u64,
}

#[cfg(unix)]
impl SocketFile {
    fn matches(&self, meta: &fs::Metadata) -> bool {
        meta.file_type().is_socket() && meta.dev() == self.device && meta.ino() == self.inode
    }
}

#[cfg(unix)]
impl Drop for SocketFile {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|meta| self.matches(&meta)) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
async fn bind(path: &Path) -> io::Result<UnixListener> {
    let original = match UnixListener::bind(path) {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => error,
        result => return result,
    };
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() {
        return Err(original);
    }
    match UnixStream::connect(path).await {
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
        _ => return Err(original),
    }
    let current = fs::symlink_metadata(path)?;
    if current.file_type().is_socket()
        && current.dev() == metadata.dev()
        && current.ino() == metadata.ino()
    {
        fs::remove_file(path)?;
    }
    UnixListener::bind(path)
}

/// uids allowed to talk to the socket: the daemon's, plus the invoking user under sudo.
#[cfg(unix)]
fn socket_owners(daemon_uid: u32, path: &Path) -> Vec<u32> {
    let mut owners = vec![daemon_uid];
    if daemon_uid == 0 {
        // SUDO_UID covers `sudo braid up`; BRAID_OPERATOR_UID is baked into the unit
        // at install time so the CLI keeps working when a service owns the process.
        let operator = ["SUDO_UID", "BRAID_OPERATOR_UID"].iter().find_map(|name| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
        });
        if let Some(uid) = operator {
            if uid != 0 && chown(path, Some(uid), None).is_ok() {
                owners.push(uid);
            }
        }
    }
    owners
}

#[cfg(unix)]
struct AdminListener {
    listener: UnixListener,
    owners: Vec<u32>,
}

#[cfg(unix)]
impl AdminListener {
    async fn accept(&mut self) -> io::Result<Option<UnixStream>> {
        let (stream, _) = self.listener.accept().await?;
        let allowed = stream
            .peer_cred()
            .is_ok_and(|credential| self.owners.contains(&credential.uid()));
        Ok(allowed.then_some(stream))
    }
}

#[cfg(unix)]
async fn connect(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path).await
}

async fn serve(mut listener: AdminListener, engine: EngineHandle) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = clients.join_next(), if !clients.is_empty() => {}
            connection = listener.accept(), if clients.len() < MAX_CLIENTS => match connection {
                Ok(Some(stream)) => {
                    let engine = engine.clone();
                    clients.spawn(async move {
                        if let Err(error) = serve_client(stream, engine).await {
                            tracing::debug!(%error, "admin client disconnected");
                        }
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, "admin accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
}

async fn serve_client(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    engine: EngineHandle,
) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    while read_ndjson_line(&mut stream, &mut line).await? {
        let response = match decode_ndjson::<AdminRequest>(&line) {
            Ok(request) if request.jsonrpc == "2.0" => dispatch(&engine, request).await,
            _ => rpc_error(RpcId::Null, -32600, "invalid JSON-RPC request"),
        };
        stream.write_all(&encode_ndjson(&response)?).await?;
        line.clear();
    }
    Ok(())
}

async fn dispatch(engine: &EngineHandle, request: AdminRequest) -> Response {
    let id = request.id;
    let params = request.params;
    let result = match request.method.as_str() {
        "status" => engine.status().await.and_then(encode_value),
        "membership" => engine.membership(params).await,
        "components" => engine.components().await.and_then(encode_value),
        "diagnostics" => engine.diagnostics().await.and_then(encode_value),
        "updates" => engine.updates_status().await.and_then(encode_value),
        "check_updates" => engine.scan_updates().await.and_then(encode_value),
        "logs" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Params {
                limit: Option<usize>,
                level: Option<crate::diagnostics::Level>,
                debug_minutes: Option<u64>,
            }
            let Ok(params) = parameters::<Params>(params) else {
                return rpc_error(id, -32602, "invalid log parameters");
            };
            let limit = params.limit.unwrap_or(50);
            if !(1..=crate::diagnostics::HISTORY).contains(&limit) {
                return rpc_error(id, -32602, "limit must be 1..=512");
            }
            if let Some(minutes) = params.debug_minutes {
                if let Err(err) = engine.log.set_debug(minutes) {
                    return rpc_error(id, -32602, err.to_string());
                }
            }
            encode_value(engine.logs(limit, params.level.unwrap_or_default()))
        }
        "probe_all" => {
            if parameters::<EmptyParams>(params).is_err() {
                return rpc_error(id, -32602, "expected no probe parameters");
            }
            engine
                .trigger_probe_all()
                .await
                .map(|()| json!({ "ok": true }))
        }
        "wake" | "sleep" => {
            let Ok(params) = parameters::<DriverParams>(params) else {
                return rpc_error(id, -32602, "expected a driver name");
            };
            let result = if request.method == "wake" {
                engine.wake_driver(params.driver).await
            } else {
                engine.sleep_driver(params.driver).await
            };
            result.map(|()| json!({ "ok": true }))
        }
        "events" => {
            let Ok(params) = parameters::<EventsParams>(params) else {
                return rpc_error(id, -32602, "invalid events parameters");
            };
            engine
                .events(params.limit.unwrap_or(50))
                .await
                .and_then(encode_value)
        }
        "ping" => {
            let Ok(params) = parameters::<PingParams>(params) else {
                return rpc_error(
                    id,
                    -32602,
                    "expected a peer and an optional count from 1 to 100",
                );
            };
            let count = params.count.unwrap_or(3);
            if !(1..=100).contains(&count) {
                return rpc_error(id, -32602, "count must be between 1 and 100");
            }
            let mut rounds = Vec::with_capacity(count);
            for _ in 0..count {
                match engine.ping(&params.peer).await {
                    Ok(round) => rounds.push(round),
                    Err(error) => return rpc_error(id, -32000, error.to_string()),
                }
            }
            encode_value(PingResult {
                peer: params.peer,
                rounds,
            })
        }
        _ => return rpc_error(id, -32601, "unknown admin method"),
    };
    match result {
        Ok(value) => Response::success(id, value),
        Err(error) => rpc_error(id, -32000, error.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DriverParams {
    driver: DriverKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsParams {
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PingParams {
    peer: String,
    count: Option<usize>,
}

fn parameters<T: DeserializeOwned>(params: Value) -> serde_json::Result<T> {
    serde_json::from_value(if params.is_null() { json!({}) } else { params })
}

fn encode_value<T: Serialize>(value: T) -> Result<Value> {
    Ok(serde_json::to_value(value)?)
}

fn rpc_error(id: RpcId, code: i64, message: impl Into<String>) -> Response {
    Response::error(
        id,
        Error {
            code,
            message: message.into(),
            data: None,
        },
    )
}

pub async fn call<T: DeserializeOwned>(path: &Path, method: &str, params: Value) -> Result<T> {
    let stream = connect(path)
        .await
        .with_context(|| format!("connect to Braid admin endpoint {}", path.display()))?;
    let mut stream = BufReader::new(stream);
    let request = AdminRequest {
        jsonrpc: "2.0".into(),
        id: 1.into(),
        method: method.into(),
        params,
    };
    stream.write_all(&encode_ndjson(&request)?).await?;
    let mut line = Vec::new();
    ensure!(
        read_ndjson_line(&mut stream, &mut line).await?,
        "Braid closed the admin connection without a response"
    );
    let response = decode_ndjson::<Response>(&line)?;
    ensure!(response.id == request.id, "unexpected admin response ID");
    match response.into_result() {
        Ok(value) => Ok(serde_json::from_value(value)?),
        Err(error) => bail!("{}", error.message),
    }
}
