//! In-process Tailscale and NetBird channels sharing a single Go runtime.
//!
//! Blocking SDK calls run outside the async executor. Each instance owns one
//! reader per bound family and one serial writer. A bounded inbox decouples
//! UDP from callers that cancel or replace an outstanding receive future.
mod ffi;

use anyhow::{anyhow, bail, ensure, Context, Result};
use braid_proto::{
    ipc::{IpcDatagram, FLAG_RELAY_PATH},
    rpc::{DriverCapabilities, PeersResult, StartParams, StartResult, StatusResult},
};
use serde::Serialize;
use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};

const QUEUE_CAPACITY: usize = 128;
const MAX_UDP_SIZE: usize = 65_527;

#[derive(Serialize)]
struct Config<'a> {
    driver: &'a str,
    node_name: &'a str,
    state_dir: &'a str,
    listen_port: u16,
    driver_config: &'a serde_json::Map<String, serde_json::Value>,
}

struct Write {
    payload: Vec<u8>,
    peer: SocketAddr,
    flags: u8,
    result: oneshot::Sender<Result<usize>>,
}

struct Channel {
    id: ffi::Id,
    closed: AtomicBool,
    outgoing: Mutex<Option<mpsc::Sender<Write>>>,
}

impl Channel {
    fn cancel(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            // Disconnect the idle writer. Go cancels enrollment or interrupts
            // the active sockets, without waiting on an SDK call here.
            self.outgoing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            self.id.cancel();
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn read(&self, index: u8, inbox: &mpsc::Sender<IpcDatagram>) {
        let mut buffer = vec![0; 65536];
        while !self.is_closed() {
            let Ok(frame) = self.id.read(index, &mut buffer) else {
                break;
            };
            match inbox.try_send(frame) {
                // UDP overload drops the newest packet. Never let an idle
                // consumer prevent cancellation or the other family's reads.
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            }
        }
    }

    fn write(&self, mut outgoing: mpsc::Receiver<Write>) {
        while let Some(request) = outgoing.blocking_recv() {
            if self.is_closed() {
                break;
            }
            if !request.result.is_closed() {
                let result = self.id.write(&request.payload, request.peer, request.flags);
                let _ = request.result.send(result);
            }
        }
    }
}

/// Dropping the open future, the bridge, or any I/O loop signals the same
/// cancellation. The lifetime thread always joins its I/O threads and releases
/// the Go session, even when there is no Tokio runtime left to poll a task.
struct CancelOnDrop(Arc<Channel>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Clone, Copy)]
enum Completion {
    Running,
    Released,
    Failed,
}

pub struct Bridge {
    lifetime: CancelOnDrop,
    started: StartResult,
    incoming: AsyncMutex<mpsc::Receiver<IpcDatagram>>,
    query_lock: Arc<AsyncMutex<()>>,
    done: watch::Receiver<Completion>,
}

impl fmt::Debug for Bridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bridge")
            .field("driver", &self.started.driver)
            .field("listen_port", &self.started.listen_port)
            .finish_non_exhaustive()
    }
}

/// Start a real userspace engine or an explicitly requested loopback mock.
/// The legacy IPC address and token in `params` are intentionally unused.
pub async fn open(driver: &str, params: StartParams) -> Result<Bridge> {
    ensure!(
        matches!(driver, "tailscale" | "netbird"),
        "unsupported Go driver"
    );
    let input = serde_json::to_vec(&Config {
        driver,
        node_name: &params.node_name,
        state_dir: &params.state_dir,
        listen_port: params.listen_port,
        driver_config: &params.driver_config,
    })
    .map_err(|_| anyhow!("invalid Go channel configuration"))?;
    drop(params);

    let owner = ffi::Owner::new()?;
    let (outgoing, writer) = mpsc::channel(QUEUE_CAPACITY);
    let (inbox, incoming) = mpsc::channel(QUEUE_CAPACITY);
    let (ready, startup) = oneshot::channel();
    let (finished, done) = watch::channel(Completion::Running);
    let channel = Arc::new(Channel {
        id: owner.id(),
        outgoing: Mutex::new(Some(outgoing)),
        closed: AtomicBool::new(false),
    });
    let lifetime = CancelOnDrop(channel.clone());

    thread::Builder::new()
        .name(format!("braid-{driver}-udp"))
        .spawn(move || {
            let mut ready = Some(ready);
            let run = thread::scope(|scope| -> Result<()> {
                let _cancel = CancelOnDrop(channel.clone());
                let started = owner.start(&input);
                drop(input);
                let (addr, count) = started?;
                thread::Builder::new()
                    .name("braid-go-tx".into())
                    .spawn_scoped(scope, || {
                        let _cancel = CancelOnDrop(channel.clone());
                        channel.write(writer);
                    })?;
                if count == 2 {
                    thread::Builder::new()
                        .name("braid-go-rx6".into())
                        .spawn_scoped(scope, || {
                            let _cancel = CancelOnDrop(channel.clone());
                            channel.read(1, &inbox);
                        })?;
                }
                let sender = ready.take().expect("startup result sent once");
                if sender.send(Ok(addr)).is_ok() {
                    channel.read(0, &inbox);
                }
                Ok(())
            });
            drop(inbox);
            let released = owner.release();
            let _ = finished.send(if released.is_ok() {
                Completion::Released
            } else {
                Completion::Failed
            });
            // A retry must never race cleanup of a partially opened SDK.
            if let Some(sender) = ready {
                let error = match released {
                    Ok(()) => run.err().unwrap_or_else(|| anyhow!("Go startup failed")),
                    Err(_) => anyhow!("Go startup failed and cleanup was not confirmed"),
                };
                let _ = sender.send(Err(error));
            }
        })
        .context("start Go channel I/O thread")?;

    let addr: SocketAddr = startup.await.context("Go channel startup interrupted")??;
    Ok(Bridge {
        lifetime,
        started: StartResult {
            driver: driver.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            sidecar_data_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            self_underlay_ip: addr.ip(),
            listen_port: addr.port(),
            capabilities: DriverCapabilities {
                udp: true,
                tcp_fallback: false,
                userspace_no_tun: true,
            },
        },
        incoming: AsyncMutex::new(incoming),
        query_lock: Arc::new(AsyncMutex::new(())),
        done,
    })
}

