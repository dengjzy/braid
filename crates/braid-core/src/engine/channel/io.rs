//! The I/O owner is the only task that opens or closes a transport. It never
//! borrows the router. Every pending operation is interrupted on shutdown.
use super::{Datagram, Event, Events, Outcome, QUEUE_CAPACITY, STOP_DEADLINE};
use crate::transport::DirectTransport;
#[cfg(not(feature = "embedded"))]
use crate::transport::SidecarSupervisor;
#[cfg(feature = "embedded")]
use crate::{config::DriverKind, transport::SidecarOptions};
use anyhow::{bail, Result};
#[cfg(feature = "embedded")]
use anyhow::{ensure, Context};
#[cfg(feature = "embedded")]
use braid_proto::rpc::StartParams;
#[cfg(not(feature = "embedded"))]
use braid_proto::rpc::{EventKind, NotificationMethod};
use braid_proto::rpc::{PeersResult, StatusResult};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout, MissedTickBehavior};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(feature = "embedded")]
const CANCEL_GRACE: Duration = Duration::from_secs(1);

pub(super) enum Source {
    Direct(Arc<DirectTransport>),
    #[cfg(feature = "embedded")]
    Library(SidecarOptions),
    #[cfg(not(feature = "embedded"))]
    Legacy(Arc<SidecarSupervisor>),
}

enum Backend {
    Direct(Arc<DirectTransport>),
    #[cfg(feature = "embedded")]
    Go(braid_go::Bridge),
    #[cfg(feature = "embedded")]
    Native(braid_native::Bridge),
    #[cfg(not(feature = "embedded"))]
    Legacy(Arc<SidecarSupervisor>),
}

impl Backend {
    #[cfg(feature = "embedded")]
    async fn open(driver: DriverKind, options: SidecarOptions) -> Result<Self> {
        let mock = options.driver_config.get("mock_loopback");
        ensure!(
            mock.is_none_or(|v| v.is_boolean()),
            "mock_loopback must be a boolean"
        );
        ensure!(
            !options.driver_config.contains_key("mock_bind_addr")
                || mock == Some(&serde_json::Value::Bool(true)),
            "mock_bind_addr requires explicit mock_loopback: true"
        );
        let mut directory = tokio::fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        directory.mode(0o700);
        directory
            .create(&options.state_dir)
            .await
            .context("create channel state directory")?;
        let params = StartParams {
            node_name: options.node_name,
            state_dir: options
                .state_dir
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("channel state path must be UTF-8"))?,
            core_data_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
            ipc_token_hex: "00".repeat(braid_proto::ipc::IPC_TOKEN_LEN),
            listen_port: options.listen_port,
            driver_config: options.driver_config,
        };
        Ok(match driver {
            DriverKind::Tailscale | DriverKind::Netbird => {
                Self::Go(braid_go::open(driver.as_str(), params).await?)
            }
            DriverKind::Easytier | DriverKind::Vnt | DriverKind::Zerotier => {
                Self::Native(braid_native::open(driver.as_str(), params).await?)
            }
            DriverKind::Direct => bail!("Direct requires a bound UDP socket"),
        })
    }

    async fn send(&self, packet: &Datagram) -> Result<usize> {
        let Datagram {
            payload,
            peer_addr,
            flags,
        } = packet;
        match self {
            Self::Direct(socket) => Ok(socket.send_to(payload, *peer_addr).await?),
            #[cfg(feature = "embedded")]
            Self::Go(bridge) => bridge.send_to(payload, *peer_addr, *flags).await,
            #[cfg(feature = "embedded")]
            Self::Native(bridge) => bridge.send_to(payload, *peer_addr, *flags).await,
            #[cfg(not(feature = "embedded"))]
            Self::Legacy(supervisor) => supervisor.send_to(payload, *peer_addr, *flags).await,
        }
    }

    async fn recv(&self, buf: &mut [u8]) -> Result<Datagram> {
        let frame = match self {
            Self::Direct(socket) => {
                let (n, peer_addr) = socket.recv_from(buf).await?;
                return Ok(Datagram {
                    peer_addr,
                    flags: 0,
                    payload: buf[..n].to_vec(),
                });
            }
            #[cfg(feature = "embedded")]
            Self::Go(bridge) => bridge.recv().await?,
            #[cfg(feature = "embedded")]
            Self::Native(bridge) => bridge.recv().await?,
            #[cfg(not(feature = "embedded"))]
            Self::Legacy(supervisor) => supervisor.recv().await?,
        };
        Ok(Datagram {
            peer_addr: frame.peer_addr,
            flags: frame.flags,
            payload: frame.payload,
        })
    }

    async fn status(&self) -> Result<StatusResult> {
        match self {
            Self::Direct(_) => unreachable!("Direct has no control plane"),
            #[cfg(feature = "embedded")]
            Self::Go(bridge) => bridge.status().await,
            #[cfg(feature = "embedded")]
            Self::Native(bridge) => bridge.status().await,
            #[cfg(not(feature = "embedded"))]
            Self::Legacy(supervisor) => supervisor.status().await,
        }
    }

    async fn peers(&self) -> Result<PeersResult> {
        match self {
            Self::Direct(_) => unreachable!("Direct has no control plane"),
            #[cfg(feature = "embedded")]
            Self::Go(bridge) => bridge.peers().await,
            #[cfg(feature = "embedded")]
            Self::Native(bridge) => bridge.peers().await,
            #[cfg(not(feature = "embedded"))]
            Self::Legacy(supervisor) => supervisor.peers().await,
        }
    }

    async fn stop(self) -> Result<()> {
        match self {
            Self::Direct(_) => Ok(()),
            #[cfg(feature = "embedded")]
            Self::Go(bridge) => bridge.stop().await,
            #[cfg(feature = "embedded")]
            Self::Native(bridge) => bridge.stop().await,
            #[cfg(not(feature = "embedded"))]
            Self::Legacy(supervisor) => supervisor.stop().await,
        }
    }
}

