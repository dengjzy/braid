//! In-process EasyTier, VNT and ZeroTier transports.
//!
//! Each instance owns its runtime. This keeps synchronous SDK calls off the
//! caller's executor and gives detached engine tasks a definite lifetime.
//! Datagrams cross this boundary as values, without serialization or IPC.

mod engine;

use anyhow::{anyhow, bail, ensure, Context, Result};
use braid_proto::{
    channel::{ChannelPacket, FLAG_RELAY_PATH, FLAG_TCP_FALLBACK},
    rpc::{DriverCapabilities, PeersResult, StartParams, StartResult, StatusResult},
};
use engine::Engine;
use std::{net::SocketAddr, thread};
use tokio::sync::{mpsc, oneshot, watch, Mutex};

const CAPACITY: usize = 256;
const VERSION: &str = env!("CARGO_PKG_VERSION");
// A retry reason describes a worker exit, not a failure to stop the runtime.
type Completion = Result<Option<&'static str>, String>;

enum Request {
    Send(Vec<u8>, SocketAddr, oneshot::Sender<Result<usize>>),
    Status(oneshot::Sender<Result<(bool, &'static str)>>),
    Peers(oneshot::Sender<Result<PeersResult>>),
}

/// A running native channel. Share with an Arc for concurrent callers.
pub struct Bridge {
    start: StartResult,
    requests: mpsc::Sender<Request>,
    incoming: Mutex<mpsc::Receiver<ChannelPacket>>,
    cancel: watch::Sender<bool>,
    finished: watch::Receiver<Option<Completion>>,
}

/// Returns after the selected engine has bound its endpoint and completed any
/// required registration. Dropping the open future also cancels initialization.
pub async fn open(driver: &str, params: StartParams) -> Result<Bridge> {
    let (_hold, stop) = watch::channel(false);
    open_until(driver, params, stop).await
}

pub async fn open_until(
    driver: &str,
    params: StartParams,
    mut stop: watch::Receiver<bool>,
) -> Result<Bridge> {
    let driver = match driver {
        #[cfg(feature = "netbird")]
        "netbird" => "netbird",
        #[cfg(feature = "tailscale-rs")]
        "tailscale" => "tailscale",
        #[cfg(feature = "easytier")]
        "easytier" => "easytier",
        #[cfg(feature = "vnt")]
        "vnt" => "vnt",
        #[cfg(feature = "zerotier")]
        "zerotier" => "zerotier",
        _ => bail!("unsupported native driver"),
    };
    let (requests, mut commands) = mpsc::channel(CAPACITY);
    let (packets, incoming) = mpsc::channel(CAPACITY);
    let (cancel, mut cancelled) = watch::channel(false);
    let (complete, finished) = watch::channel(None);
    let (ready, started) = oneshot::channel();
    // The sole cancel sender stays in this future until handed to Bridge.
    // Closing it wakes changed() even if the caller cancels mid-registration.
    thread::Builder::new()
        .name(format!("braid-{driver}"))
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let mut ready = Some(ready);
            let mut retry_reason = None;
            // Both upstream Rust SDKs log the entire configuration on init.
            // Suppress their tracing on this thread only, including secrets.
            let result: Result<()> = tracing::subscriber::with_default(
                tracing::subscriber::NoSubscriber::default(),
                || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async {
                        let mut engine = tokio::select! {
                            biased;
                            _ = cancelled.changed() => return Ok(()),
                            _ = stop.changed() => return Ok(()),
                            result = Engine::open(driver, params) => result?,
                        };
                        let addr = engine.local_addr()?;
                        let info = StartResult {
                            driver: driver.into(),
                            version: VERSION.into(),
                            sidecar_data_addr: ([127, 0, 0, 1], 0).into(),
                            self_underlay_ip: addr.ip(),
                            listen_port: addr.port(),
                            capabilities: DriverCapabilities {
                                udp: true,
                                tcp_fallback: false,
                                userspace_no_tun: true,
                            },
                        };
                        let _ = ready.take().unwrap().send(Ok(info));
                        // The two directions borrow independently. Neither a
                        // full receive queue nor an idle receive stalls sends.
                        let result = tokio::select! {
                            biased;
                            _ = cancelled.changed() => Ok(()),
                            result = handle_requests(&engine, &mut commands) => result,
                            result = receive(&engine, packets) => result,
                        };
                        retry_reason = engine.shutdown().await?;
                        // A disconnected NetBird stream closes the packet queue, which
                        // triggers a retry. Only a shutdown failure should quarantine it.
                        #[cfg(feature = "netbird")]
                        if matches!(engine, Engine::Netbird(_)) {
                            return Ok(());
                        }
                        #[cfg(feature = "zerotier")]
                        if matches!(engine, Engine::ZeroTier(_)) {
                            return Ok(());
                        }
                        result
                    })
                },
            );
            // Runtime destruction aborts and joins all remaining SDK tasks.
            // Signal completion only after their listeners have been dropped.
            if let Some(ready) = ready {
                let _ = ready.send(Err(result
                    .err()
                    .unwrap_or_else(|| anyhow!("native start canceled"))));
            } else {
                complete.send_replace(Some(
                    result.map(|()| retry_reason).map_err(|err| err.to_string()),
                ));
            }
        })
        .context("start native runtime")?;

    let start = started
        .await
        .context("native engine exited during startup")??;
    Ok(Bridge {
        start,
        requests,
        incoming: Mutex::new(incoming),
        cancel,
        finished,
    })
}

