//! Direct UDP and transport configuration. The source-only supervisor and all
//! channel IPC are excluded from the single-process build.

use braid_proto::rpc::StartResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::PathBuf;

use tokio::net::UdpSocket;

pub const BRAID_FWMARK: u32 = 0x52a1d;

pub struct DirectTransport {
    socket: UdpSocket,
    dual_stack: bool,
}

impl DirectTransport {
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let dual_stack = addr.ip() == Ipv6Addr::UNSPECIFIED;
        let socket = if dual_stack {
            let socket = socket2::Socket::new(
                socket2::Domain::IPV6,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )?;
            socket.set_only_v6(false)?;
            socket.set_nonblocking(true)?;
            socket.bind(&addr.into())?;
            UdpSocket::from_std(socket.into())?
        } else {
            UdpSocket::bind(addr).await?
        };
        #[cfg(target_os = "linux")]
        if let Err(error) = socket2::SockRef::from(&socket).set_mark(BRAID_FWMARK) {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
        }
        Ok(Self { socket, dual_stack })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    #[cfg(target_os = "macos")]
    pub fn bind_to_interface(&self, if_index: Option<NonZeroU32>) -> io::Result<()> {
        let socket = socket2::SockRef::from(&self.socket);
        if self.local_addr()?.is_ipv6() {
            // XNU routes AF_INET6 UDP options through ip6_ctloutput.
            // IPV6_BOUND_IF pins the shared PCB, including v4-mapped traffic.
            socket.bind_device_by_index_v6(if_index)?;
        } else {
            socket.bind_device_by_index_v4(if_index)?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn bind_to_interface(&self, _if_index: Option<NonZeroU32>) -> io::Result<()> {
        Ok(())
    }

    pub async fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        let addr = match addr {
            SocketAddr::V4(ipv4) if self.dual_stack => {
                SocketAddr::new(ipv4.ip().to_ipv6_mapped().into(), ipv4.port())
            }
            addr => addr,
        };
        self.socket.send_to(packet, addr).await
    }

    pub async fn recv_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let (len, addr) = self.socket.recv_from(buffer).await?;
        let addr = match addr {
            SocketAddr::V6(ipv6) => ipv6
                .ip()
                .to_ipv4_mapped()
                .map_or(addr, |ip| SocketAddr::new(ip.into(), ipv6.port())),
            addr => addr,
        };
        Ok((len, addr))
    }
}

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

/// Compatibility options. Embedded channels use only their node, state,
/// port and driver settings. An executable pin cannot be honored in-process.
#[derive(Clone)]
pub struct SidecarOptions {
    pub binary: PathBuf,
    pub sha256: Option<String>,
    pub socket_dir: PathBuf,
    pub node_name: String,
    pub state_dir: PathBuf,
    pub listen_port: u16,
    pub driver_config: Map<String, Value>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SidecarSnapshot {
    pub pid: Option<u32>,
    pub start: Option<StartResult>,
    pub restart_count: u64,
    pub restart_delay_ms: Option<u64>,
    pub last_error: Option<String>,
    pub sha256: Option<String>,
    /// Credential expiry reported by the engine (RFC 3339), when it has one.
    pub key_expiry: Option<String>,
}

#[cfg(not(feature = "embedded"))]
pub use sidecar::SidecarSupervisor;

#[cfg(not(feature = "embedded"))]
mod sidecar {
    use super::{io, read_ndjson_line, SidecarOptions, SidecarSnapshot, SocketAddr, UdpSocket};
    use anyhow::{anyhow, bail, ensure, Context, Result};
    use braid_proto::ipc::{IpcDatagram, IPC_TOKEN_LEN, IPV6_HEADER_LEN, MAX_IPC_PAYLOAD};
    use braid_proto::rpc::{
        decode_ndjson, encode_ndjson, EventKind, EventNotification, Notification, PeersResult,
        Request, Response, StartParams, StartResult, StatusResult, StopResult,
    };
    use rand::{rngs::OsRng, RngCore};
    use serde::de::DeserializeOwned;
    use sha2::{Digest, Sha256};
    use std::future::Future;
    use std::net::Ipv4Addr;
    use std::ops::ControlFlow;
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    #[cfg(windows)]
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    #[cfg(unix)]
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
    #[cfg(windows)]
    use tokio::net::windows::named_pipe::{NamedPipeServer as ControlStream, ServerOptions};
    #[cfg(unix)]
    use tokio::net::{UnixListener, UnixStream as ControlStream};
    use tokio::process::{Child, Command};
    use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
    use tokio::time::{sleep, timeout, Instant};

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
    const START_TIMEOUT: Duration = Duration::from_secs(30);
    const RPC_TIMEOUT: Duration = Duration::from_secs(5);
    const STOP_TIMEOUT: Duration = Duration::from_secs(3);
    const MIN_RESTART_DELAY: Duration = Duration::from_secs(1);
    const MAX_RESTART_DELAY: Duration = Duration::from_secs(60);

