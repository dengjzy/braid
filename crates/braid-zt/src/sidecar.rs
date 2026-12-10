// Kept identical in the three standalone Rust sidecar packages. See Phase 0 notes.
use crate::{driver, DRIVER};
use anyhow::{anyhow, ensure, Context, Result};
use braid_proto::{
    ipc::{IpcDatagram, IpcDatagramRef, FLAG_TCP_FALLBACK, IPC_TOKEN_LEN, MAX_IPC_PAYLOAD},
    rpc::{
        self, DriverCapabilities, EventKind, EventNotification, LogNotification, Notification,
        PeersResult, Request, RequestMethod, Response, RpcId, StartParams, StartResult,
        StatusResult, StopResult, MAX_NDJSON_LINE_LEN,
    },
};
use clap::Parser;
use serde::Serialize;
use serde_json::Value;
use std::{future::pending, io, net::SocketAddr, path::PathBuf};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::UdpSocket,
    sync::oneshot,
    task::JoinHandle,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(long, required_unless_present = "self_test")]
    control_sock: Option<PathBuf>,
    #[arg(long)]
    self_test: bool,
}

pub async fn run() -> Result<()> {
    let args = Args::parse();
    if args.self_test {
        let core = UdpSocket::bind("127.0.0.1:0").await?;
        let sidecar = UdpSocket::bind("127.0.0.1:0").await?;
        sidecar.connect(core.local_addr()?).await?;
        let token = [0x5a; IPC_TOKEN_LEN];
        let frame = IpcDatagram {
            token,
            flags: 0,
            peer_addr: core.local_addr()?,
            payload: vec![42],
        };
        sidecar.send(&frame.encode()?).await?;
        let mut buf = [0; 64];
        let (n, addr) =
            tokio::time::timeout(std::time::Duration::from_secs(2), core.recv_from(&mut buf))
                .await??;
        ensure!(
            addr == sidecar.local_addr()?
                && IpcDatagram::decode_with_token(&buf[..n], &token)? == frame,
            "loopback IPC self-test failed"
        );
        println!(
            "{DRIVER} sidecar {VERSION}: loopback IPC OK; {}",
            driver::self_test().await?
        );
        return Ok(());
    }
    let path = args.control_sock.expect("required by clap");
    #[cfg(unix)]
    let stream = tokio::net::UnixStream::connect(path)
        .await
        .context("connect control socket")?;
    #[cfg(windows)]
    let stream = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(path)
        .context("connect control pipe")?;
    serve(stream).await
}

// Receive must be cancellation-safe: the bridge selects it against core IPC reads.
#[async_trait::async_trait]
pub trait Underlay: Send {
    async fn send_to(&mut self, payload: &[u8], peer: SocketAddr) -> io::Result<()>;
    async fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
    async fn shutdown(&mut self) {}
}

pub struct Backend {
    pub addr: SocketAddr,
    pub detail: &'static str,
    pub socket: Box<dyn Underlay>,
}

#[async_trait::async_trait]
impl Underlay for UdpSocket {
    async fn send_to(&mut self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        // Mock mode must never send traffic off-host.
        if !peer.ip().is_loopback() {
            return Ok(());
        }
        UdpSocket::send_to(self, payload, peer).await.map(|_| ())
    }

    async fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        UdpSocket::recv_from(self, buf).await
    }
}

async fn open_mock(params: &StartParams) -> Result<Backend> {
    let bind = match params.driver_config.get("mock_bind_addr") {
        None => SocketAddr::from(([127, 0, 0, 1], params.listen_port)),
        Some(Value::String(addr)) => addr.parse().context("invalid mock_bind_addr")?,
        Some(_) => return Err(anyhow!("mock_bind_addr must be a socket address string")),
    };
    ensure!(bind.ip().is_loopback(), "mock_bind_addr must be loopback");
    let socket = UdpSocket::bind(bind).await.context("bind mock underlay")?;
    Ok(Backend {
        addr: socket.local_addr()?,
        detail: "mock_loopback",
        socket: Box::new(socket),
    })
}