async fn handle_requests(engine: &Engine, commands: &mut mpsc::Receiver<Request>) -> Result<()> {
    while let Some(command) = commands.recv().await {
        match command {
            Request::Send(payload, addr, reply) => {
                if !reply.is_closed() {
                    let _ =
                        reply.send(engine.send_to(&payload, addr).await.map(|()| payload.len()));
                }
            }
            Request::Status(reply) => {
                let _ = reply.send(Ok(engine.status().await));
            }
            Request::Peers(reply) => {
                let _ = reply.send(Ok(engine.peers().await));
            }
        }
    }
    Ok(())
}

async fn receive(engine: &Engine, packets: mpsc::Sender<ChannelPacket>) -> Result<()> {
    // Always receive a complete UDP datagram, even on Windows where a short
    // buffer can produce WSAEMSGSIZE. Never deliver a truncated Braid frame.
    let mut buf = vec![0; 65536];
    loop {
        let (n, peer_addr, flags) = engine.recv_from(&mut buf).await?;
        let frame = ChannelPacket {
            flags,
            peer_addr,
            payload: buf[..n].to_vec(),
        };
        if packets.send(frame).await.is_err() {
            return Ok(());
        }
    }
}

impl Bridge {
    pub fn start_result(&self) -> StartResult {
        self.start.clone()
    }

    async fn request<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> Request,
    ) -> Result<T> {
        ensure!(!*self.cancel.borrow(), "native channel stopped");
        let (reply, response) = oneshot::channel();
        match self.requests.try_reserve() {
            Ok(permit) => permit.send(build(reply)),
            Err(mpsc::error::TrySendError::Full(_)) => bail!("native send queue full"),
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("native channel closed"),
        }
        response.await.context("native channel closed")?
    }

    /// Returns the payload length only after the underlay accepts the send.
    /// Relay hints are local path metadata and never prefixed to UDP payloads.
    pub async fn send_to(&self, payload: &[u8], peer_addr: SocketAddr, flags: u8) -> Result<usize> {
        let max_payload = if peer_addr.is_ipv4() { 65_507 } else { 65_527 };
        ensure!(
            payload.len() <= max_payload,
            "datagram exceeds UDP size limit"
        );
        ensure!(flags & FLAG_TCP_FALLBACK == 0, "TCP fallback unsupported");
        ensure!(flags & !FLAG_RELAY_PATH == 0, "unsupported native flags");
        ensure!(peer_addr.port() != 0, "invalid native destination port");
        self.request(|reply| Request::Send(payload.to_vec(), peer_addr, reply))
            .await
    }

    /// Cancellation safe. Only the completed recv consumes a queued datagram.
    pub async fn recv(&self) -> Result<ChannelPacket> {
        let mut stop = self.cancel.subscribe();
        ensure!(!*stop.borrow(), "native channel stopped");
        tokio::select! {
            biased;
            _ = stop.changed() => bail!("native channel stopped"),
            packet = async { self.incoming.lock().await.recv().await } => {
                packet.context("native receive channel closed")
            }
        }
    }

    pub async fn status(&self) -> Result<StatusResult> {
        let (online, detail) = if *self.cancel.borrow() {
            (false, "stopped")
        } else {
            self.request(Request::Status).await?
        };
        Ok(StatusResult {
            online,
            self_underlay_ip: self.start.self_underlay_ip,
            sidecar_data_addr: self.start.sidecar_data_addr,
            version: self.start.version.clone(),
            detail: detail.to_owned(),
            key_expiry: None,
        })
    }

    pub async fn peers(&self) -> Result<PeersResult> {
        self.request(Request::Peers).await
    }

    /// Any number of callers can wait on the same termination result. A
    /// canceled stop future leaves shutdown running and can be retried.
    pub async fn stop(&self) -> Result<()> {
        self.stop_with_reason().await.map(|_| ())
    }

    /// A successful shutdown can carry a safe diagnostic for the next retry.
    pub async fn stop_with_reason(&self) -> Result<Option<&'static str>> {
        self.cancel.send_replace(true);
        let mut done = self.finished.clone();
        let result = done
            .wait_for(Option::is_some)
            .await
            .context("native runtime terminated unexpectedly")?
            .clone()
            .unwrap();
        let mut incoming = self.incoming.lock().await;
        while incoming.try_recv().is_ok() {}
        result.map_err(anyhow::Error::msg)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
    }
}
