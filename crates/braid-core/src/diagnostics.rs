//! The support log is deliberately separate from free-form tracing. Only typed,
//! bounded values may cross the persistence/export boundary. Never add raw errors,
//! addresses, paths, node names, tokens or provider strings to an event.
mod journal;

use crate::config::DriverKind;
use crate::crypto::unix_time_ms;
use crate::engine::{ChannelStats, ComponentStatus, EngineHandle, EngineStatus};
use crate::lazy::DriverLifecycle;
use crate::link_router::{LinkState, RouterEvent, SwitchReason};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fmt::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const HISTORY: usize = 512;
const MAX_PEERS: usize = 128;
const MAX_LINKS: usize = 12;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub persist: bool,
    pub retention_days: u16,
    pub file_kib: u64,
    pub files: usize,
    pub metrics: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            persist: true,
            retention_days: 14,
            file_kib: 1024,
            files: 4,
            metrics: false,
        }
    }
}

impl LogConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            (1..=365).contains(&self.retention_days),
            "logging.retention_days must be 1..=365"
        );
        ensure!(
            (64..=16384).contains(&self.file_kib),
            "logging.file_kib must be 64..=16384"
        );
        ensure!(
            (1..=10).contains(&self.files),
            "logging.files must be 1..=10"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Ord, PartialOrd, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    EngineStarted,
    EngineStopped,
    EngineFailed,
    NetworkChanged,
    ChannelStarting,
    ChannelReady,
    ChannelOnline,
    ChannelOffline,
    ChannelRetry,
    ChannelStopping,
    ChannelSleeping,
    ChannelIsolated,
    SessionEstablished,
    RouteSwitched,
    StunDiscovered,
    RelayConnected,
    RelayRetry,
    ExitChanged,
    ExitFailed,
    UpdateChecked,
    UpdateCheckFailed,
    UpdateStaged,
    UpdateFailed,
    UpdateConfirmed,
    UpdateRolledBack,
    DebugEnabled,
    DebugDisabled,
    ChannelSample,
}

impl Event {
    fn level(self) -> Level {
        match self {
            Self::ChannelSample => Level::Debug,
            Self::ChannelRetry
            | Self::ChannelOffline
            | Self::RelayRetry
            | Self::UpdateCheckFailed
            | Self::UpdateRolledBack => Level::Warn,
            Self::ChannelIsolated | Self::EngineFailed | Self::ExitFailed | Self::UpdateFailed => {
                Level::Error
            }
            _ => Level::Info,
        }
    }
}

fn cutoff(retention_days: u16) -> u64 {
    unix_time_ms().saturating_sub(u64::from(retention_days) * 86_400_000)
}

/// A random per-start label, unrelated to the node identity or transport sessions.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub id: u32,
    pub version: (u64, u64, u64),
    pub rank: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    pub timestamp_ms: u64,
    pub level: Level,
    pub event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<DriverKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_driver: Option<DriverKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<SwitchReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_gap_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<Sample>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub online: bool,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub dropped: u64,
    pub errors: u64,
}

impl Entry {
    fn new(event: Event) -> Self {
        Self {
            event,
            run: None,
            route_gap_ms: None,
            previous_path: None,
            path: None,
            level: event.level(),
            timestamp_ms: unix_time_ms(),
            driver: None,
            peer: None,
            previous_driver: None,
            reason: None,
            detection_ms: None,
            retry_secs: None,
            sample: None,
        }
    }
}

#[derive(Debug, Default)]
struct WriteHealth {
    failed: AtomicBool,
    cleanup_failed: AtomicBool,
    dropped: AtomicU64,
}

