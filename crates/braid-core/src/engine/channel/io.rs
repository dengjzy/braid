//! The I/O owner is the only task that opens or closes a transport. It never
//! borrows the router. Every pending operation is interrupted on shutdown.
use super::{Datagram, Event, Events, Outcome, QUEUE_CAPACITY, STOP_DEADLINE};
use crate::transport::DirectTransport;

use crate::{config::DriverKind, transport::ChannelOptions};
use anyhow::{bail, Result};

use anyhow::{ensure, Context};

use braid_proto::rpc::StartParams;

use braid_proto::rpc::{PeersResult, StatusResult};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout, MissedTickBehavior};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);

// Native teardown needs as much time as a normal channel stop; unit tests use
// a short grace so cancellation tests remain fast.
#[cfg(not(test))]
const CANCEL_GRACE: Duration = Duration::from_secs(10);
#[cfg(test)]
const CANCEL_GRACE: Duration = Duration::from_millis(25);

pub(super) enum Source {
    Direct(Arc<DirectTransport>),

    Library(ChannelOptions),
}

enum Backend {
    Direct(Arc<DirectTransport>),
    #[cfg(feature = "braid-native")]
    Native(braid_native::Bridge),
}

impl From<braid_proto::channel::ChannelPacket> for Datagram {
    fn from(frame: braid_proto::channel::ChannelPacket) -> Self {
        Self {
            peer_addr: frame.peer_addr,
            flags: frame.flags,
            payload: frame.payload,
        }
    }
}

impl Backend {
    async fn open(
        driver: DriverKind,
        options: ChannelOptions,
        _stop: watch::Receiver<bool>,
    ) -> Result<Self> {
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
            listen_port: options.listen_port,
            driver_config: options.driver_config,
        };
        let _ = &params;
        #[allow(unreachable_patterns)]
        match driver {
            #[cfg(feature = "braid-native")]
            DriverKind::Tailscale
            | DriverKind::Netbird
            | DriverKind::Easytier
            | DriverKind::Vnt
            | DriverKind::Zerotier => Ok(Self::Native(
                braid_native::open_until(driver.as_str(), params, _stop).await?,
            )),
            DriverKind::Direct => bail!("Direct requires a bound UDP socket"),
            _ => bail!("channel {driver} unavailable"),
        }
    }

    async fn send(&self, packet: &Datagram) -> Result<usize> {
        let Datagram {
            payload,
            peer_addr,
            flags,
        } = packet;
        let _ = flags;
        match self {
            Self::Direct(socket) => Ok(socket.send_to(payload, *peer_addr).await?),
            #[cfg(feature = "braid-native")]
            Self::Native(bridge) => bridge.send_to(payload, *peer_addr, *flags).await,
        }
    }

    async fn recv(&self, buf: &mut [u8]) -> Result<Datagram> {
        match self {
            Self::Direct(socket) => {
                let (n, peer_addr) = socket.recv_from(buf).await?;
                Ok(Datagram {
                    peer_addr,
                    flags: 0,
                    payload: buf[..n].to_vec(),
                })
            }
            #[cfg(feature = "braid-native")]
            Self::Native(bridge) => bridge.recv().await.map(Into::into),
        }
    }

    async fn status(&self) -> Result<StatusResult> {
        match self {
            Self::Direct(_) => unreachable!("Direct has no control plane"),
            #[cfg(feature = "braid-native")]
            Self::Native(bridge) => bridge.status().await,
        }
    }

    async fn peers(&self) -> Result<PeersResult> {
        match self {
            Self::Direct(_) => unreachable!("Direct has no control plane"),
            #[cfg(feature = "braid-native")]
            Self::Native(bridge) => bridge.peers().await,
        }
    }

    async fn stop(self) -> Result<Option<&'static str>> {
        match self {
            Self::Direct(_) => Ok(None),
            #[cfg(feature = "braid-native")]
            Self::Native(bridge) => bridge.stop_with_reason().await,
        }
    }
}

/// The adapter owns cancellation while opening. A normal return confirms
/// either a clean failure or a live handle we can explicitly close. Dropping
/// an unfinished open requests cancellation but does not prove teardown.

#[cfg(test)]
async fn await_open(
    driver: DriverKind,
    open: impl std::future::Future<Output = Result<Backend>>,
    stopped: &mut watch::Receiver<bool>,
) -> Result<Backend, Outcome> {
    // The ZeroTier adapter allows 30s to start and 300s for authorization.
    // Give each library time to report its own recoverable login failures.
    let limit = Duration::from_secs(if driver == DriverKind::Zerotier {
        360
    } else {
        90
    });
    await_open_with(open, stopped, None, limit, CANCEL_GRACE).await
}