struct Session {
    info: StartResult,
    detail: &'static str,
    stop: oneshot::Sender<()>,
    worker: JoinHandle<io::Result<()>>,
}

impl Session {
    async fn start(params: StartParams) -> Result<Self> {
        ensure!(
            params.core_data_addr.ip() == std::net::Ipv4Addr::LOCALHOST
                && params.core_data_addr.port() != 0,
            "core_data_addr must be 127.0.0.1 with a nonzero port"
        );
        let mut token = [0; IPC_TOKEN_LEN];
        hex::decode_to_slice(&params.ipc_token_hex, &mut token).context("invalid IPC token")?;
        let ipc = UdpSocket::bind("127.0.0.1:0")
            .await
            .context("bind IPC UDP socket")?;
        // Kernel filters by the expected core endpoint, independently of the token check.
        ipc.connect(params.core_data_addr)
            .await
            .context("connect IPC UDP socket")?;
        let sidecar_data_addr = ipc.local_addr()?;
        let mut backend = match params.driver_config.get("mock_loopback") {
            Some(Value::Bool(true)) => open_mock(&params).await?,
            Some(Value::Bool(false)) | None => driver::open(&params).await?,
            _ => return Err(anyhow!("mock_loopback must be a boolean")),
        };
        let (stop, mut stopped) = oneshot::channel();
        let info = StartResult {
            driver: DRIVER.into(),
            version: VERSION.into(),
            sidecar_data_addr,
            self_underlay_ip: backend.addr.ip(),
            listen_port: backend.addr.port(),
            capabilities: DriverCapabilities {
                udp: true,
                tcp_fallback: false,
                userspace_no_tun: true,
            },
        };
        let detail = backend.detail;
        let worker = tokio::spawn(async move {
            let result = tokio::select! {
                _ = &mut stopped => Ok(()),
                result = bridge(&ipc, &mut *backend.socket, token) => result,
            };
            backend.socket.shutdown().await;
            result
        });
        Ok(Self {
            info,
            detail,
            stop,
            worker,
        })
    }

    async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.worker.await;
    }
}

async fn bridge(
    ipc: &UdpSocket,
    underlay: &mut dyn Underlay,
    token: [u8; IPC_TOKEN_LEN],
) -> io::Result<()> {
    // Large enough for the entire UDP datagram on either family: never turn a
    // truncated oversized packet into an apparently valid payload.
    let mut from_core = vec![0; 65536];
    let mut from_peer = vec![0; 65536];
    loop {
        tokio::select! {
            received = ipc.recv(&mut from_core) => {
                let n = match received {
                    Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => continue,
                    result => result?,
                };
                let Ok(frame) = IpcDatagramRef::decode_with_token(&from_core[..n], &token) else { continue };
                if frame.flags & FLAG_TCP_FALLBACK == 0 {
                    // UDP delivery errors (e.g. unreachable peers) are packet loss,
                    // not a reason to kill the control session.
                    let _ = underlay.send_to(frame.payload, frame.peer_addr).await;
                }
            }
            received = underlay.recv_from(&mut from_peer) => {
                let (n, peer_addr) = received?;
                if n <= MAX_IPC_PAYLOAD {
                    let frame = IpcDatagram { token, flags: 0, peer_addr, payload: from_peer[..n].to_vec() };
                    if let Ok(frame) = frame.encode() {
                        let _ = ipc.send(&frame).await;
                    }
                }
            }
        }
    }
}

async fn write_message(out: &mut (impl AsyncWrite + Unpin), msg: &impl Serialize) -> Result<()> {
    out.write_all(&rpc::encode_ndjson(msg)?).await?;
    out.flush().await?;
    Ok(())
}

async fn error(
    out: &mut (impl AsyncWrite + Unpin),
    id: RpcId,
    code: i64,
    message: impl Into<String>,
) -> Result<()> {
    write_message(
        out,
        &Response::<Value>::error(
            id,
            rpc::Error {
                code,
                message: message.into(),
                data: None,
            },
        ),
    )
    .await
}

