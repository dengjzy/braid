//! One slot per configured channel, owned by the routing actor. Each open gets
//! fresh queues and a generation. Only this actor can replace an instance, and
//! only after the previous owner has acknowledged teardown.
mod io;
use self::io::{run, Source};
use super::{ComponentStatus, Input};
use crate::config::DriverKind;
use crate::diagnostics::{Event as LogEvent, Log};
use crate::lazy::DriverLifecycle;

use crate::transport::{ChannelOptions, ChannelSnapshot, DirectTransport};
use anyhow::{ensure, Context, Result};

use braid_proto::rpc::StartResult;
use braid_proto::rpc::{PeerEndpoint, StatusResult};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const QUEUE_CAPACITY: usize = 128;
const MIN_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
const STOP_DEADLINE: Duration = Duration::from_secs(10);

/// Counts for this node's lifetime, including prior generations. Local writes
/// are counted separately from admission to the queue and peer acknowledgements.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ChannelStats {
    pub tx_enqueued: u64,
    pub tx_packets: u64,
    pub tx_bytes: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
    pub rx_packets: u64,
    pub rx_bytes: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub poll_errors: u64,
    pub tx_queue: usize,
    pub rx_queue: usize,
    pub queue_capacity: usize,
}

#[derive(Default)]
struct Counters {
    tx_enqueued: AtomicU64,
    tx_packets: AtomicU64,
    tx_bytes: AtomicU64,
    tx_errors: AtomicU64,
    tx_dropped: AtomicU64,
    rx_packets: AtomicU64,
    rx_bytes: AtomicU64,
    rx_errors: AtomicU64,
    rx_dropped: AtomicU64,
    poll_errors: AtomicU64,
    rx_queue: AtomicUsize,
}

impl Counters {
    fn snapshot(&self, tx_queue: usize) -> ChannelStats {
        ChannelStats {
            tx_enqueued: self.tx_enqueued.load(Relaxed),
            tx_packets: self.tx_packets.load(Relaxed),
            tx_bytes: self.tx_bytes.load(Relaxed),
            tx_errors: self.tx_errors.load(Relaxed),
            tx_dropped: self.tx_dropped.load(Relaxed),
            rx_packets: self.rx_packets.load(Relaxed),
            rx_bytes: self.rx_bytes.load(Relaxed),
            rx_errors: self.rx_errors.load(Relaxed),
            rx_dropped: self.rx_dropped.load(Relaxed),
            poll_errors: self.poll_errors.load(Relaxed),
            tx_queue,
            rx_queue: self.rx_queue.load(Relaxed),
            queue_capacity: QUEUE_CAPACITY,
        }
    }
}

pub(crate) struct Datagram {
    pub peer_addr: SocketAddr,
    pub flags: u8,
    pub payload: Vec<u8>,
}

pub(crate) enum Event {
    Packet(Datagram),
    Ready(StartResult),
    Status(StatusResult),
    StatusUnavailable,
    Peers(Vec<PeerEndpoint>),
}

struct Events {
    driver: DriverKind,
    generation: u64,
    input: mpsc::Sender<Input>,
    stats: Arc<Counters>,
}

impl Events {
    async fn emit(&self, event: Event) -> Result<()> {
        self.input
            .send(Input::Channel(self.driver, self.generation, event))
            .await
            .map_err(|_| anyhow::anyhow!("engine stopped"))
    }
}

enum Outcome {
    Stopped,
    Retry(anyhow::Error),
    Failed(anyhow::Error),
    Unconfirmed(anyhow::Error),
}

struct Instance {
    tx: mpsc::Sender<Datagram>,
    cancel: watch::Sender<bool>,
    task: JoinHandle<Outcome>,
}

pub(super) struct Channel {
    pub(super) log: Log,
    #[cfg(target_os = "linux")]
    pub direct_socket: std::sync::Weak<DirectTransport>,
    driver: DriverKind,
    pub options: Option<ChannelOptions>,
    direct_addr: Option<SocketAddr>,
    pub desired: bool,
    pub state: DriverLifecycle,
    pub online: bool,
    pub endpoints: Vec<PeerEndpoint>,
    generation: u64,
    live: Option<Instance>,
    info: ChannelSnapshot,
    detail: Option<String>,
    stats: Arc<Counters>,
    retry_at: Option<Instant>,
    backoff: Duration,
    running_since: Option<Instant>,
    stopping_since: Option<Instant>,
    restart_required: bool,
}