    struct SidecarState {
        info: SidecarSnapshot,
        data: Option<DataEndpoint>,
    }

    #[derive(Clone, Copy)]
    struct DataEndpoint {
        addr: SocketAddr,
        token: [u8; IPC_TOKEN_LEN],
    }

    /// Owns one loopback UDP socket and a task that starts and monitors the child.
    pub struct SidecarSupervisor {
        udp: UdpSocket,
        state: watch::Receiver<SidecarState>,
        notices: Mutex<broadcast::Receiver<Notification>>,
        requests: mpsc::Sender<Call>,
        next_id: AtomicU64,
        commands: mpsc::UnboundedSender<SupervisorCommand>,
        completion: watch::Receiver<Option<Result<(), String>>>,
    }

    impl SidecarSupervisor {
        /// Set up local IPC before launching the child.
        /// Startup and restarts are visible through the snapshot and notifications.
        pub async fn spawn(options: SidecarOptions) -> Result<Self> {
            let mut state_dir = std::fs::DirBuilder::new();
            state_dir.recursive(true);
            #[cfg(unix)]
            state_dir.mode(0o700);
            state_dir.create(&options.state_dir).with_context(|| {
                format!(
                    "creating sidecar state directory {}",
                    options.state_dir.display()
                )
            })?;
            #[cfg(unix)]
            let (listener, location) = {
                std::fs::create_dir_all(&options.socket_dir)
                    .context("creating sidecar socket directory")?;
                let location = tempfile::Builder::new()
                    .prefix("br-")
                    .permissions(std::fs::Permissions::from_mode(0o700))
                    .tempdir_in(&options.socket_dir)
                    .context("creating private sidecar socket directory")?;
                std::fs::set_permissions(location.path(), std::fs::Permissions::from_mode(0o700))?;
                let listener = UnixListener::bind(location.path().join("c"))
                    .context("binding sidecar control socket")?;
                (listener, location)
            };
            let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let (state_tx, state) = watch::channel(SidecarState {
                info: SidecarSnapshot {
                    sha256: options.sha256.clone(),
                    ..SidecarSnapshot::default()
                },
                data: None,
            });
            let (notices_tx, notices) = broadcast::channel(128);
            let (requests, requests_rx) = mpsc::channel(32);
            let (commands, commands_rx) = mpsc::unbounded_channel();
            let (completion_tx, completion) = watch::channel(None);
            let task = SupervisorTask {
                options,
                #[cfg(unix)]
                listener,
                #[cfg(unix)]
                location,
                core_data_addr: udp.local_addr()?,
                state: state_tx,
                notices: notices_tx,
                requests: requests_rx,
                commands: commands_rx,
            };
            tokio::spawn(async move {
                let result = task.run().await.map_err(|err| format!("{err:#}"));
                completion_tx.send_replace(Some(result));
            });
            Ok(Self {
                udp,
                state,
                notices: Mutex::new(notices),
                requests,
                next_id: AtomicU64::new(2),
                commands,
                completion,
            })
        }

        pub fn snapshot(&self) -> SidecarSnapshot {
            self.state.borrow().info.clone()
        }

        pub fn local_addr(&self) -> io::Result<SocketAddr> {
            self.udp.local_addr()
        }

        pub async fn status(&self) -> Result<StatusResult> {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            self.call(Request::status(id)).await
        }

        pub async fn peers(&self) -> Result<PeersResult> {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            self.call(Request::peers(id)).await
        }