/// The adapter owns cancellation while opening. A normal return confirms
/// either a clean failure or a live handle we can explicitly close. Dropping
/// an unfinished open requests cancellation but does not prove teardown.
#[cfg(feature = "embedded")]
async fn await_open(
    driver: DriverKind,
    open: impl std::future::Future<Output = Result<Backend>>,
    stopped: &mut watch::Receiver<bool>,
) -> Result<Backend, Outcome> {
    if *stopped.borrow() {
        return Err(Outcome::Stopped);
    }
    // The ZeroTier adapter allows 30s to start and 300s for authorization.
    // Give each library time to report its own recoverable login failures.
    let limit = Duration::from_secs(if driver == DriverKind::Zerotier {
        360
    } else {
        90
    });
    tokio::pin!(open);
    let result = tokio::select! {
        biased;
        _ = stopped.changed() => timeout(CANCEL_GRACE, &mut open).await,
        result = timeout(limit, &mut open) => result,
    };
    match result {
        Ok(Ok(backend)) => Ok(backend),
        Ok(Err(error)) => Err(Outcome::Retry(error.context("open channel"))),
        Err(_) => Err(Outcome::Unconfirmed(anyhow::anyhow!(
            "channel startup cancelled without acknowledgement"
        ))),
    }
}

pub(super) async fn run(
    source: Source,
    events: Events,
    tx: mpsc::Receiver<Datagram>,
    mut stopped: watch::Receiver<bool>,
) -> Outcome {
    let backend = match source {
        Source::Direct(socket) => Backend::Direct(socket),
        #[cfg(not(feature = "embedded"))]
        Source::Legacy(supervisor) => Backend::Legacy(supervisor),
        #[cfg(feature = "embedded")]
        Source::Library(options) => {
            let open = Backend::open(events.driver, options);
            match await_open(events.driver, open, &mut stopped).await {
                Ok(backend) => backend,
                Err(outcome) => return outcome,
            }
        }
    };
    let result = if *stopped.borrow() {
        Ok(())
    } else {
        tokio::select! {
            biased;
            _ = stopped.changed() => Ok(()),
            result = serve(&backend, &events, tx) => result,
        }
    };
    match timeout(STOP_DEADLINE, backend.stop()).await {
        Ok(Ok(())) => match result {
            Ok(()) => Outcome::Stopped,
            Err(error) => Outcome::Retry(error),
        },
        Ok(Err(error)) => Outcome::Unconfirmed(error),
        Err(_) => Outcome::Unconfirmed(anyhow::anyhow!("stop timed out")),
    }
}

async fn serve(backend: &Backend, events: &Events, tx: mpsc::Receiver<Datagram>) -> Result<()> {
    #[cfg(feature = "embedded")]
    {
        let start = match backend {
            Backend::Direct(_) => None,
            Backend::Go(bridge) => Some(bridge.start_result()),
            Backend::Native(bridge) => Some(bridge.start_result()),
        };
        if let Some(start) = start {
            ensure!(
                start.driver == events.driver.as_str(),
                "wrong driver returned by library"
            );
            ensure!(
                start.listen_port != 0,
                "channel did not report a bound port"
            );
            ensure!(
                start.capabilities.userspace_no_tun && start.capabilities.udp,
                "channel does not provide userspace UDP"
            );
            events.emit(Event::Ready(start)).await?;
        }
    }
    let (rx_in, mut rx) = mpsc::channel(QUEUE_CAPACITY);
    let forward = async {
        while let Some(packet) = rx.recv().await {
            events.stats.rx_queue.fetch_sub(1, Relaxed);
            events.emit(Event::Packet(packet)).await?;
        }
        Ok(())
    };
    tokio::select! {
        result = transmit(backend, events, tx) => result,
        result = receive(backend, events, rx_in) => result,
        result = forward => result,
        result = monitor(backend, events), if !matches!(backend, Backend::Direct(_)) => result,
    }
}