async fn event(
    out: &mut (impl AsyncWrite + Unpin),
    kind: EventKind,
    message: String,
) -> Result<()> {
    write_message(
        out,
        &Notification::event(EventNotification {
            kind,
            message,
            peers: vec![],
        }),
    )
    .await
}

async fn serve(stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
    let (read, mut out) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let mut session: Option<Session> = None;
    let result = control(&mut read, &mut out, &mut session).await;
    if let Some(session) = session {
        session.shutdown().await;
    }
    result
}

async fn control(
    read: &mut BufReader<impl AsyncRead + Unpin>,
    out: &mut (impl AsyncWrite + Unpin),
    session: &mut Option<Session>,
) -> Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut bounded = (&mut *read).take((MAX_NDJSON_LINE_LEN + 1) as u64);
        let n = tokio::select! {
            n = bounded.read_until(b'\n', &mut line) => n?,
            _ = async {
                match session.as_mut() {
                    Some(running) => { let _ = (&mut running.worker).await; },
                    None => pending::<()>().await,
                }
            } => {
                // Exit rather than restarting a partially read NDJSON frame or
                // retaining a broken engine; core can respawn the sidecar.
                *session = None;
                event(out, EventKind::Offline, "underlay receive task ended".into()).await?;
                return Err(anyhow!("underlay receive task ended"));
            }
        };
        if n == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            error(out, RpcId::Null, -32700, "invalid NDJSON framing").await?;
            return Ok(());
        }
        let request: Request = match rpc::decode_ndjson(&line) {
            Ok(request) => request,
            Err(_) => {
                let (id, code, message) = classify_error(&line);
                error(out, id, code, message).await?;
                continue;
            }
        };
        let id = request.id;
        match request.method {
            RequestMethod::Start(params) if session.is_none() => match Session::start(params).await
            {
                Ok(running) => {
                    *session = Some(running);
                    let running = session.as_ref().unwrap();
                    write_message(out, &Response::success(id, &running.info)).await?;
                    write_message(
                        out,
                        &Notification::log(LogNotification {
                            level: "info".into(),
                            message: format!("{} UDP listener ready", running.detail),
                        }),
                    )
                    .await?;
                    event(out, EventKind::Ready, format!("{} ready", running.detail)).await?;
                }
                Err(err) => error(out, id, -32000, err.to_string()).await?,
            },
            RequestMethod::Start(_) => error(out, id, -32000, "already started").await?,
            RequestMethod::Status(_) => {
                let result = if let Some(running) = session.as_ref() {
                    StatusResult {
                        online: true,
                        self_underlay_ip: running.info.self_underlay_ip,
                        sidecar_data_addr: running.info.sidecar_data_addr,
                        version: VERSION.into(),
                        detail: running.detail.into(),
                        key_expiry: None,
                    }
                } else {
                    StatusResult {
                        online: false,
                        self_underlay_ip: [0, 0, 0, 0].into(),
                        sidecar_data_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
                        version: VERSION.into(),
                        detail: "not started".into(),
                        key_expiry: None,
                    }
                };
                write_message(out, &Response::success(id, result)).await?;
            }
            RequestMethod::Peers(_) => {
                write_message(out, &Response::success(id, PeersResult { peers: vec![] })).await?
            }
            RequestMethod::Stop(_) => {
                write_message(out, &Response::success(id, StopResult { ok: true })).await?;
                return Ok(());
            }
        }
    }
}

fn classify_error(line: &[u8]) -> (RpcId, i64, &'static str) {
    let Ok(value) = rpc::decode_ndjson::<Value>(line) else {
        return (RpcId::Null, -32700, "parse error");
    };
    let id = value
        .get("id")
        .cloned()
        .and_then(|id| serde_json::from_value::<RpcId>(id).ok());
    match (
        value.get("jsonrpc").and_then(Value::as_str),
        id,
        value.get("method").and_then(Value::as_str),
    ) {
        (Some("2.0"), Some(id), Some("start" | "status" | "peers" | "stop")) => {
            (id, -32602, "invalid params")
        }
        (Some("2.0"), Some(id), Some(_)) => (id, -32601, "method not found"),
        _ => (RpcId::Null, -32600, "invalid request"),
    }
}