        /// Restart immediately and acknowledge only this launch's completed start RPC.
        pub async fn reload(
            &self,
            new_sha256: Option<String>,
            ready_timeout: Duration,
        ) -> Result<SidecarSnapshot> {
            let (ready, result) = oneshot::channel();
            self.commands
                .send(SupervisorCommand::Reload { new_sha256, ready })
                .map_err(|_| anyhow!("sidecar supervisor exited"))?;
            timeout(ready_timeout, result)
                .await
                .context("sidecar reload timed out")?
                .context("sidecar reload interrupted")?
        }

        pub async fn stop(&self) -> Result<()> {
            let _ = self.commands.send(SupervisorCommand::Stop);
            let mut completion = self.completion.clone();
            loop {
                if let Some(result) = completion.borrow_and_update().clone() {
                    return result.map_err(anyhow::Error::msg);
                }
                completion
                    .changed()
                    .await
                    .context("sidecar supervisor exited")?;
            }
        }

        pub async fn send_to(
            &self,
            payload: &[u8],
            peer_addr: SocketAddr,
            flags: u8,
        ) -> Result<usize> {
            let endpoint = self.endpoint()?;
            let bytes = IpcDatagram {
                token: endpoint.token,
                flags,
                peer_addr,
                payload: payload.to_vec(),
            }
            .encode()?;
            self.udp.send_to(&bytes, endpoint.addr).await?;
            Ok(payload.len())
        }

        /// Discard invalid frames and accept traffic only from the current child.
        pub async fn recv(&self) -> Result<IpcDatagram> {
            let mut bytes = [0; IPV6_HEADER_LEN + MAX_IPC_PAYLOAD + 1];
            loop {
                let (len, addr) = self.udp.recv_from(&mut bytes).await?;
                let Some(endpoint) = self
                    .state
                    .borrow()
                    .data
                    .filter(|endpoint| endpoint.addr == addr)
                else {
                    continue;
                };
                if let Ok(frame) = IpcDatagram::decode_with_token(&bytes[..len], &endpoint.token) {
                    return Ok(frame);
                }
            }
        }

        pub async fn recv_notification(&self) -> Option<Notification> {
            let mut notices = self.notices.lock().await;
            loop {
                match notices.recv().await {
                    Ok(notification) => return Some(notification),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }

        fn endpoint(&self) -> Result<DataEndpoint> {
            self.state.borrow().data.context("sidecar is offline")
        }

        async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
            self.endpoint()?;
            let (reply, result) = oneshot::channel();
            let response = timeout(RPC_TIMEOUT, async {
                self.requests
                    .send(Call { request, reply })
                    .await
                    .map_err(|_| anyhow!("sidecar supervisor exited"))?;
                result.await.context("sidecar control connection closed")?
            })
            .await
            .context("sidecar RPC timed out")??;
            result_from_response(response)
        }
    }

    impl Drop for SidecarSupervisor {
        fn drop(&mut self) {
            let _ = self.commands.send(SupervisorCommand::Stop);
        }
    }

    struct Call {
        request: Request,
        reply: oneshot::Sender<Result<Response>>,
    }

    enum SupervisorCommand {
        Stop,
        Reload {
            new_sha256: Option<String>,
            ready: oneshot::Sender<Result<SidecarSnapshot>>,
        },
    }

    struct SupervisorTask {
        options: SidecarOptions,
        #[cfg(unix)]
        listener: UnixListener,
        #[cfg(unix)]
        location: TempDir,
        core_data_addr: SocketAddr,
        state: watch::Sender<SidecarState>,
        notices: broadcast::Sender<Notification>,
        requests: mpsc::Receiver<Call>,
        commands: mpsc::UnboundedReceiver<SupervisorCommand>,
    }