impl Bridge {
    fn channel(&self) -> Result<&Channel> {
        let channel = &self.lifetime.0;
        ensure!(!channel.is_closed(), "Go channel stopped");
        Ok(channel)
    }

    pub fn start_result(&self) -> StartResult {
        self.started.clone()
    }

    /// Await the socket write. Queue saturation and a failed write are separate
    /// errors. A successful local write cannot guarantee remote UDP delivery.
    pub async fn send_to(&self, payload: &[u8], peer_addr: SocketAddr, flags: u8) -> Result<usize> {
        let channel = self.channel()?;
        ensure!(
            payload.len() <= MAX_UDP_SIZE,
            "datagram exceeds UDP size limit"
        );
        ensure!(
            flags & !FLAG_RELAY_PATH == 0,
            "unsupported Go channel flags"
        );
        ensure!(peer_addr.port() != 0, "missing UDP destination port");
        let (result, written) = oneshot::channel();
        {
            let outgoing = channel.outgoing.lock().unwrap_or_else(|e| e.into_inner());
            let sender = outgoing.as_ref().context("Go channel stopped")?;
            let permit = match sender.try_reserve() {
                Ok(permit) => permit,
                Err(mpsc::error::TrySendError::Full(_)) => bail!("Go channel send queue full"),
                Err(mpsc::error::TrySendError::Closed(_)) => bail!("Go channel stopped"),
            };
            permit.send(Write {
                payload: payload.to_vec(),
                peer: peer_addr,
                flags,
                result,
            });
        }
        written.await.context("Go channel write interrupted")?
    }

    /// Cancellation-safe. No frame is removed until this future is ready.
    pub async fn recv(&self) -> Result<IpcDatagram> {
        self.channel()?;
        let packet = self
            .incoming
            .lock()
            .await
            .recv()
            .await
            .context("Go channel reader stopped")?;
        self.channel()?;
        Ok(packet)
    }

    async fn query(&self, peers: bool) -> Result<ffi::Snapshot> {
        let id = self.channel()?.id;
        // Keep the permit on the blocking task if the caller drops its future.
        let permit = self.query_lock.clone().lock_owned().await;
        self.channel()?;
        let reply = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            id.query(peers)
        })
        .await
        .context("Go channel status task interrupted")??;
        self.channel()?;
        Ok(reply)
    }

    pub async fn status(&self) -> Result<StatusResult> {
        let snapshot = self.query(false).await?;
        Ok(StatusResult {
            online: snapshot.online,
            self_underlay_ip: self.started.self_underlay_ip,
            sidecar_data_addr: self.started.sidecar_data_addr,
            version: self.started.version.clone(),
            detail: snapshot.detail,
            key_expiry: snapshot.key_expiry,
        })
    }

    pub async fn peers(&self) -> Result<PeersResult> {
        Ok(PeersResult {
            peers: self.query(true).await?.peers,
        })
    }

    /// Cancel once and wait for all I/O and SDK shutdown, including when
    /// multiple callers stop concurrently or a previous stop was cancelled.
    pub async fn stop(&self) -> Result<()> {
        self.lifetime.0.cancel();
        let mut done = self.done.clone();
        let completion = *done
            .wait_for(|state| !matches!(state, Completion::Running))
            .await
            .context("Go channel shutdown interrupted")?;
        let mut inbox = self.incoming.lock().await;
        while inbox.try_recv().is_ok() {}
        ensure!(
            matches!(completion, Completion::Released),
            "Go channel shutdown failed"
        );
        Ok(())
    }
}