impl Channel {
    pub fn new(
        driver: DriverKind,
        options: Option<ChannelOptions>,
        direct_addr: Option<SocketAddr>,
        desired: bool,
    ) -> Self {
        debug_assert_eq!(driver == DriverKind::Direct, direct_addr.is_some());
        debug_assert_eq!(driver != DriverKind::Direct, options.is_some());
        Self {
            log: Log::default(),
            driver,
            options,
            direct_addr,
            #[cfg(target_os = "linux")]
            direct_socket: Default::default(),
            desired,
            state: DriverLifecycle::Sleeping,
            online: false,
            endpoints: Vec::new(),
            generation: 0,
            live: None,
            info: ChannelSnapshot::default(),
            detail: None,
            stats: Arc::default(),
            retry_at: None,
            backoff: MIN_RETRY,
            running_since: None,
            stopping_since: None,
            restart_required: false,
        }
    }

    pub fn can_wake(&self) -> Result<()> {
        ensure!(
            !self.restart_required,
            "{} stop unconfirmed, restart Braid",
            self.driver
        );
        Ok(())
    }

    pub fn needs_start(&self, now: Instant) -> bool {
        self.desired
            && self.live.is_none()
            && !self.restart_required
            && self.retry_at.is_none_or(|at| now >= at)
    }

    pub fn sleeping(&self) -> bool {
        // Stopping still owns a live task and its native memory/thread until
        // reaped. Reporting it as sleeping lets the lazy scheduler start a
        // replacement and break the top_k + 1 memory cap.
        self.live.is_none()
            && matches!(
                self.state,
                DriverLifecycle::Sleeping | DriverLifecycle::Stopping
            )
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
            && !matches!(
                self.state,
                DriverLifecycle::Sleeping | DriverLifecycle::Stopping
            )
            && self
                .live
                .as_ref()
                .is_some_and(|live| !live.task.is_finished())
    }

    fn snapshot(&self) -> ChannelSnapshot {
        self.info.clone()
    }

    pub fn ready_addr(&self) -> Option<SocketAddr> {
        if !self.online || self.sleeping() {
            return None;
        }
        let start = self.snapshot().start?;
        (!start.self_underlay_ip.is_unspecified() && start.listen_port != 0)
            .then(|| SocketAddr::new(start.self_underlay_ip, start.listen_port))
    }

    pub fn component(&self, pinned_by: Vec<String>) -> ComponentStatus {
        let sidecar = (self.options.is_some() && self.state != DriverLifecycle::Sleeping)
            .then(|| self.snapshot());
        let mut state = self.state;
        if !self.sleeping()
            && self.state != DriverLifecycle::Stopping
            && sidecar.as_ref().is_some_and(|s| s.start.is_some())
        {
            state = DriverLifecycle::Running;
        }
        ComponentStatus {
            driver: self.driver,
            embedded: true,
            mock_loopback: self.options.as_ref().is_some_and(|options| {
                options.driver_config.get("mock_loopback") == Some(&serde_json::Value::Bool(true))
            }),
            detail: self.detail.clone(),
            generation: self.generation,
            restart_required: self.restart_required,
            online: self.online && state == DriverLifecycle::Running,
            peer_count: self.endpoints.iter().filter(|peer| peer.online).count(),
            stats: self.stats.snapshot(
                self.live
                    .as_ref()
                    .map_or(0, |live| QUEUE_CAPACITY - live.tx.capacity()),
            ),
            last_error: sidecar.as_ref().unwrap_or(&self.info).last_error.clone(),
            binary: None,
            direct_addr: self
                .direct_addr
                .filter(|_| state == DriverLifecycle::Running),
            rss_bytes: None,
            sidecar,
            state,
            pinned_by,
        }
    }