    impl SupervisorTask {
        async fn run(mut self) -> Result<()> {
            let mut delay = MIN_RESTART_DELAY;
            let mut awaiting_start: Option<oneshot::Sender<Result<SidecarSnapshot>>> = None;
            loop {
                let launch = Launch {
                    options: &self.options,
                    #[cfg(unix)]
                    listener: &self.listener,
                    #[cfg(unix)]
                    control_path: self.location.path().join("c"),
                    core_data_addr: self.core_data_addr,
                    state: &self.state,
                    notices: &self.notices,
                };
                let outcome = match launch.run(&mut self.commands).await {
                    Ok(ControlFlow::Continue((mut child, mut control))) => {
                        if let Some(reply) = awaiting_start.take() {
                            let _ = reply.send(Ok(self.state.borrow().info.clone()));
                        }
                        let running_since = Instant::now();
                        match self.serve(&mut child, &mut control).await {
                            Ok(command) => {
                                self.state.send_modify(|state| state.data = None);
                                let stopped =
                                    stop_child(&mut child, &mut control, &self.notices).await;
                                self.clear_child();
                                if matches!(command, SupervisorCommand::Stop) {
                                    return stopped;
                                }
                                // stop_child force-terminates after a failed graceful stop.
                                if let Err(error) = stopped {
                                    ensure!(
                                        child.try_wait()?.is_some(),
                                        "could not stop sidecar for reload: {error:#}"
                                    );
                                    tracing::warn!(%error, "sidecar graceful stop during reload failed");
                                }
                                Ok(command)
                            }
                            Err(err) => {
                                let _ = child.kill().await;
                                if running_since.elapsed() >= MAX_RESTART_DELAY {
                                    delay = MIN_RESTART_DELAY;
                                }
                                Err(err)
                            }
                        }
                    }
                    Ok(ControlFlow::Break(command)) => Ok(command),
                    Err(err) => Err(err),
                };
                let command = match outcome {
                    Ok(command) => command,
                    Err(error) => {
                        let message = format!("{error:#}");
                        self.state.send_modify(|state| {
                            state.data = None;
                            state.info.start = None;
                            state.info.pid = None;
                            state.info.restart_delay_ms = Some(delay.as_millis() as u64);
                            state.info.last_error = Some(message.clone());
                        });
                        if let Some(reply) = awaiting_start.take() {
                            let _ = reply.send(Err(error));
                        }
                        let _ = self.notices.send(Notification::event(EventNotification {
                            kind: EventKind::Offline,
                            message,
                            peers: vec![],
                        }));
                        tokio::select! {
                            biased;
                            command = self.commands.recv() => command.unwrap_or(SupervisorCommand::Stop),
                            _ = sleep(delay) => {
                                self.state.send_modify(|state| {
                                    state.info.restart_count += 1;
                                    state.info.restart_delay_ms = None;
                                });
                                delay = (delay * 2).min(MAX_RESTART_DELAY);
                                continue;
                            }
                        }
                    }
                };
                let SupervisorCommand::Reload { new_sha256, ready } = command else {
                    break;
                };
                if let Some(sha256) = new_sha256 {
                    self.options.sha256 = Some(sha256);
                }
                self.clear_child();
                self.state.send_modify(|state| {
                    state.info.sha256.clone_from(&self.options.sha256);
                    state.info.last_error = None;
                    state.info.restart_count += 1;
                });
                awaiting_start = Some(ready);
                delay = MIN_RESTART_DELAY;
            }
            self.clear_child();
            Ok(())
        }

        async fn serve(
            &mut self,
            child: &mut Child,
            control: &mut ControlConnection,
        ) -> Result<SupervisorCommand> {
            loop {
                tokio::select! {
                    biased;
                    command = self.commands.recv() => return Ok(command.unwrap_or(SupervisorCommand::Stop)),
                    exited = child.wait() => bail!("sidecar exited with {}", exited?),
                    Some(call) = self.requests.recv() => {
                        if call.reply.is_closed() {
                            continue;
                        }
                        let response = tokio::select! {
                            biased;
                            command = self.commands.recv() => return Ok(command.unwrap_or(SupervisorCommand::Stop)),
                            response = timeout(RPC_TIMEOUT, control.call(call.request, &self.notices)) => response,
                        };
                        match response {
                            Ok(Ok(response)) => { let _ = call.reply.send(Ok(response)); }
                            Ok(Err(err)) => {
                                let _ = call.reply.send(Err(anyhow!(err.to_string())));
                                return Err(err);
                            }
                            Err(_) => {
                                let _ = call.reply.send(Err(anyhow!("sidecar RPC timed out")));
                                bail!("sidecar RPC timed out");
                            }
                        }
                    }
                    incoming = control.read(&self.notices) => { incoming?; }
                }
            }
        }

        fn clear_child(&self) {
            self.state.send_modify(|state| {
                state.data = None;
                state.info.pid = None;
                state.info.start = None;
                state.info.restart_delay_ms = None;
            });
        }
    }

    struct Launch<'a> {
        options: &'a SidecarOptions,
        #[cfg(unix)]
        listener: &'a UnixListener,
        #[cfg(unix)]
        control_path: PathBuf,
        core_data_addr: SocketAddr,
        state: &'a watch::Sender<SidecarState>,
        notices: &'a broadcast::Sender<Notification>,
    }