async fn transmit(
    backend: &Backend,
    events: &Events,
    mut tx: mpsc::Receiver<Datagram>,
) -> Result<()> {
    while let Some(packet) = tx.recv().await {
        let result = timeout(OPERATION_TIMEOUT, backend.send(&packet)).await;
        if matches!(result, Ok(Ok(n)) if n == packet.payload.len()) {
            events.stats.tx_packets.fetch_add(1, Relaxed);
            events
                .stats
                .tx_bytes
                .fetch_add(packet.payload.len() as u64, Relaxed);
        } else {
            events.stats.tx_errors.fetch_add(1, Relaxed);
            // An unreachable endpoint is not a failure of the whole engine.
            if result.is_err() {
                bail!("channel send timed out");
            }
            tracing::debug!(driver = %events.driver, peer = %packet.peer_addr, "channel send failed");
        }
    }
    Ok(())
}

async fn receive(backend: &Backend, events: &Events, rx: mpsc::Sender<Datagram>) -> Result<()> {
    let mut buf = [0; 2048];
    let mut failures = 0;
    loop {
        let packet = match backend.recv(&mut buf).await {
            Ok(packet) => packet,
            Err(_) => {
                failures += 1;
                events.stats.rx_errors.fetch_add(1, Relaxed);
                if failures >= 3 && !matches!(backend, Backend::Direct(_)) {
                    bail!("channel receive failed repeatedly");
                }
                sleep(Duration::from_millis(25)).await;
                continue;
            }
        };
        failures = 0;
        events.stats.rx_packets.fetch_add(1, Relaxed);
        events
            .stats
            .rx_bytes
            .fetch_add(packet.payload.len() as u64, Relaxed);
        if let Ok(slot) = rx.try_reserve() {
            events.stats.rx_queue.fetch_add(1, Relaxed);
            slot.send(packet);
        } else {
            events.stats.rx_dropped.fetch_add(1, Relaxed);
        }
    }
}

async fn poll(backend: &Backend, events: &Events) -> Result<()> {
    let mut timer = tokio::time::interval(POLL_INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut failures = 0;
    loop {
        timer.tick().await;
        let Ok(Ok(status)) = timeout(OPERATION_TIMEOUT, backend.status()).await else {
            events.stats.poll_errors.fetch_add(1, Relaxed);
            // The development supervisor handles its own startup and retries.
            #[cfg(not(feature = "embedded"))]
            if matches!(backend, Backend::Legacy(_)) {
                continue;
            }
            #[cfg(feature = "embedded")]
            events.emit(Event::StatusUnavailable).await?;
            failures += 1;
            if failures >= 3 {
                bail!("channel status failed repeatedly");
            }
            continue;
        };
        failures = 0;
        let online = status.online;
        events.emit(Event::Status(status)).await?;
        if online {
            match timeout(OPERATION_TIMEOUT, backend.peers()).await {
                Ok(Ok(peers)) => events.emit(Event::Peers(peers.peers)).await?,
                _ => {
                    events.stats.poll_errors.fetch_add(1, Relaxed);
                }
            }
        }
    }
}

#[cfg(feature = "embedded")]
use self::poll as monitor;

#[cfg(not(feature = "embedded"))]
async fn monitor(backend: &Backend, events: &Events) -> Result<()> {
    tokio::select! {
        result = poll(backend, events) => result,
        result = notices(backend, events) => result,
    }
}

#[cfg(not(feature = "embedded"))]
async fn notices(backend: &Backend, events: &Events) -> Result<()> {
    let Backend::Legacy(supervisor) = backend else {
        unreachable!("Direct has no notifications")
    };
    while let Some(notification) = supervisor.recv_notification().await {
        if let NotificationMethod::Event(event) = notification.method {
            match event.kind {
                EventKind::Offline => events.emit(Event::Online(false)).await?,
                EventKind::Ready | EventKind::Online => events.emit(Event::Online(true)).await?,
                _ => {}
            }
            events.emit(Event::Peers(event.peers)).await?;
        }
    }
    bail!("supervisor stopped unexpectedly")
}

#[cfg(all(test, feature = "embedded"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_needs_an_acknowledgement_once_initialization_has_started() {
        let (stop, mut stopped) = watch::channel(false);
        let pending = async {
            stop.send_replace(true);
            std::future::pending::<Result<Backend>>().await
        };
        let outcome = await_open(DriverKind::Netbird, pending, &mut stopped).await;
        assert!(matches!(outcome, Err(Outcome::Unconfirmed(_))));
        let unpolled = async { panic!("cancelled before initialization") };
        let outcome = await_open(DriverKind::Netbird, unpolled, &mut stopped).await;
        assert!(matches!(outcome, Err(Outcome::Stopped)));
    }
}