async fn await_open_with(
    open: impl std::future::Future<Output = Result<Backend>>,
    stopped: &mut watch::Receiver<bool>,
    cancel: Option<&watch::Sender<bool>>,
    limit: Duration,
    cancel_grace: Duration,
) -> Result<Backend, Outcome> {
    if *stopped.borrow() {
        return Err(Outcome::Stopped);
    }
    tokio::pin!(open);
    let mut cancelled = false;
    let result = tokio::select! {
        biased;
        _ = stopped.changed() => {
            cancelled = true;
            timeout(cancel_grace, &mut open).await
        }
        result = timeout(limit, &mut open) => result,
    };
    if cancelled {
        return match result {
            Ok(Ok(backend)) => Ok(backend),
            Ok(Err(error)) => Err(Outcome::Retry(error.context("open channel"))),
            Err(_) => Err(Outcome::Unconfirmed(anyhow::anyhow!(
                "channel startup cancelled without acknowledgement"
            ))),
        };
    }
    match result {
        Ok(Ok(backend)) => Ok(backend),
        Ok(Err(error)) => Err(Outcome::Retry(error.context("open channel"))),
        Err(_) => {
            // A startup timeout is a transient failure when the open future
            // acknowledges cancellation. Signal stop, then wait for the
            // adapter to prove teardown instead of quarantining immediately.
            if let Some(cancel) = cancel {
                cancel.send_replace(true);
            }
            match timeout(cancel_grace, &mut open).await {
                Ok(Ok(backend)) => match timeout(cancel_grace, backend.stop()).await {
                    Ok(Ok(_)) => Err(Outcome::Failed(anyhow::anyhow!("channel start timed out"))),
                    Ok(Err(error)) => Err(Outcome::Unconfirmed(error)),
                    Err(_) => Err(Outcome::Unconfirmed(anyhow::anyhow!(
                        "channel startup stop timed out"
                    ))),
                },
                Ok(Err(_)) => Err(Outcome::Failed(anyhow::anyhow!("channel start timed out"))),
                Err(_) => Err(Outcome::Unconfirmed(anyhow::anyhow!(
                    "channel startup cancelled without acknowledgement"
                ))),
            }
        }
    }
}

pub(super) async fn run(
    source: Source,
    events: Events,
    tx: mpsc::Receiver<Datagram>,
    mut stopped: watch::Receiver<bool>,
    cancel: watch::Sender<bool>,
) -> Outcome {
    let backend = match source {
        Source::Direct(socket) => Backend::Direct(socket),

        Source::Library(options) => {
            let open = Backend::open(events.driver, options, stopped.clone());
            let limit = Duration::from_secs(if events.driver == DriverKind::Zerotier {
                360
            } else {
                90
            });
            match await_open_with(open, &mut stopped, Some(&cancel), limit, CANCEL_GRACE).await {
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
    let stopped = timeout(STOP_DEADLINE, backend.stop())
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("stop timed out")));
    after_stop(result, stopped)
}

fn after_stop(result: Result<()>, stopped: Result<Option<&'static str>>) -> Outcome {
    match stopped {
        Ok(reason) => match result {
            Ok(()) => Outcome::Stopped,
            Err(error) => Outcome::Retry(match reason {
                Some(reason) => error.context(reason),
                None => error,
            }),
        },
        Err(error) => Outcome::Unconfirmed(error),
    }
}

async fn serve(backend: &Backend, events: &Events, tx: mpsc::Receiver<Datagram>) -> Result<()> {
    {
        let start: Option<braid_proto::rpc::StartResult> = match backend {
            Backend::Direct(_) => None,
            #[cfg(feature = "braid-native")]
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

use self::poll as monitor;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_shutdown_preserves_retry_reason_without_quarantine() {
        let failed = || Err(anyhow::anyhow!("channel receive failed repeatedly"));
        let reason = "ZeroTier controller refresh timed out";
        let Outcome::Retry(err) = after_stop(failed(), Ok(Some(reason))) else {
            panic!("expected a retry");
        };
        assert_eq!(err.to_string(), reason);
        assert!(matches!(
            after_stop(Ok(()), Ok(Some(reason))),
            Outcome::Stopped
        ));
        assert!(matches!(
            after_stop(failed(), Err(anyhow::anyhow!("shutdown failed"))),
            Outcome::Unconfirmed(_)
        ));
    }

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

    #[tokio::test]
    async fn startup_timeout_with_clean_cancellation_is_retryable() {
        let (cancel, mut stopped) = watch::channel(false);
        let mut open_stop = cancel.subscribe();
        let open = async move {
            open_stop.changed().await.ok();
            Err(anyhow::anyhow!("start cancelled"))
        };
        let outcome = await_open_with(
            open,
            &mut stopped,
            Some(&cancel),
            Duration::from_millis(20),
            Duration::from_secs(1),
        )
        .await;
        match outcome {
            Err(Outcome::Failed(error)) => {
                assert!(error.to_string().contains("channel start timed out"));
            }
            _ => panic!("expected retryable Failed outcome"),
        }
        assert!(*cancel.borrow());

        let (cancel, mut stopped) = watch::channel(false);
        let pending = std::future::pending::<Result<Backend>>();
        let outcome = await_open_with(
            pending,
            &mut stopped,
            Some(&cancel),
            Duration::from_millis(20),
            Duration::from_millis(30),
        )
        .await;
        assert!(matches!(outcome, Err(Outcome::Unconfirmed(_))));
        assert!(*cancel.borrow());
    }
}