    impl Launch<'_> {
        async fn binary(&self) -> Result<PathBuf> {
            if let Some(expected) = &self.options.sha256 {
                let binary = tokio::fs::canonicalize(&self.options.binary)
                    .await
                    .with_context(|| {
                        format!("resolving sidecar {}", self.options.binary.display())
                    })?;
                verify_sha256(&binary, expected).await?;
                Ok(binary)
            } else {
                Ok(self.options.binary.clone())
            }
        }

        async fn run(
            self,
            commands: &mut mpsc::UnboundedReceiver<SupervisorCommand>,
        ) -> Result<ControlFlow<SupervisorCommand, (Child, ControlConnection)>> {
            let binary = tokio::select! {
                biased;
                command = commands.recv() => return Ok(ControlFlow::Break(command.unwrap_or(SupervisorCommand::Stop))),
                binary = self.binary() => binary?,
            };
            // Discard connections queued by a previous child before accepting a new one.
            #[cfg(unix)]
            loop {
                tokio::select! {
                    biased;
                    connection = self.listener.accept() => { connection?; }
                    _ = std::future::ready(()) => break,
                }
            }
            #[cfg(unix)]
            let control_path = &self.control_path;
            #[cfg(windows)]
            let (control_path, pipe) = bind_control_pipe(&self.options.state_dir)?;
            let mut command = Command::new(&binary);
            // Let the supervisor handle shutdown over RPC when the parent console is interrupted.
            #[cfg(windows)]
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            let mut child = command
                .arg("--control-sock")
                .arg(control_path)
                .envs(&self.options.env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .with_context(|| format!("launching sidecar {}", binary.display()))?;
            self.state.send_modify(|state| state.info.pid = child.id());
            #[cfg(unix)]
            let accept = async { Ok(self.listener.accept().await?.0) };
            #[cfg(windows)]
            let accept = connect_control_pipe(pipe, child.id().context("missing sidecar PID")?);
            tokio::select! {
                biased;
                command = commands.recv() => {
                    terminate_child(&mut child).await.context("stopping sidecar during startup")?;
                    Ok(ControlFlow::Break(command.unwrap_or(SupervisorCommand::Stop)))
                }
                result = self.start(&mut child, accept) => match result {
                    Ok(control) => Ok(ControlFlow::Continue((child, control))),
                    Err(error) => {
                        let _ = child.kill().await;
                        Err(error)
                    }
                }
            }
        }

        async fn start(
            &self,
            child: &mut Child,
            accept: impl Future<Output = io::Result<ControlStream>>,
        ) -> Result<ControlConnection> {
            let stream = tokio::select! {
                result = timeout(CONNECT_TIMEOUT, accept) => {
                    result.context("sidecar did not connect to the control endpoint")??
                }
                status = child.wait() => bail!("sidecar exited before connecting with {}", status?),
            };
            let mut control = ControlConnection::new(stream);
            let mut token = [0; IPC_TOKEN_LEN];
            OsRng.fill_bytes(&mut token);
            let params = StartParams {
                node_name: self.options.node_name.clone(),
                state_dir: self
                    .options
                    .state_dir
                    .to_str()
                    .context("sidecar state directory must be UTF-8")?
                    .to_owned(),
                core_data_addr: self.core_data_addr,
                ipc_token_hex: hex::encode(token),
                listen_port: self.options.listen_port,
                driver_config: self.options.driver_config.clone(),
            };
            let response = timeout(
                START_TIMEOUT,
                control.call(Request::start(1, params), self.notices),
            )
            .await
            .context("sidecar start timed out")??;
            let start: StartResult = result_from_response(response).context("starting sidecar")?;
            let addr = start.sidecar_data_addr;
            ensure!(
                addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0 && addr != self.core_data_addr,
                "sidecar returned an invalid loopback data address"
            );
            self.state.send_modify(|state| {
                state.data = Some(DataEndpoint { addr, token });
                state.info.start = Some(start);
                state.info.last_error = None;
                state.info.key_expiry = None;
            });
            Ok(control)
        }
    }