    /// Direct is bound during engine setup so callers can immediately learn its
    /// ephemeral address. Reopening reuses that address, even with listen port 0.
    pub async fn start(
        &mut self,
        input: &mpsc::Sender<Input>,
        direct: Option<Arc<DirectTransport>>,
    ) -> Result<()> {
        self.can_wake()?;
        ensure!(self.live.is_none(), "channel still active");
        if self.retry_at.take().is_some() {
            self.info.restart_count += 1;
        }
        self.info.restart_delay_ms = None;
        self.generation += 1;
        let source = if let Some(addr) = self.direct_addr {
            let transport = match direct {
                Some(transport) => transport,
                None => Arc::new(
                    DirectTransport::bind(addr)
                        .await
                        .context("rebind Direct UDP")?,
                ),
            };
            self.state = DriverLifecycle::Running;
            self.online = true;
            self.info.last_error = None;
            self.running_since = Some(Instant::now());
            #[cfg(target_os = "linux")]
            {
                self.direct_socket = Arc::downgrade(&transport);
            }
            Source::Direct(transport)
        } else {
            self.state = DriverLifecycle::Starting;
            let options = self.options.as_ref().expect("configured channel").clone();

            let source = Source::Library(options);

            source
        };
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let (cancel, stopped) = watch::channel(false);
        let events = Events {
            driver: self.driver,
            generation: self.generation,
            input: input.clone(),
            stats: self.stats.clone(),
        };
        let task_cancel = cancel.clone();
        self.log.channel(LogEvent::ChannelStarting, self.driver, None);
        if self.direct_addr.is_some() {
            self.log.channel(LogEvent::ChannelReady, self.driver, None);
        }
        tracing::info!(driver = %self.driver, "channel starting");
        self.live = Some(Instance {
            tx,
            cancel,

            task: tokio::spawn(run(source, events, rx, stopped, task_cancel)),
        });
        Ok(())
    }

    pub fn ready(&mut self, start: StartResult) {
        self.log.channel(LogEvent::ChannelReady, self.driver, None);
        self.running_since = Some(Instant::now());
        self.info.last_error = None;
        tracing::info!(
            driver = %self.driver,
            underlay = %start.self_underlay_ip,
            port = start.listen_port,
            "channel ready"
        );
        self.info.start = Some(start);
        self.state = DriverLifecycle::Running;
    }

    pub fn status(&mut self, status: StatusResult) {
        self.info.key_expiry = status.key_expiry;
        if let Some(start) = &mut self.info.start {
            start.self_underlay_ip = status.self_underlay_ip;
        }

        {
            self.info.last_error = None;
            self.detail = (!status.detail.is_empty()).then_some(status.detail);
        }
    }

    pub fn status_unavailable(&mut self) {
        self.info.last_error = Some("Channel status unavailable".to_owned());
        self.detail = None;
    }

    pub fn try_send(&self, payload: &[u8], peer_addr: SocketAddr, flags: u8) -> bool {
        if self.sleeping() || !self.online {
            return false;
        }
        let Some(live) = &self.live else { return false };
        let Ok(slot) = live.tx.try_reserve() else {
            self.stats.tx_dropped.fetch_add(1, Relaxed);
            return false;
        };
        slot.send(Datagram {
            peer_addr,
            flags,
            payload: payload.to_vec(),
        });
        self.stats.tx_enqueued.fetch_add(1, Relaxed);
        true
    }