#[derive(Debug)]
struct Inner {
    started: Instant,
    retention_days: u16,
    run: Run,
    salt: [u8; 32],
    history: Mutex<VecDeque<Entry>>,
    writer: Option<journal::Writer>,
    health: Arc<WriteHealth>,
    debug_until: AtomicU64,
    metrics: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Log(Option<Arc<Inner>>);

#[derive(Debug, Serialize, Deserialize)]
pub struct LogPage {
    pub persistent: bool,
    pub write_error: bool,
    pub dropped: u64,
    pub debug_remaining_secs: u64,
    pub entries: Vec<Entry>,
}

fn driver(link: &str) -> Option<DriverKind> {
    match link.split('/').next()? {
        "direct" => Some(DriverKind::Direct),
        "netbird" => Some(DriverKind::Netbird),
        "tailscale" => Some(DriverKind::Tailscale),
        "zerotier" => Some(DriverKind::Zerotier),
        "easytier" => Some(DriverKind::Easytier),
        "vnt" => Some(DriverKind::Vnt),
        _ => None,
    }
}

impl Log {
    pub(crate) fn open(base: Option<&Path>, config: &LogConfig) -> Self {
        let health = Arc::<WriteHealth>::default();
        let mut history = VecDeque::with_capacity(HISTORY);
        let base = base.filter(|_| config.persist);
        let writer = base.and_then(|path| {
            match journal::Writer::start(path, config, health.clone(), &mut history) {
                Ok(writer) => Some(writer),
                Err(_) => {
                    health.failed.store(true, Relaxed);
                    tracing::warn!("diagnostic journal unavailable, keeping events in memory");
                    None
                }
            }
        });
        // A supervisor can restore the binary before the new engine has a
        // chance to log anything. Import that result once on the next start.
        let missed = base
            .and_then(|root| {
                crate::update::last_upgrade(&root.join("state"))
                    .ok()
                    .flatten()
            })
            .filter(|last| {
                last.timestamp_ms >= cutoff(config.retention_days)
                    && history
                        .back()
                        .is_none_or(|e| e.timestamp_ms < last.timestamp_ms)
            });
        let log = Self(Some(Arc::new(Inner {
            started: Instant::now(),
            run: Run {
                id: rand::random(),
                version: (
                    env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap(),
                    env!("CARGO_PKG_VERSION_MINOR").parse().unwrap(),
                    env!("CARGO_PKG_VERSION_PATCH").parse().unwrap(),
                ),
                rank: crate::update::core_build_version().1,
            },
            retention_days: config.retention_days,
            salt: rand::random(),
            history: Mutex::new(history),
            writer,
            health,
            debug_until: AtomicU64::new(0),
            metrics: config.metrics,
        })));
        if let Some(last) = missed {
            let event = match last.result {
                crate::update::UpgradeResult::Confirmed => Event::UpdateConfirmed,
                _ => Event::UpdateRolledBack,
            };
            log.push(Entry {
                timestamp_ms: last.timestamp_ms,
                ..Entry::new(event)
            });
        }
        log
    }

    fn alias(&self, name: &str) -> u32 {
        let Some(inner) = &self.0 else { return 0 };
        let digest = Sha256::new()
            .chain_update(inner.salt)
            .chain_update(name.as_bytes())
            .finalize();
        u32::from_be_bytes(digest[..4].try_into().unwrap())
    }

    fn push(&self, mut entry: Entry) {
        if let Some(inner) = &self.0 {
            entry.run = Some(inner.run);
            let mut history = inner.history.lock().unwrap_or_else(|e| e.into_inner());
            if history.len() >= HISTORY {
                history.pop_front();
            }
            if let Some(writer) = &inner.writer {
                if !writer.enqueue(entry.clone()) {
                    inner.health.dropped.fetch_add(1, Relaxed);
                }
            }
            history.push_back(entry);
        }
    }

    pub(crate) fn record(&self, event: Event) {
        self.push(Entry::new(event));
    }

    pub(crate) fn channel(&self, event: Event, driver: DriverKind, retry_secs: Option<u64>) {
        self.push(Entry {
            driver: Some(driver),
            retry_secs,
            ..Entry::new(event)
        });
    }

    pub(crate) fn session(&self, peer: &str, link: &str) {
        self.push(Entry {
            peer: Some(self.alias(peer)),
            driver: driver(link),
            path: Some(self.alias(link)),
            ..Entry::new(Event::SessionEstablished)
        });
    }