    #[cfg(windows)]
    fn bind_control_pipe(state_dir: &Path) -> Result<(String, ControlStream)> {
        let driver = state_dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| {
                name.len() <= 32 && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .unwrap_or("driver");
        let mut nonce = [0; 16];
        OsRng.fill_bytes(&mut nonce);
        let name = format!(
            r"\\.\pipe\braid-sc-{}-{driver}-{}",
            std::process::id(),
            hex::encode(nonce)
        );
        let pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create(&name)
            .context("binding sidecar control pipe")?;
        Ok((name, pipe))
    }

    #[cfg(windows)]
    async fn connect_control_pipe(
        pipe: ControlStream,
        expected_pid: u32,
    ) -> io::Result<ControlStream> {
        use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;

        pipe.connect().await?;
        let mut client_pid = 0;
        // The pipe handle is live and the output pointer refers to an initialized DWORD.
        if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client_pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Only the child should receive the credentials in the start RPC.
        if client_pid != expected_pid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "sidecar control pipe client is not the launched process",
            ));
        }
        Ok(pipe)
    }

    async fn stop_child(
        child: &mut Child,
        control: &mut ControlConnection,
        notices: &broadcast::Sender<Notification>,
    ) -> Result<()> {
        let stop = timeout(STOP_TIMEOUT, async {
            let result: StopResult =
                result_from_response(control.call(Request::stop(0), notices).await?)?;
            ensure!(result.ok, "sidecar refused to stop");
            let status = child.wait().await?;
            ensure!(status.success(), "sidecar stopped with {status}");
            Ok(())
        })
        .await
        .context("sidecar graceful stop timed out")
        .and_then(|result| result);
        if let Err(error) = stop {
            terminate_child(child).await.with_context(|| {
                format!("terminating sidecar after graceful stop failed: {error:#}")
            })?;
            return Err(error);
        }
        Ok(())
    }

    async fn terminate_child(child: &mut Child) -> io::Result<()> {
        if child.try_wait()?.is_none() {
            child.kill().await?;
        }
        Ok(())
    }

    struct ControlConnection {
        reader: BufReader<ReadHalf<ControlStream>>,
        writer: WriteHalf<ControlStream>,
        line: Vec<u8>,
    }

    impl ControlConnection {
        fn new(stream: ControlStream) -> Self {
            let (reader, writer) = tokio::io::split(stream);
            Self {
                reader: BufReader::new(reader),
                writer,
                line: Vec::new(),
            }
        }

        async fn read(
            &mut self,
            notices: &broadcast::Sender<Notification>,
        ) -> Result<Option<Response>> {
            ensure!(
                read_ndjson_line(&mut self.reader, &mut self.line).await?,
                "sidecar closed the control socket"
            );
            let result = if let Ok(notification) = decode_ndjson::<Notification>(&self.line) {
                let _ = notices.send(notification);
                Ok(None)
            } else {
                decode_ndjson::<Response>(&self.line).map(Some)
            };
            self.line.clear();
            result.context("invalid sidecar control message")
        }

        async fn call(
            &mut self,
            request: Request,
            notices: &broadcast::Sender<Notification>,
        ) -> Result<Response> {
            self.writer.write_all(&encode_ndjson(&request)?).await?;
            loop {
                if let Some(response) = self.read(notices).await? {
                    if response.id == request.id {
                        return Ok(response);
                    }
                }
            }
        }
    }

    fn result_from_response<T: DeserializeOwned>(response: Response) -> Result<T> {
        let value = response
            .into_result()
            .map_err(|err| anyhow!("sidecar RPC error {}: {}", err.code, err.message))?;
        serde_json::from_value(value).context("invalid sidecar RPC result")
    }

    async fn verify_sha256(binary: &Path, expected: &str) -> Result<()> {
        let expected: [u8; 32] = hex::decode(expected)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .context("sidecar SHA-256 must be 64 hexadecimal characters")?;
        let mut file = tokio::fs::File::open(binary)
            .await
            .with_context(|| format!("opening sidecar binary {} for SHA-256", binary.display()))?;
        let mut hash = Sha256::new();
        let mut bytes = [0; 8192];
        loop {
            let count = file.read(&mut bytes).await?;
            if count == 0 {
                break;
            }
            hash.update(&bytes[..count]);
        }
        let actual: [u8; 32] = hash.finalize().into();
        ensure!(
            actual == expected,
            "SHA-256 mismatch for sidecar {}",
            binary.display()
        );
        Ok(())
    }
}