    pub fn retry(&mut self, error: anyhow::Error, now: Instant) {
        self.detail = None;
        if self
            .running_since
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= MAX_RETRY)
        {
            self.backoff = MIN_RETRY;
        }
        let delay = self.backoff;
        self.backoff = (delay * 2).min(MAX_RETRY);
        self.info.last_error = Some(format!("{error:#}"));
        self.info.restart_delay_ms = Some(delay.as_millis() as u64);
        self.retry_at = Some(now + delay);
        self.state = DriverLifecycle::Starting;
        self.log.channel(LogEvent::ChannelRetry, self.driver, Some(delay.as_secs()));
        tracing::warn!(driver = %self.driver, %error, retry_secs = delay.as_secs(), "channel unavailable");
    }

    pub fn stop(&mut self, now: Instant) {
        self.online = false;
        self.endpoints.clear();
        self.retry_at = None;
        self.detail = None;
        self.info.key_expiry = None;
        if let Some(live) = &self.live {
            if self.state != DriverLifecycle::Stopping {
                self.log.channel(LogEvent::ChannelStopping, self.driver, None);
                tracing::info!(driver = %self.driver, "channel stopping");
            }
            self.state = DriverLifecycle::Stopping;
            self.stopping_since.get_or_insert(now);
            live.cancel.send_replace(true);
        } else if !self.restart_required {
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.online = false;
        self.state = DriverLifecycle::Sleeping;
        self.info = ChannelSnapshot::default();
        self.backoff = MIN_RETRY;
        self.stopping_since = None;
        self.running_since = None;
    }

    fn quarantine(&mut self, reason: anyhow::Error) {
        self.state = DriverLifecycle::Stopping;
        self.detail = None;
        self.online = false;
        self.restart_required = true;
        self.info.start = None;
        self.info.last_error = Some(format!(
            "Channel shutdown unconfirmed ({reason:#}). Restart Braid."
        ));
        self.log.channel(LogEvent::ChannelIsolated, self.driver, None);
        tracing::error!(driver = %self.driver, %reason, "channel isolated, restart Braid");
    }

    /// Called on the tick only for completed instances. A failed/unknown stop
    /// never gives a new generation access to the same port or state directory.
    pub async fn reap(&mut self, now: Instant) -> bool {
        let Some(live) = &self.live else { return false };
        if !live.task.is_finished() {
            if !self.restart_required
                && self
                    .stopping_since
                    .is_some_and(|at| now.saturating_duration_since(at) >= STOP_DEADLINE)
            {
                self.quarantine(anyhow::anyhow!("stop timed out"));
            }
            return false;
        }
        let live = self.live.take().expect("checked above");
        self.stats.rx_queue.store(0, Relaxed);
        self.online = false;
        self.info.start = None;
        self.info.key_expiry = None;
        self.endpoints.clear();
        let result = live.task.await;
        if self.restart_required {
            return true;
        }
        match result {
            Ok(Outcome::Stopped) => {
                self.log.channel(LogEvent::ChannelSleeping, self.driver, None);
                tracing::info!(driver = %self.driver, "channel sleeping");
                self.reset();
            }
            Ok(Outcome::Retry(error) | Outcome::Failed(error))
                if self.desired && !self.sleeping() =>
            {
                self.retry(error, now)
            }
            Ok(Outcome::Retry(_) | Outcome::Failed(_)) => self.reset(),
            Ok(Outcome::Unconfirmed(error)) => self.quarantine(error),
            Err(_) => self.quarantine(anyhow::anyhow!("channel task aborted")),
        }
        true
    }

    pub async fn finish(&mut self) -> Result<()> {
        if let Some(live) = self.live.take() {
            let deadline = self.stopping_since.unwrap_or_else(Instant::now) + STOP_DEADLINE;
            match tokio::time::timeout_at(deadline.into(), live.task)
                .await
                .context("stop timed out")??
            {
                Outcome::Stopped | Outcome::Retry(_) | Outcome::Failed(_) => {}
                Outcome::Unconfirmed(error) => return Err(error),
            }
        }
        self.can_wake()
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        if let Some(live) = &self.live {
            live.cancel.send_replace(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    async fn start_direct(input: &mpsc::Sender<Input>) -> (Channel, SocketAddr) {
        let bound = DirectTransport::bind(([127, 0, 0, 1], 0).into())
            .await
            .unwrap();
        let addr = bound.local_addr().unwrap();
        let mut channel = Channel::new(DriverKind::Direct, None, Some(addr), true);
        channel.start(input, Some(Arc::new(bound))).await.unwrap();
        (channel, addr)
    }

    async fn stop_and_reap(channel: &mut Channel) {
        channel.stop(Instant::now());
        channel.stop(Instant::now());
        timeout(Duration::from_secs(2), async {
            while !channel.reap(Instant::now()).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(channel.state, DriverLifecycle::Sleeping);
    }

    #[tokio::test]
    async fn enqueue_is_bounded_and_distinct_from_a_completed_write() {
        let (tx, _rx) = mpsc::channel(1);
        let (mut channel, addr) = start_direct(&tx).await;
        let generation = channel.generation;
        assert!(channel.accepts(generation));
        // No yield on this current-thread runtime. The I/O task has not run.
        for _ in 0..QUEUE_CAPACITY {
            assert!(channel.try_send(b"frame", addr, 0));
        }
        assert!(!channel.try_send(b"overflow", addr, 0));
        let stats = channel.component(Vec::new()).stats;
        assert_eq!(stats.tx_queue, QUEUE_CAPACITY);
        assert_eq!(stats.tx_enqueued, QUEUE_CAPACITY as u64);
        assert_eq!(stats.tx_packets, 0);
        assert_eq!(stats.tx_dropped, 1);
        stop_and_reap(&mut channel).await;
        assert!(!channel.accepts(generation));
        assert!(!channel.try_send(b"late", addr, 0));
        channel.start(&tx, None).await.unwrap();
        assert!(channel.accepts(generation + 1));
        assert!(!channel.accepts(generation));
        assert_eq!(channel.component(Vec::new()).stats.tx_queue, 0);
        stop_and_reap(&mut channel).await;
    }

    #[tokio::test]
    async fn a_full_inbound_queue_does_not_block_send_or_stop() {
        let (tx, mut rx) = mpsc::channel(1);
        let (mut channel, addr) = start_direct(&tx).await;
        let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for _ in 0..(QUEUE_CAPACITY * 4) {
            peer.send_to(b"in", addr).await.unwrap();
            tokio::task::yield_now().await;
        }
        let stats = channel.component(Vec::new()).stats;
        assert_eq!(stats.rx_queue, QUEUE_CAPACITY);
        assert!(stats.rx_dropped > 0);
        assert!(channel.try_send(b"out", peer.local_addr().unwrap(), 0));
        let mut buf = [0; 3];
        let (len, from) = timeout(Duration::from_secs(2), peer.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((len, from, buf), (3, addr, *b"out"));
        stop_and_reap(&mut channel).await;
        assert_eq!(channel.component(Vec::new()).stats.rx_queue, 0);
        let Input::Channel(driver, generation, Event::Packet(packet)) = rx.recv().await.unwrap()
        else {
            panic!("expected a tagged datagram");
        };
        assert_eq!(driver, DriverKind::Direct);
        assert_eq!(packet.peer_addr, peer.local_addr().unwrap());
        assert_eq!(packet.payload, b"in");
        assert_eq!(packet.flags, 0);
        assert!(!channel.accepts(generation));
        std::net::UdpSocket::bind(addr).unwrap();
    }

    #[tokio::test]
    async fn stopping_with_a_live_handle_is_not_sleeping() {
        let (tx, _rx) = mpsc::channel(1);
        let (mut channel, _) = start_direct(&tx).await;
        let generation = channel.generation;
        assert!(!channel.sleeping());
        let now = Instant::now();
        channel.stop(now);
        assert_eq!(channel.state, DriverLifecycle::Stopping);
        assert!(channel.live.is_some());
        assert!(!channel.sleeping());
        assert!(!channel.accepts(generation));
        assert!(!channel.needs_start(now + MAX_RETRY));
        stop_and_reap(&mut channel).await;
        assert!(channel.sleeping());
        assert!(channel.needs_start(now + MAX_RETRY));
    }

    #[tokio::test]
    async fn unconfirmed_stop_is_never_overridden_by_a_late_completion() {
        let (tx, _rx) = mpsc::channel(1);
        let (mut channel, _) = start_direct(&tx).await;
        let now = Instant::now();
        channel.stop(now);
        // The runtime has not polled the owner. Simulate a missed deadline.
        assert!(!channel.reap(now + STOP_DEADLINE).await);
        assert!(channel.component(Vec::new()).restart_required);
        while !channel.reap(now + STOP_DEADLINE).await {
            tokio::task::yield_now().await;
        }
        channel.stop(now);
        assert!(channel.can_wake().is_err());
        assert!(!channel.needs_start(now + MAX_RETRY));
        assert!(channel.start(&tx, None).await.is_err());
        assert!(channel.finish().await.is_err());
    }
}