    pub(crate) fn route(&self, event: &RouterEvent) {
        self.push(Entry {
            peer: Some(self.alias(&event.peer)),
            driver: event.new_link.as_deref().and_then(driver),
            previous_driver: event.old_link.as_deref().and_then(driver),
            reason: Some(event.reason),
            detection_ms: Some(event.detection_ms),
            route_gap_ms: event.route_gap_ms,
            path: event.new_link.as_deref().map(|id| self.alias(id)),
            previous_path: event.old_link.as_deref().map(|id| self.alias(id)),
            level: if event.new_link.is_none() {
                Level::Warn
            } else {
                Level::Info
            },
            ..Entry::new(Event::RouteSwitched)
        });
    }

    fn remaining(&self) -> u64 {
        self.0.as_ref().map_or(0, |inner| {
            inner
                .debug_until
                .load(Relaxed)
                .saturating_sub(inner.started.elapsed().as_millis() as u64)
                .div_ceil(1000)
        })
    }

    pub(crate) fn set_debug(&self, minutes: u64) -> Result<()> {
        ensure!(minutes <= 30, "debug duration must be 0..=30 minutes");
        if let Some(inner) = &self.0 {
            inner.debug_until.store(
                inner.started.elapsed().as_millis() as u64 + minutes * 60_000,
                Relaxed,
            );
            self.record(if minutes == 0 {
                Event::DebugDisabled
            } else {
                Event::DebugEnabled
            });
        }
        Ok(())
    }

    pub(crate) fn sampling(&self) -> bool {
        self.remaining() > 0
    }

    pub(crate) fn sample(&self, component: &ComponentStatus) {
        let stats = &component.stats;
        self.push(Entry {
            driver: Some(component.driver),
            sample: Some(Sample {
                online: component.online,
                tx_bytes: stats.tx_bytes,
                rx_bytes: stats.rx_bytes,
                dropped: stats.tx_dropped.saturating_add(stats.rx_dropped),
                errors: stats
                    .tx_errors
                    .saturating_add(stats.rx_errors)
                    .saturating_add(stats.poll_errors),
            }),
            ..Entry::new(Event::ChannelSample)
        });
    }

    pub(crate) fn metrics_enabled(&self) -> bool {
        self.0.as_ref().is_some_and(|i| i.metrics)
    }

    pub(crate) fn page(&self, limit: usize, level: Level) -> LogPage {
        let inner = self.0.as_ref().expect("node log initialized");
        let oldest = cutoff(inner.retention_days);
        let entries = inner
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .filter(|e| e.level >= level && e.timestamp_ms >= oldest)
            .take(limit.min(HISTORY))
            .cloned()
            .collect();
        LogPage {
            persistent: inner.writer.is_some(),
            write_error: inner.health.failed.load(Relaxed)
                || inner.health.cleanup_failed.load(Relaxed),
            dropped: inner.health.dropped.load(Relaxed),
            debug_remaining_secs: self.remaining(),
            entries,
        }
    }
}

pub fn read_history(
    base: &Path,
    config: &LogConfig,
    limit: usize,
    level: Level,
) -> Result<Vec<Entry>> {
    config.validate()?;
    Ok(journal::read(base, config)?
        .into_iter()
        .rev()
        .filter(|e| e.level >= level)
        .take(limit.min(HISTORY))
        .collect())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub schema: u16,
    pub generated_ms: u64,
    pub version: String,
    pub build_rank: u64,
    pub target: String,
    pub uptime_secs: u64,
    pub rss_bytes: Option<u64>,
    pub open_fds: Option<usize>,
    pub tun: bool,
    pub exit_route: bool,
    pub exit_proxy: bool,
    pub stun_mapped: Option<bool>,
    pub peer_count: usize,
    pub reachable: usize,
    pub peers: Vec<PeerSummary>,
    pub channels: Vec<ChannelSummary>,
    pub checks: Vec<Check>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<Probe>,
    pub log: LogPage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Probe {
    pub fused_ms: Option<f64>,
    pub tcp_connected: Option<bool>,
    pub tcp_connect_ms: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Check {
    pub code: String,
    pub level: Level,
    pub hint: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PeerSummary {
    pub peer: u32,
    pub authenticated: bool,
    pub paths_up: usize,
    pub path_count: usize,
    pub links: Vec<LinkSummary>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LinkSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<u32>,
    pub driver: Option<DriverKind>,
    pub state: LinkState,
    pub primary: bool,
    pub backup: bool,
    pub relay: bool,
    pub tcp: bool,
    pub rtt_ms: Option<f64>,
    pub loss_rate: f64,
    pub jitter_ms: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub driver: DriverKind,
    pub state: DriverLifecycle,
    pub online: bool,
    pub restart_required: bool,
    pub has_error: bool,
    pub generation: u64,
    pub stats: ChannelStats,
}

impl EngineHandle {
    pub async fn diagnostics(&self) -> Result<Report> {
        let (status, channels) = tokio::try_join!(self.status(), self.components())?;
        Ok(self.log.report(status, channels))
    }

    pub fn logs(&self, limit: usize, level: Level) -> LogPage {
        self.log.page(limit, level)
    }

    pub fn log_event(&self, event: Event) {
        self.log.record(event);
    }
}

impl Log {
    fn report(&self, status: EngineStatus, components: Vec<ComponentStatus>) -> Report {
        let mut checks = Vec::new();
        let mut issue = |code: &str, level, hint: &str| {
            checks.push(Check {
                code: code.into(),
                level,
                hint: hint.into(),
            })
        };
        let exit = &status.exit_node;
        let log = self.page(200, Level::Debug);
        if exit.tun_name.is_none() {
            issue(
                "no_tun",
                Level::Warn,
                "No OS tunnel. Check whether the node is running in control-only mode.",
            );
        }
        if exit.os_route_error.is_some() || exit.proxy_error.is_some() {
            issue(
                "exit_failed",
                Level::Error,
                "Check exit selection, forwarding permissions and proxy listener.",
            );
        }
        let peer_count = status.peers.len();
        let mut reachable = 0;
        let mut single = false;
        let mut peers = Vec::new();
        for (name, peer) in status.peers {
            let paths_up = peer.links.iter().filter(|l| l.state.is_up()).count();
            let authenticated = peer.session_ids.is_some();
            if paths_up > 0 && authenticated {
                reachable += 1;
                single |= paths_up == 1;
            }
            if peers.len() == MAX_PEERS {
                continue;
            }
            peers.push(PeerSummary {
                peer: self.alias(&name),
                authenticated,
                paths_up,
                path_count: peer.links.len(),
                links: peer
                    .links
                    .into_iter()
                    .take(MAX_LINKS)
                    .map(|l| LinkSummary {
                        path: Some(self.alias(&l.id)),
                        driver: driver(&l.id),
                        state: l.state,
                        primary: l.primary,
                        backup: l.backup,
                        relay: l.relay,
                        tcp: l.tcp,
                        rtt_ms: l.rtt_ms,
                        loss_rate: l.loss_rate,
                        jitter_ms: l.jitter_ms,
                    })
                    .collect(),
            });
        }
        if peer_count == 0 {
            issue(
                "no_peers",
                Level::Warn,
                "Pair a second node to test connectivity.",
            );
        } else if reachable < peer_count {
            issue(
                "peers_unreachable",
                Level::Warn,
                "Check peer availability and use braid doctor --live --peer NAME to send a probe.",
            );
        }
        if single {
            issue(
                "single_path",
                Level::Warn,
                "At least one peer has no live backup path. Check other configured channels.",
            );
        }
        if components.iter().any(|c| c.restart_required) {
            issue(
                "channel_isolated",
                Level::Error,
                "A channel is isolated. Restart Braid when a brief interruption is safe.",
            );
        }
        if components
            .iter()
            .any(|c| c.last_error.is_some() && c.state != DriverLifecycle::Sleeping)
        {
            issue(
                "channel_error",
                Level::Warn,
                "Check channel status and credentials locally with braid components.",
            );
        }
        if log.write_error || log.dropped > 0 {
            issue(
                "journal_incomplete",
                Level::Warn,
                "Check free space, directory permissions and other processes using this profile.",
            );
        }
        let (version, build_rank, _) = crate::update::core_build_version();
        Report {
            schema: 1,
            generated_ms: unix_time_ms(),
            version,
            build_rank,
            target: crate::update::current_target().into(),
            uptime_secs: self.0.as_ref().map_or(0, |i| i.started.elapsed().as_secs()),
            rss_bytes: status.rss_bytes,
            open_fds: if cfg!(target_os = "linux") {
                std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count())
            } else {
                None
            },
            tun: exit.tun_name.is_some(),
            exit_route: exit.os_route_active,
            exit_proxy: exit.proxy_active,
            stun_mapped: status.stun_mapped,
            peer_count,
            reachable,
            peers,
            checks,
            probe: None,
            log,
            channels: components
                .into_iter()
                .map(|c| ChannelSummary {
                    driver: c.driver,
                    generation: c.generation,
                    stats: c.stats,
                    state: c.state,
                    online: c.online,
                    has_error: c.last_error.is_some(),
                    restart_required: c.restart_required,
                })
                .collect(),
        }
    }
}

impl Report {
    /// No per-peer labels. Cardinality is bounded by the compiled channel set.
    pub(crate) fn metrics(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "braid_uptime_seconds {}", self.uptime_secs);
        let _ = writeln!(out, "braid_peers {}", self.peer_count);
        let _ = writeln!(out, "braid_peers_reachable {}", self.reachable);
        let _ = writeln!(out, "braid_tun_active {}", u8::from(self.tun));
        let _ = writeln!(out, "braid_log_dropped_total {}", self.log.dropped);
        let _ = writeln!(
            out,
            "braid_log_write_error {}",
            u8::from(self.log.write_error)
        );
        if let Some(rss) = self.rss_bytes {
            let _ = writeln!(out, "braid_rss_bytes {rss}");
        }
        if let Some(fds) = self.open_fds {
            let _ = writeln!(out, "braid_open_fds {fds}");
        }
        for c in &self.channels {
            let s = &c.stats;
            for (metric, value) in [
                ("online", u64::from(c.online)),
                ("tx_bytes_total", s.tx_bytes),
                ("rx_bytes_total", s.rx_bytes),
                ("tx_packets_total", s.tx_packets),
                ("rx_packets_total", s.rx_packets),
                ("tx_errors_total", s.tx_errors),
                ("rx_errors_total", s.rx_errors),
                ("tx_dropped_total", s.tx_dropped),
                ("rx_dropped_total", s.rx_dropped),
                ("poll_errors_total", s.poll_errors),
                ("tx_queue", s.tx_queue as u64),
                ("rx_queue", s.rx_queue as u64),
            ] {
                let _ = writeln!(
                    out,
                    "braid_channel_{metric}{{driver=\"{}\"}} {value}",
                    c.driver
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn old_reports_without_anonymous_paths_remain_readable() {
        let old = serde_json::json!({
            "driver": "direct",
            "state": LinkState::Down,
            "primary": false, "backup": false, "relay": false, "tcp": false,
            "rtt_ms": null, "loss_rate": 0.0, "jitter_ms": 0.0
        });
        let status: LinkSummary = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(status.path, None);
        assert_eq!(serde_json::to_value(status).unwrap(), old);
    }

    #[test]
    fn time_limit_filters_reads_and_compacts_both_active_and_rotated_logs() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LogConfig {
            retention_days: 1,
            ..LogConfig::default()
        };
        let previous = Log::open(Some(dir.path()), &cfg);
        previous.record(Event::EngineStarted);
        let first = previous.page(1, Level::Info).entries.remove(0);
        drop(previous);
        let mut expired = Entry::new(Event::ChannelIsolated);
        expired.timestamp_ms = cutoff(1) - 1000;
        let records = format!(
            "{}\n{}\n",
            serde_json::to_string(&expired).unwrap(),
            serde_json::to_string(&first).unwrap()
        );
        let files =
            ["events.jsonl", "events.jsonl.1"].map(|file| dir.path().join("state/logs").join(file));
        for file in &files {
            fs::write(file, &records).unwrap();
        }
        assert_eq!(
            read_history(dir.path(), &cfg, 10, Level::Debug)
                .unwrap()
                .len(),
            2
        );
        let current = Log::open(Some(dir.path()), &cfg);
        current.record(Event::EngineStarted);
        let entries = current.page(10, Level::Debug).entries;
        assert_eq!(entries.len(), 3);
        assert_ne!(entries[0].run.unwrap().id, first.run.unwrap().id);
        assert_eq!(entries[1].run.unwrap().id, first.run.unwrap().id);
        drop(current);
        for file in &files {
            let text = fs::read_to_string(file).unwrap();
            assert!(text.contains("engine_started"));
            assert!(!text.contains("channel_isolated"));
        }
        for days in [0, 366] {
            assert!(LogConfig {
                retention_days: days,
                ..cfg.clone()
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn private_journal_rotates_and_recovers_from_truncated_lines() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LogConfig {
            file_kib: 64,
            files: 2,
            ..LogConfig::default()
        };
        for _ in 0..5 {
            let log = Log::open(Some(dir.path()), &cfg);
            for _ in 0..320 {
                log.route(&RouterEvent {
                    timestamp: 123,
                    peer: "private-node".to_owned(),
                    old_link: Some("direct/192.0.2.44:4567".to_owned()),
                    new_link: None,
                    reason: SwitchReason::ProbeTimeout,
                    detection_ms: 400,
                    route_gap_ms: None,
                });
            }
            assert_eq!(log.page(HISTORY, Level::Warn).dropped, 0);
        }
        let logs = dir.path().join("state/logs");
        for name in ["events.jsonl", "events.jsonl.1"] {
            let path = logs.join(name);
            assert!(fs::metadata(&path).unwrap().len() <= 65536);
            let contents = fs::read_to_string(&path).unwrap();
            assert!(!contents.contains("private-node") && !contents.contains("192.0."));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                assert_eq!(
                    fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        assert!(!logs.join("events.jsonl.2").exists());
        std::io::Write::write_all(
            &mut fs::OpenOptions::new()
                .append(true)
                .open(logs.join("events.jsonl"))
                .unwrap(),
            b"{\"secret\":\"old\"}\n{\"truncated\"",
        )
        .unwrap();
        let log = Log::open(Some(dir.path()), &cfg);
        let previous = log.page(1, Level::Warn).entries.remove(0);
        assert_eq!(previous.previous_driver, Some(DriverKind::Direct));
        assert_ne!(previous.peer, Some(log.alias("private-node")));
        log.record(Event::EngineStarted);
        drop(log);
        assert!(matches!(
            read_history(dir.path(), &cfg, 1, Level::Info).unwrap()[0].event,
            Event::EngineStarted
        ));
    }

    #[test]
    fn opt_out_and_write_failures_leave_a_bounded_in_memory_log() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LogConfig {
            persist: false,
            ..LogConfig::default()
        };
        let log = Log::open(Some(dir.path()), &cfg);
        for _ in 0..1024 {
            log.record(Event::NetworkChanged);
        }
        assert_eq!(log.page(1024, Level::Info).entries.len(), HISTORY);
        assert!(log.page(100, Level::Error).entries.is_empty());
        assert!(log.set_debug(31).is_err());
        log.set_debug(1).unwrap();
        assert!(log.sampling());
        log.set_debug(0).unwrap();
        assert!(!log.sampling());
        assert!(!dir.path().join("state").exists());
        fs::write(dir.path().join("state"), b"occupied").unwrap();
        let log = Log::open(Some(dir.path()), &LogConfig::default());
        log.record(Event::EngineFailed);
        let page = log.page(10, Level::Error);
        assert!(page.write_error && !page.persistent);
        assert_eq!(page.entries.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn journal_refuses_symlinks_hardlinks_and_parallel_writers() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Log::open(Some(dir.path()), &LogConfig::default());
        let log = open();
        assert!(log.page(1, Level::Info).persistent);
        assert!(open().page(1, Level::Info).write_error);
        drop(log);
        let current = dir.path().join("state/logs/events.jsonl");
        let target = dir.path().join("private");
        fs::write(&target, b"untouched").unwrap();
        fs::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(&target, &current).unwrap();
        assert!(open().page(1, Level::Info).write_error);
        fs::remove_file(&current).unwrap();
        fs::hard_link(&target, &current).unwrap();
        assert!(open().page(1, Level::Info).write_error);
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
    }
}
