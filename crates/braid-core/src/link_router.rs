use braid_proto::packet::PacketClass;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ACTIVE_PROBE_INTERVAL: Duration = Duration::from_millis(400);
const IDLE_PROBE_INTERVAL: Duration = Duration::from_secs(20);
const ACTIVE_WINDOW: Duration = Duration::from_secs(5 * 60);
const MIN_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const INITIAL_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const HANDSHAKE_RETRY: Duration = Duration::from_secs(1);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const SAMPLE_COUNT: usize = 30;
const EVENT_CAPACITY: usize = 256;
const EWMA_WEIGHT: f64 = 0.2;
const BETTER_COST_ROUNDS: u8 = 3;
const EXPLANATION_PACKET_BYTES: usize = 96;
const MAX_BACKUP_LOSS_RATE: f64 = 0.2;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectKind {
    Lan,
    Private,
    P2p,
    Derp,
    TcpRelay,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeMode {
    ActiveProbe,
    IdleProbe,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LinkState {
    Idle,
    Handshaking,
    Up { mode: ProbeMode },
    Suspect,
    Down,
    Sleeping,
}

impl LinkState {
    pub fn is_up(self) -> bool {
        matches!(self, Self::Up { .. })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LinkStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_kind: Option<DirectKind>,
    pub id: String,
    #[serde(flatten)]
    pub state: LinkState,
    pub rtt_ms: Option<f64>,
    pub loss_rate: f64,
    pub jitter_ms: f64,
    pub cost: Option<f64>,
    pub relay: bool,
    pub tcp: bool,
    pub primary: bool,
    pub backup: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteReason {
    NoPath,
    NoBackup,
    MissingRtt,
    RttDiffTooHigh,
    BackupLossTooHigh,
    RateLimitReached,
    Duplicate,
}

/// Prediction for the next IPv4 packet, assuming it is already classified as SmallInteractive.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RouteExplanation {
    pub online_paths: usize,
    pub primary: Option<String>,
    /// Best other online path. Only used for this packet when `duplicate` is true.
    pub backup: Option<String>,
    pub packet_bytes: usize,
    pub duplicate: bool,
    /// First blocking condition in the planner (path availability, egress, RTT, then loss).
    pub reason: RouteReason,
    pub primary_rtt_ms: Option<f64>,
    pub backup_rtt_ms: Option<f64>,
    /// Backup minus primary, including negative differences.
    pub rtt_diff_ms: Option<f64>,
    pub max_rtt_diff_ms: f64,
    pub backup_loss_rate: Option<f64>,
    pub max_backup_loss_rate: f64,
    /// Last second of peer egress across all classes, including the proposed packet once.
    /// None if there is no primary or the total is at least `rate_limit_bytes_per_sec`.
    pub projected_egress_bytes: Option<usize>,
    pub rate_limit_bytes_per_sec: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchReason {
    LinkAvailable,
    BetterCost,
    ProbeTimeout,
    SidecarOffline,
    SidecarSleeping,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RouterEvent {
    /// Milliseconds since the Unix epoch.
    pub timestamp: u64,
    pub peer: String,
    pub old_link: Option<String>,
    pub new_link: Option<String>,
    pub reason: SwitchReason,
    pub detection_ms: u64,
    /// Elapsed time without a primary route. A first connection has no outage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_gap_ms: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LinkAction {
    Handshake {
        peer: String,
        link: String,
    },
    Probe {
        peer: String,
        link: String,
        sequence: u64,
    },
}

#[derive(Debug)]
pub struct LinkRouter {
    pub(crate) log: crate::diagnostics::Log,
    fast_direct: bool,
    peers: BTreeMap<String, PeerRoutes>,
    events: VecDeque<RouterEvent>,
    hysteresis: f64,
    dup_rate_limit: usize,
    dup_max_rtt_diff_ms: f64,
}

impl LinkRouter {
    pub fn new(hysteresis: f64, dup_rate_limit: usize, dup_max_rtt_diff: Duration) -> Self {
        Self {
            log: Default::default(),
            fast_direct: false,
            peers: BTreeMap::new(),
            events: VecDeque::with_capacity(EVENT_CAPACITY),
            hysteresis,
            dup_rate_limit,
            dup_max_rtt_diff_ms: milliseconds(dup_max_rtt_diff),
        }
    }

    pub(crate) fn fast_direct(mut self, enabled: bool) -> Self {
        self.fast_direct = enabled;
        self
    }

    pub(crate) fn remove_peer(&mut self, name: &str) {
        self.peers.remove(name);
    }

    pub(crate) fn add_peer(&mut self, peer: &str, now: Instant) {
        self.peers
            .entry(peer.to_owned())
            .or_insert_with(|| PeerRoutes::new(self.dup_rate_limit, now));
    }

    pub fn add_link(&mut self, peer: &str, link: &str, relay: bool, tcp: bool, now: Instant) {
        self.peers
            .entry(peer.to_owned())
            .or_insert_with(|| PeerRoutes::new(self.dup_rate_limit, now))
            .links
            .entry(link.to_owned())
            .or_insert_with(|| Link::new(relay, tcp, now))
            .fast = self.fast_direct && link.starts_with("direct/");
    }

    pub fn set_preference(&mut self, peer: &str, preference: Vec<String>) {
        self.peers
            .entry(peer.to_owned())
            .or_insert_with(|| PeerRoutes::new(self.dup_rate_limit, Instant::now()))
            .preference = preference;
    }

    pub fn set_link_path(&mut self, peer: &str, link: &str, relay: bool, tcp: bool, _now: Instant) {
        if let Some(link) = self.peers.get_mut(peer).and_then(|p| p.links.get_mut(link)) {
            link.relay = relay;
            link.tcp = tcp;
        }
    }

    pub fn set_link_hints(
        &mut self,
        peer: &str,
        link: &str,
        relay: bool,
        tcp: bool,
        _now: Instant,
    ) {
        if let Some(link) = self.peers.get_mut(peer).and_then(|p| p.links.get_mut(link)) {
            link.relay |= relay;
            link.tcp |= tcp;
        }
    }

    pub fn mark_established(&mut self, peer: &str, link: &str, now: Instant) {
        let Some(routes) = self.peers.get_mut(peer) else {
            return;
        };
        let mode = routes.probe_mode(now);
        let Some(link) = routes.links.get_mut(link) else {
            return;
        };
        if !link.offline
            && matches!(
                link.state,
                LinkState::Idle | LinkState::Handshaking | LinkState::Down
            )
        {
            link.pending.clear();
            link.become_up(link.probe_mode(mode), now);
        }
        let event = routes.ensure_primary(peer, SwitchReason::LinkAvailable, Duration::ZERO, now);
        self.record(event);
    }

    pub fn mark_offline(&mut self, peer: &str, link: &str, now: Instant) {
        let Some(routes) = self.peers.get_mut(peer) else {
            return;
        };
        let Some(link) = routes.links.get_mut(link) else {
            return;
        };
        if link.state == LinkState::Sleeping {
            return;
        }
        link.offline = true;
        if link.state != LinkState::Down {
            link.become_down(now);
        }
        let event = routes.ensure_primary(peer, SwitchReason::SidecarOffline, Duration::ZERO, now);
        self.record(event);
    }

    /// A verified peer has replaced a temporary endpoint. Transfer the
    /// primary first so routing can never hold the ID of a missing link.
    pub(crate) fn forget_link(&mut self, peer: &str, link: &str, now: Instant) {
        self.mark_offline(peer, link, now);
        if let Some(routes) = self.peers.get_mut(peer) {
            routes.links.remove(link);
            if routes.candidate.as_ref().is_some_and(|(id, _)| id == link) {
                routes.candidate = None;
            }
        }
    }

    pub fn mark_online(&mut self, peer: &str, link: &str, now: Instant) {
        if let Some(link) = self.peers.get_mut(peer).and_then(|p| p.links.get_mut(link)) {
            if link.offline && link.state != LinkState::Sleeping {
                // A fresh transport should probe immediately. Repeated online
                // reports must not reset the backoff of an unreachable peer.
                link.backoff = MIN_BACKOFF;
                link.retry_at = now;
                link.offline = false;
            }
        }
    }

    pub fn mark_sleeping(&mut self, peer: &str, link: &str, now: Instant) {
        let Some(routes) = self.peers.get_mut(peer) else {
            return;
        };
        let Some(link) = routes.links.get_mut(link) else {
            return;
        };
        link.state = LinkState::Sleeping;
        link.offline = true;
        link.active_probe = false;
        link.reset_measurements(now);
        let event = routes.ensure_primary(peer, SwitchReason::SidecarSleeping, Duration::ZERO, now);
        self.record(event);
    }

    /// Reset handshake backoff. The link can send when the channel reports online.
    pub fn mark_waking(&mut self, peer: &str, link: &str, now: Instant) {
        if let Some(link) = self.peers.get_mut(peer).and_then(|p| p.links.get_mut(link)) {
            if link.state == LinkState::Sleeping {
                link.state = LinkState::Idle;
                link.backoff = MIN_BACKOFF;
                link.retry_at = now;
            }
        }
    }

    pub fn note_traffic(&mut self, peer: &str, now: Instant) {
        if let Some(routes) = self.peers.get_mut(peer) {
            routes.last_data = Some(now);
            for link in routes.links.values_mut() {
                link.set_probe_mode(ProbeMode::ActiveProbe, now);
            }
        }
    }

    pub fn probe_ack(&mut self, peer: &str, link: &str, sequence: u64, now: Instant) {
        let Some(routes) = self.peers.get_mut(peer) else {
            return;
        };
        let mode = routes.probe_mode(now);
        let Some(link) = routes.links.get_mut(link) else {
            return;
        };
        if link.acknowledge(sequence, link.probe_mode(mode), now) {
            let event =
                routes.ensure_primary(peer, SwitchReason::LinkAvailable, Duration::ZERO, now);
            self.record(event);
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<LinkAction> {
        let mut actions = Vec::new();
        let mut events = Vec::new();
        for (peer, routes) in &mut self.peers {
            let mode = routes.probe_mode(now);
            let mut detection = None;
            for (id, link) in &mut routes.links {
                link.primary = routes.primary.as_ref() == Some(id);
                let detected = link.poll(peer, id, link.probe_mode(mode), now, &mut actions);
                if routes.primary.as_ref() == Some(id) {
                    detection = detected;
                }
            }
            if let Some(detection) = detection {
                events.extend(routes.ensure_primary(
                    peer,
                    SwitchReason::ProbeTimeout,
                    detection,
                    now,
                ));
            } else {
                events.extend(routes.ensure_primary(
                    peer,
                    SwitchReason::LinkAvailable,
                    Duration::ZERO,
                    now,
                ));
            }
            events.extend(routes.evaluate(peer, self.hysteresis, now));
        }
        for event in events {
            self.record(Some(event));
        }
        actions
    }

    /// Plan a single encrypted frame. The engine sends the same frame on both links.
    pub fn plan(
        &mut self,
        peer: &str,
        class: PacketClass,
        bytes: usize,
        now: Instant,
    ) -> Vec<String> {
        if bytes != 0 {
            self.note_traffic(peer, now);
        }
        let Some(routes) = self.peers.get_mut(peer) else {
            return Vec::new();
        };
        let Some(primary) = routes.primary.clone() else {
            return Vec::new();
        };
        routes.egress.record(bytes, now);
        match class {
            PacketClass::Bulk | PacketClass::Other => vec![primary],
            PacketClass::Icmp => routes.top_two(),
            PacketClass::TcpControl => {
                let top_two = routes.top_two();
                if top_two.len() == 2 && routes.control_bucket.take(bytes, now) {
                    top_two
                } else {
                    vec![primary]
                }
            }
            PacketClass::SmallInteractive => {
                let route = routes.interactive_route();
                let mut plan = vec![primary];
                let reason = route.reason(
                    routes.egress.total,
                    self.dup_rate_limit,
                    self.dup_max_rtt_diff_ms,
                );
                if let (RouteReason::Duplicate, Some((id, _))) = (reason, route.backup) {
                    plan.push(id.to_owned());
                }
                plan
            }
        }
    }

    /// Plan a frame when experimental multipath is enabled. Independent bulk
    /// flows are assigned deterministically to either the healthy primary or
    /// the healthy backup, always producing exactly one link for bulk packets.
    /// Other classes retain their existing reliability policy, restricted to
    /// healthy eligible links.
    pub fn plan_multipath(
        &mut self,
        peer: &str,
        class: PacketClass,
        bytes: usize,
        flow: u64,
        now: Instant,
    ) -> Vec<String> {
        if bytes != 0 {
            self.note_traffic(peer, now);
        }
        let Some(routes) = self.peers.get_mut(peer) else {
            return Vec::new();
        };
        let Some(primary) = routes.primary.clone() else {
            return Vec::new();
        };
        routes.egress.record(bytes, now);
        let backup = routes
            .best_healthy_up(Some(&primary))
            .map(|(id, _)| id.to_owned());
        let primary_healthy = routes
            .links
            .get(&primary)
            .is_some_and(Link::multipath_healthy);
        let (primary, backup) = if primary_healthy {
            (primary, backup)
        } else if let Some(backup) = backup {
            (backup, None)
        } else {
            // Best effort: never blackhole traffic when no link passes the
            // stricter multipath health check.
            (primary, None)
        };

        match class {
            PacketClass::Bulk | PacketClass::Other => {
                let Some(backup) = backup else {
                    return vec![primary];
                };
                let (Some(primary_link), Some(backup_link)) =
                    (routes.links.get(&primary), routes.links.get(&backup))
                else {
                    return vec![primary];
                };
                if !primary_link.multipath_healthy() || !backup_link.multipath_healthy() {
                    return vec![primary];
                }
                let (Some(primary_rtt), Some(backup_rtt)) =
                    (primary_link.metrics.rtt_ms, backup_link.metrics.rtt_ms)
                else {
                    return vec![primary];
                };
                // Splitting a flow preserves per-flow order, but a large RTT gap
                // can still push slow-path packets outside the shared replay window.
                if (backup_rtt - primary_rtt).abs() > self.dup_max_rtt_diff_ms.min(50.0) {
                    return vec![primary];
                }
                // Never spill direct UDP bulk traffic onto a relay/TCP fallback.
                if !primary_link.relay
                    && !primary_link.tcp
                    && (backup_link.relay || backup_link.tcp)
                {
                    return vec![primary];
                }
                // Mix the flow key so sequential or low-entropy IPv4 tuples
                // still spread across both healthy links deterministically.
                if splitmix64(flow) & 1 == 0 {
                    vec![primary]
                } else {
                    vec![backup]
                }
            }
            PacketClass::Icmp => {
                let mut plan = vec![primary];
                if let Some(backup) = backup {
                    plan.push(backup);
                }
                plan
            }
            PacketClass::TcpControl => {
                if let Some(backup) = backup.as_ref() {
                    if routes.control_bucket.take(bytes, now) {
                        return vec![primary, backup.clone()];
                    }
                }
                vec![primary]
            }
            PacketClass::SmallInteractive => {
                let route = routes.interactive_route();
                let mut plan = vec![primary];
                let reason = route.reason(
                    routes.egress.total,
                    self.dup_rate_limit,
                    self.dup_max_rtt_diff_ms,
                );
                if let (RouteReason::Duplicate, Some((id, _))) = (reason, route.backup) {
                    if backup.as_deref() == Some(id) {
                        plan.push(id.to_owned());
                    }
                }
                plan
            }
        }
    }

    /// Simulate the next 96-byte interactive packet without recording traffic or waking links.
    pub fn explain(&self, peer: &str, now: Instant) -> RouteExplanation {
        let routes = self.peers.get(peer);
        let route = routes
            .map(PeerRoutes::interactive_route)
            .unwrap_or_default();
        let projected = routes.map_or(0, |routes| {
            routes.egress.projected_total(EXPLANATION_PACKET_BYTES, now)
        });
        let reason = route.reason(projected, self.dup_rate_limit, self.dup_max_rtt_diff_ms);
        RouteExplanation {
            online_paths: self.up_link_count(peer),
            primary: route.primary.map(|(id, _)| id.to_owned()),
            backup: route.backup.map(|(id, _)| id.to_owned()),
            packet_bytes: EXPLANATION_PACKET_BYTES,
            duplicate: reason == RouteReason::Duplicate,
            reason,
            primary_rtt_ms: route.primary.and_then(|(_, link)| link.metrics.rtt_ms),
            backup_rtt_ms: route.backup.and_then(|(_, link)| link.metrics.rtt_ms),
            rtt_diff_ms: route.rtt_diff_ms(),
            max_rtt_diff_ms: self.dup_max_rtt_diff_ms,
            backup_loss_rate: route
                .backup
                .filter(|(_, link)| !link.metrics.samples.is_empty())
                .map(|(_, link)| link.metrics.loss()),
            max_backup_loss_rate: MAX_BACKUP_LOSS_RATE,
            projected_egress_bytes: (route.primary.is_some() && projected < self.dup_rate_limit)
                .then_some(projected),
            rate_limit_bytes_per_sec: self.dup_rate_limit,
        }
    }

    pub fn primary(&self, peer: &str) -> Option<&str> {
        self.peers.get(peer)?.primary.as_deref()
    }

    pub fn peer_is_active(&self, peer: &str, now: Instant) -> bool {
        self.peers
            .get(peer)
            .is_some_and(|routes| routes.probe_mode(now) == ProbeMode::ActiveProbe)
    }

    pub fn up_link_count(&self, peer: &str) -> usize {
        self.peers.get(peer).map_or(0, |routes| {
            routes
                .links
                .values()
                .filter(|link| link.state.is_up())
                .count()
        })
    }

    /// A comparable cost requires at least one successful probe in this measurement window.
    pub fn link_cost(&self, peer: &str, link: &str) -> Option<f64> {
        let link = self.peers.get(peer)?.links.get(link)?;
        (link.state.is_up() && link.metrics.rtt_ms.is_some()).then(|| link.cost())
    }

    /// Discard warmup samples and prevent late warmup responses from affecting the score.
    pub fn reset_metrics_for_probe(&mut self, peer: &str, link: &str, now: Instant) {
        if let Some(link) = self.peers.get_mut(peer).and_then(|p| p.links.get_mut(link)) {
            link.reset_measurements(now);
        }
    }

    /// Use active probe cadence during re-election without counting probes as user traffic.
    pub fn set_probe_active(&mut self, peer: &str, link: &str, active: bool, now: Instant) {
        let Some(routes) = self.peers.get_mut(peer) else {
            return;
        };
        let mode = routes.probe_mode(now);
        if let Some(link) = routes.links.get_mut(link) {
            link.active_probe = active;
            link.set_probe_mode(link.probe_mode(mode), now);
        }
    }

    pub fn links(&self, peer: &str) -> Vec<LinkStatus> {
        let Some(routes) = self.peers.get(peer) else {
            return Vec::new();
        };
        let backup = routes.best_up(routes.primary.as_deref()).map(|(id, _)| id);
        routes
            .links
            .iter()
            .map(|(id, link)| LinkStatus {
                id: id.clone(),
                direct_kind: None,
                state: link.state,
                rtt_ms: link.metrics.rtt_ms,
                loss_rate: link.metrics.loss(),
                jitter_ms: link.metrics.jitter_ms,
                cost: link.state.is_up().then(|| link.cost()),
                relay: link.relay,
                tcp: link.tcp,
                primary: routes.primary.as_ref() == Some(id),
                backup: backup == Some(id),
            })
            .collect()
    }

    /// The newest events appear first.
    pub fn events(&self, limit: usize) -> Vec<RouterEvent> {
        self.events.iter().rev().take(limit).cloned().collect()
    }

    fn record(&mut self, event: Option<RouterEvent>) {
        if let Some(event) = event {
            self.log.route(&event);
            tracing::info!(
                peer = %event.peer,
                old = ?event.old_link,
                new = ?event.new_link,
                reason = ?event.reason,
                detection_ms = event.detection_ms,
                "route switched"
            );
            if self.events.len() == EVENT_CAPACITY {
                self.events.pop_front();
            }
            self.events.push_back(event);
        }
    }
}

/// Borrow the elected primary and its best alternative without cloning path IDs on the data plane.
#[derive(Default)]
struct InteractiveRoute<'a> {
    primary: Option<(&'a str, &'a Link)>,
    backup: Option<(&'a str, &'a Link)>,
}

impl InteractiveRoute<'_> {
    fn rtt_diff_ms(&self) -> Option<f64> {
        Some(self.backup?.1.metrics.rtt_ms? - self.primary?.1.metrics.rtt_ms?)
    }

    fn reason(&self, egress: usize, rate_limit: usize, max_rtt_diff_ms: f64) -> RouteReason {
        if self.primary.is_none() {
            return RouteReason::NoPath;
        }
        let Some((_, backup)) = self.backup else {
            return RouteReason::NoBackup;
        };
        if egress >= rate_limit {
            return RouteReason::RateLimitReached;
        }
        match self.rtt_diff_ms() {
            None => RouteReason::MissingRtt,
            Some(diff) if diff < max_rtt_diff_ms => {
                if backup.metrics.loss() < MAX_BACKUP_LOSS_RATE {
                    RouteReason::Duplicate
                } else {
                    RouteReason::BackupLossTooHigh
                }
            }
            Some(_) => RouteReason::RttDiffTooHigh,
        }
    }
}

#[derive(Debug)]
struct PeerRoutes {
    links: BTreeMap<String, Link>,
    primary: Option<String>,
    lost_primary_at: Option<Instant>,
    preference: Vec<String>,
    candidate: Option<(String, u8)>,
    next_evaluation: Instant,
    last_data: Option<Instant>,
    egress: EgressRate,
    control_bucket: TokenBucket,
}

impl PeerRoutes {
    fn new(dup_rate: usize, now: Instant) -> Self {
        Self {
            links: BTreeMap::new(),
            primary: None,
            lost_primary_at: None,
            preference: Vec::new(),
            candidate: None,
            next_evaluation: now,
            last_data: None,
            egress: EgressRate::new(dup_rate),
            control_bucket: TokenBucket::new(dup_rate, now),
        }
    }

    fn probe_mode(&self, now: Instant) -> ProbeMode {
        if self
            .last_data
            .is_some_and(|sent| now.saturating_duration_since(sent) < ACTIVE_WINDOW)
        {
            ProbeMode::ActiveProbe
        } else {
            ProbeMode::IdleProbe
        }
    }

    fn rank(&self, id: &str) -> usize {
        // Several Direct endpoints may share the configured "direct" preference.
        let driver = id.split_once('/').map_or(id, |(driver, _)| driver);
        self.preference
            .iter()
            .position(|preferred| preferred == id || preferred == driver)
            .unwrap_or(usize::MAX)
    }

    fn best_up(&self, exclude: Option<&str>) -> Option<(&str, &Link)> {
        self.best_up_where(exclude, |_| true)
    }

    fn best_healthy_up(&self, exclude: Option<&str>) -> Option<(&str, &Link)> {
        self.best_up_where(exclude, Link::multipath_healthy)
    }

    fn best_up_where(
        &self,
        exclude: Option<&str>,
        eligible: impl Fn(&Link) -> bool,
    ) -> Option<(&str, &Link)> {
        self.links
            .iter()
            .filter(|(id, link)| {
                link.state.is_up() && exclude != Some(id.as_str()) && eligible(link)
            })
            .min_by(|(left_id, left), (right_id, right)| {
                left.cost()
                    .total_cmp(&right.cost())
                    .then_with(|| self.rank(left_id).cmp(&self.rank(right_id)))
                    .then_with(|| left_id.cmp(right_id))
            })
            .map(|(id, link)| (id.as_str(), link))
    }

    fn interactive_route(&self) -> InteractiveRoute<'_> {
        let Some(primary) = self.primary.as_deref() else {
            return InteractiveRoute::default();
        };
        InteractiveRoute {
            primary: Some((primary, &self.links[primary])),
            backup: self.best_up(Some(primary)),
        }
    }

    fn top_two(&self) -> Vec<String> {
        let Some((best, _)) = self.best_up(None) else {
            return Vec::new();
        };
        let mut links = vec![best.to_owned()];
        if let Some((backup, _)) = self.best_up(Some(best)) {
            links.push(backup.to_owned());
        }
        links
    }

    fn ensure_primary(
        &mut self,
        peer: &str,
        reason: SwitchReason,
        detection: Duration,
        now: Instant,
    ) -> Option<RouterEvent> {
        if self
            .primary
            .as_ref()
            .is_some_and(|id| self.links[id].state.is_up())
        {
            return None;
        }
        let next = self.best_up(None).map(|(id, _)| id.to_owned());
        self.switch(peer, next, reason, detection, now)
    }

    fn evaluate(&mut self, peer: &str, hysteresis: f64, now: Instant) -> Option<RouterEvent> {
        if now < self.next_evaluation {
            return None;
        }
        self.next_evaluation = now + ACTIVE_PROBE_INTERVAL;
        if let Some(primary) = self.primary.as_deref() {
            let primary_cost = self.links[primary].cost();
            if let Some((candidate, link)) = self.best_up(Some(primary)) {
                let candidate_cost = link.cost();
                if candidate_cost < primary_cost
                    && candidate_cost <= primary_cost * (1.0 - hysteresis)
                {
                    let rounds = self.candidate.as_ref().map_or(1, |(previous, rounds)| {
                        if previous == candidate {
                            rounds + 1
                        } else {
                            1
                        }
                    });
                    let candidate = candidate.to_owned();
                    // A measured backup can take over after a missed probe without waiting another three rounds.
                    let degraded = self.links[primary].failures > 0
                        && link.failures == 0
                        && link.metrics.rtt_ms.is_some()
                        && link.metrics.loss() < MAX_BACKUP_LOSS_RATE;
                    if degraded || rounds == BETTER_COST_ROUNDS {
                        return self.switch(
                            peer,
                            Some(candidate),
                            SwitchReason::BetterCost,
                            Duration::ZERO,
                            now,
                        );
                    }
                    self.candidate = Some((candidate, rounds));
                    return None;
                }
            }
        }
        self.candidate = None;
        None
    }

    fn switch(
        &mut self,
        peer: &str,
        next: Option<String>,
        reason: SwitchReason,
        detection: Duration,
        now: Instant,
    ) -> Option<RouterEvent> {
        if self.primary == next {
            return None;
        }
        self.candidate = None;
        let route_gap_ms = if next.is_none() {
            self.lost_primary_at = Some(now);
            None
        } else {
            self.lost_primary_at
                .take()
                .map(|lost| integer_ms(now.saturating_duration_since(lost)))
        };
        let old_link = std::mem::replace(&mut self.primary, next.clone());
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Some(RouterEvent {
            timestamp: integer_ms(timestamp),
            peer: peer.to_owned(),
            old_link,
            new_link: next,
            reason,
            detection_ms: integer_ms(detection),
            route_gap_ms,
        })
    }
}

#[derive(Debug)]
struct Link {
    fast: bool,
    primary: bool,
    state: LinkState,
    offline: bool,
    active_probe: bool,
    relay: bool,
    tcp: bool,
    metrics: ProbeMetrics,
    probe_sequence: u64,
    pending: VecDeque<(u64, Instant)>,
    next_probe: Instant,
    watchdog_anchor: Instant,
    first_missed_probe: Option<Instant>,
    successes: u8,
    failures: u8,
    handshake_deadline: Instant,
    next_handshake: Instant,
    retry_at: Instant,
    backoff: Duration,
}

impl Link {
    fn new(relay: bool, tcp: bool, now: Instant) -> Self {
        Self {
            fast: false,
            primary: false,
            state: LinkState::Idle,
            offline: false,
            active_probe: false,
            relay,
            tcp,
            metrics: ProbeMetrics::default(),
            probe_sequence: 0,
            pending: VecDeque::new(),
            next_probe: now,
            watchdog_anchor: now,
            first_missed_probe: None,
            successes: 0,
            failures: 0,
            handshake_deadline: now,
            next_handshake: now,
            retry_at: now,
            backoff: MIN_BACKOFF,
        }
    }

    fn become_up(&mut self, mode: ProbeMode, now: Instant) {
        self.state = LinkState::Up { mode };
        self.backoff = MIN_BACKOFF;
        self.watchdog_anchor = now;
        self.next_probe = now;
        self.reset_streaks();
    }

    fn become_down(&mut self, now: Instant) {
        self.state = LinkState::Down;
        self.retry_at = now + self.backoff;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        self.pending.clear();
        self.reset_streaks();
    }

    fn reset_streaks(&mut self) {
        self.successes = 0;
        self.failures = 0;
        self.first_missed_probe = None;
    }

    fn reset_measurements(&mut self, now: Instant) {
        self.metrics = ProbeMetrics::default();
        self.pending.clear();
        self.reset_streaks();
        self.watchdog_anchor = now;
        self.next_probe = now;
    }

    fn probe_mode(&self, peer_mode: ProbeMode) -> ProbeMode {
        if self.active_probe {
            ProbeMode::ActiveProbe
        } else {
            peer_mode
        }
    }

    fn set_probe_mode(&mut self, mode: ProbeMode, now: Instant) {
        if let LinkState::Up { mode: previous } = self.state {
            if previous != mode {
                self.state = LinkState::Up { mode };
                self.next_probe = match mode {
                    ProbeMode::ActiveProbe => now,
                    ProbeMode::IdleProbe => now + self.interval(mode),
                };
                self.watchdog_anchor = now;
            }
        }
    }

    fn interval(&self, mode: ProbeMode) -> Duration {
        if !self.fast {
            return probe_interval(mode);
        }
        match mode {
            ProbeMode::ActiveProbe => Duration::from_millis(300),
            ProbeMode::IdleProbe if self.primary => Duration::from_secs(3),
            ProbeMode::IdleProbe => Duration::from_secs(5),
        }
    }

    fn timeout(&self) -> Duration {
        // Until the first RTT sample, a relay can exceed the steady-state floor.
        self.metrics.rtt_ms.map_or(INITIAL_PROBE_TIMEOUT, |rtt_ms| {
            Duration::from_secs_f64(rtt_ms * 0.003).max(MIN_PROBE_TIMEOUT)
        })
    }

    fn acknowledge(&mut self, sequence: u64, mode: ProbeMode, now: Instant) -> bool {
        let Some(index) = self.pending.iter().position(|(seq, _)| *seq == sequence) else {
            return false;
        };
        let (_, sent) = self.pending.remove(index).expect("pending probe index");
        let elapsed = now.saturating_duration_since(sent);
        if elapsed > self.timeout() {
            self.miss(sent, now);
            return false;
        }
        self.metrics.record(Some(milliseconds(elapsed)));
        self.watchdog_anchor = now;
        self.first_missed_probe = None;
        self.failures = 0;
        self.successes = self.successes.saturating_add(1);
        let handshaking = self.state == LinkState::Handshaking;
        if handshaking || (self.state == LinkState::Suspect && self.successes >= 5) {
            if handshaking {
                // Earlier probes may have been skipped while session keys were unavailable.
                self.pending.clear();
            }
            self.become_up(mode, now);
            self.next_probe = now + self.interval(mode);
        }
        true
    }

    fn cost(&self) -> f64 {
        crate::scoring::score_link(
            self.metrics.rtt_ms,
            self.metrics.loss(),
            self.metrics.jitter_ms,
            self.relay,
            self.tcp,
        )
    }

    fn multipath_healthy(&self) -> bool {
        self.state.is_up()
            && !self.offline
            && self.failures == 0
            && self.metrics.loss() < MAX_BACKUP_LOSS_RATE
    }

    fn miss(&mut self, sent: Instant, now: Instant) {
        if self.state == LinkState::Handshaking {
            return;
        }
        self.metrics.record(None);
        self.first_missed_probe.get_or_insert(sent);
        self.failures = self.failures.saturating_add(1);
        self.successes = 0;
        if self.state == LinkState::Suspect && self.failures >= 5 {
            self.become_down(now);
        }
    }

    fn poll(
        &mut self,
        peer: &str,
        id: &str,
        mode: ProbeMode,
        now: Instant,
        actions: &mut Vec<LinkAction>,
    ) -> Option<Duration> {
        if self.offline {
            return None;
        }
        self.set_probe_mode(mode, now);
        let timeout = self.timeout();
        while self
            .pending
            .front()
            .is_some_and(|(_, sent)| now.saturating_duration_since(*sent) >= timeout)
        {
            if let Some((_, sent)) = self.pending.pop_front() {
                self.miss(sent, now);
            }
        }

        let mut detection = None;
        if let LinkState::Up { mode } = self.state {
            // During idle keep-alive, the deadline starts when a probe is sent.
            let anchor = match mode {
                ProbeMode::ActiveProbe => Some(self.watchdog_anchor),
                ProbeMode::IdleProbe => self
                    .first_missed_probe
                    .or_else(|| self.pending.front().map(|p| p.1)),
            };
            let elapsed = anchor.map(|start| now.saturating_duration_since(start));
            if self.failures >= 2 || elapsed.is_some_and(|elapsed| elapsed >= timeout) {
                self.state = LinkState::Suspect;
                self.successes = 0;
                self.next_probe = now;
                detection = Some(elapsed.unwrap_or_default());
            }
        }

        match self.state {
            LinkState::Idle => self.begin_handshake(peer, id, now, actions),
            LinkState::Down if now >= self.retry_at => {
                self.begin_handshake(peer, id, now, actions);
            }
            LinkState::Handshaking if now >= self.handshake_deadline => self.become_down(now),
            LinkState::Handshaking => {
                if now >= self.next_handshake {
                    self.send_handshake(peer, id, now, actions);
                }
                self.maybe_probe(peer, id, ACTIVE_PROBE_INTERVAL, now, actions);
            }
            LinkState::Up { mode } => {
                self.maybe_probe(peer, id, self.interval(mode), now, actions);
            }
            LinkState::Suspect => self.maybe_probe(peer, id, ACTIVE_PROBE_INTERVAL, now, actions),
            LinkState::Down | LinkState::Sleeping => {}
        }
        detection
    }

    fn begin_handshake(
        &mut self,
        peer: &str,
        id: &str,
        now: Instant,
        actions: &mut Vec<LinkAction>,
    ) {
        self.state = LinkState::Handshaking;
        self.handshake_deadline = now + HANDSHAKE_TIMEOUT;
        self.next_probe = now;
        self.send_handshake(peer, id, now, actions);
    }

    fn send_handshake(
        &mut self,
        peer: &str,
        id: &str,
        now: Instant,
        actions: &mut Vec<LinkAction>,
    ) {
        self.next_handshake = now + HANDSHAKE_RETRY;
        actions.push(LinkAction::Handshake {
            peer: peer.to_owned(),
            link: id.to_owned(),
        });
    }

    fn maybe_probe(
        &mut self,
        peer: &str,
        id: &str,
        interval: Duration,
        now: Instant,
        actions: &mut Vec<LinkAction>,
    ) {
        if now >= self.next_probe {
            let sequence = self.probe_sequence;
            self.probe_sequence = self.probe_sequence.wrapping_add(1);
            self.pending.push_back((sequence, now));
            self.next_probe = now + interval;
            actions.push(LinkAction::Probe {
                peer: peer.to_owned(),
                link: id.to_owned(),
                sequence,
            });
        }
    }
}

#[derive(Debug, Default)]
struct ProbeMetrics {
    samples: VecDeque<bool>,
    rtt_ms: Option<f64>,
    last_rtt_ms: Option<f64>,
    jitter_ms: f64,
}

impl ProbeMetrics {
    fn record(&mut self, rtt: Option<f64>) {
        if self.samples.len() == SAMPLE_COUNT {
            self.samples.pop_front();
        }
        self.samples.push_back(rtt.is_some());
        if let Some(rtt) = rtt {
            self.rtt_ms = Some(self.rtt_ms.map_or(rtt, |previous| ewma(previous, rtt)));
            if let Some(previous) = self.last_rtt_ms {
                self.jitter_ms = ewma(self.jitter_ms, (rtt - previous).abs());
            }
            self.last_rtt_ms = Some(rtt);
        }
    }

    fn loss(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let lost = self.samples.iter().filter(|&&success| !success).count();
        lost as f64 / self.samples.len() as f64
    }
}

#[derive(Debug)]
struct EgressRate {
    samples: VecDeque<(Instant, usize)>,
    total: usize,
    limit: usize,
}

impl EgressRate {
    fn new(limit: usize) -> Self {
        Self {
            samples: VecDeque::new(),
            total: 0,
            limit,
        }
    }

    fn expired(sent: Instant, now: Instant) -> bool {
        now.saturating_duration_since(sent) >= Duration::from_secs(1)
    }

    /// Mirror record's expiry without evicting samples. Only totals below the limit are exact.
    fn projected_total(&self, bytes: usize, now: Instant) -> usize {
        let mut total = self.total;
        for &(sent, size) in &self.samples {
            if !Self::expired(sent, now) {
                break;
            }
            total -= size;
        }
        total.saturating_add(bytes)
    }

    fn record(&mut self, bytes: usize, now: Instant) {
        while self
            .samples
            .front()
            .is_some_and(|(sent, _)| Self::expired(*sent, now))
        {
            if let Some((_, expired)) = self.samples.pop_front() {
                self.total -= expired;
            }
        }
        let recorded = bytes.min(self.limit);
        if recorded == 0 {
            return;
        }
        // Retain only the newest bytes needed to determine whether the limit was reached.
        let retain = self.limit - recorded;
        while self.total > retain {
            let Some((_, oldest)) = self.samples.front_mut() else {
                break;
            };
            let remove = (*oldest).min(self.total - retain);
            *oldest -= remove;
            self.total -= remove;
            if *oldest == 0 {
                self.samples.pop_front();
            }
        }
        self.samples.push_back((now, recorded));
        self.total += recorded;
    }
}

#[derive(Debug)]
struct TokenBucket {
    capacity: f64,
    tokens: f64,
    updated: Instant,
}

impl TokenBucket {
    fn new(capacity: usize, now: Instant) -> Self {
        Self {
            capacity: capacity as f64,
            tokens: capacity as f64,
            updated: now,
        }
    }

    fn take(&mut self, bytes: usize, now: Instant) -> bool {
        let seconds = now.saturating_duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + seconds * self.capacity).min(self.capacity);
        self.updated = now;
        if self.tokens < bytes as f64 {
            return false;
        }
        self.tokens -= bytes as f64;
        true
    }
}

fn ewma(previous: f64, sample: f64) -> f64 {
    previous + EWMA_WEIGHT * (sample - previous)
}

fn probe_interval(mode: ProbeMode) -> Duration {
    match mode {
        ProbeMode::ActiveProbe => ACTIVE_PROBE_INTERVAL,
        ProbeMode::IdleProbe => IDLE_PROBE_INTERVAL,
    }
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn integer_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: &str = "nas";
    const LINK: &str = "tailscale/127.0.0.1:7733";

    fn router(limit: usize) -> LinkRouter {
        LinkRouter::new(0.15, limit, Duration::from_millis(150))
    }

    fn accept_probe(router: &mut LinkRouter, action: LinkAction, sent: Instant, rtt_ms: u64) {
        let LinkAction::Probe {
            peer,
            link,
            sequence,
        } = action
        else {
            panic!("expected probe");
        };
        router.probe_ack(&peer, &link, sequence, sent + Duration::from_millis(rtt_ms));
    }

    fn measured_router(limit: usize, now: Instant, primary_ms: f64, backup_ms: f64) -> LinkRouter {
        let mut router = router(limit);
        for (id, ms) in [("primary", primary_ms), ("backup", backup_ms)] {
            router.add_link(PEER, id, false, false, now);
            router.mark_established(PEER, id, now);
            let routes = router.peers.get_mut(PEER).unwrap();
            routes.links.get_mut(id).unwrap().metrics.record(Some(ms));
        }
        router
    }

    #[test]
    fn explanation_distinguishes_missing_paths_and_missing_measurements() {
        let now = Instant::now();
        let mut router = router(4096);
        let empty = router.explain(PEER, now);
        assert_eq!(empty.reason, RouteReason::NoPath);
        assert_eq!(empty.online_paths, 0);
        assert_eq!(empty.primary, None);
        assert_eq!(empty.projected_egress_bytes, None);
        assert!(!router.peers.contains_key(PEER));

        router.add_link(PEER, LINK, false, false, now);
        assert_eq!(router.explain(PEER, now), empty);
        router.mark_established(PEER, LINK, now);
        let single = router.explain(PEER, now);
        assert_eq!(single.reason, RouteReason::NoBackup);
        assert_eq!(single.primary.as_deref(), Some(LINK));
        assert_eq!(single.backup, None);
        assert!(!single.duplicate);

        router.add_link(PEER, "backup", false, false, now);
        router.mark_established(PEER, "backup", now);
        let missing = router.explain(PEER, now);
        assert_eq!(missing.reason, RouteReason::MissingRtt);
        assert_eq!(missing.rtt_diff_ms, None);
        assert_eq!(missing.backup_loss_rate, None);
        assert_eq!(missing.backup.as_deref(), Some("backup"));
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 96, now),
            [LINK]
        );
        router.mark_sleeping(PEER, "backup", now);
        assert_eq!(router.explain(PEER, now).reason, RouteReason::NoBackup);
    }

    #[test]
    fn explanation_uses_elected_primary_signed_rtt_and_strict_limits() {
        let now = Instant::now();
        // A much faster backup has not yet won the primary election.
        let mut router = measured_router(4096, now, 220.0, 20.0);
        let before = router.links(PEER);
        let events = router.events(EVENT_CAPACITY);
        let route = router.explain(PEER, now);
        assert_eq!(route.online_paths, 2);
        assert_eq!(route.primary.as_deref(), Some("primary"));
        assert_eq!(route.backup.as_deref(), Some("backup"));
        assert_eq!(route.rtt_diff_ms, Some(-200.0));
        assert_eq!(route.packet_bytes, 96);
        assert_eq!(route.projected_egress_bytes, Some(96));
        assert_eq!(route.reason, RouteReason::Duplicate);
        assert!(route.duplicate);
        assert_eq!(router.explain(PEER, now), route);
        assert!(!router.peer_is_active(PEER, now));
        assert_eq!(router.links(PEER), before);
        assert_eq!(router.events(EVENT_CAPACITY), events);
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 96, now),
            ["primary", "backup"]
        );
        assert_eq!(router.explain(PEER, now).projected_egress_bytes, Some(192));

        let mut slow = measured_router(4096, now, 20.0, 170.0);
        let route = slow.explain(PEER, now);
        assert_eq!(route.rtt_diff_ms, Some(route.max_rtt_diff_ms));
        assert_eq!(route.reason, RouteReason::RttDiffTooHigh);
        assert_eq!(
            slow.plan(PEER, PacketClass::SmallInteractive, 96, now),
            ["primary"]
        );
        let json = serde_json::to_value(&route).unwrap();
        assert_eq!(json["reason"], "rtt_diff_too_high");
        assert_eq!(
            serde_json::from_value::<RouteExplanation>(json).unwrap(),
            route
        );

        let mut lossy = measured_router(4096, now, 20.0, 20.0);
        let routes = lossy.peers.get_mut(PEER).unwrap();
        let metrics = &mut routes.links.get_mut("backup").unwrap().metrics;
        for _ in 0..3 {
            metrics.record(Some(20.0));
        }
        metrics.record(None);
        let route = lossy.explain(PEER, now);
        assert_eq!(route.backup_loss_rate, Some(0.2));
        assert_eq!(route.reason, RouteReason::BackupLossTooHigh);
        assert_eq!(
            lossy.plan(PEER, PacketClass::SmallInteractive, 96, now),
            ["primary"]
        );
    }

    #[test]
    fn explanation_projects_all_peer_egress_without_expiring_or_charging_samples() {
        let start = Instant::now();
        let mut router = measured_router(128, start, 10.0, 20.0);
        router.plan(PEER, PacketClass::Bulk, 4096, start);
        let later = start + Duration::from_millis(500);
        router.plan(PEER, PacketClass::TcpControl, 31, later);
        let samples = router.peers[PEER].egress.samples.clone();
        let blocked = router.explain(PEER, start + Duration::from_millis(999));
        assert_eq!(blocked.reason, RouteReason::RateLimitReached);
        assert_eq!(blocked.projected_egress_bytes, None);
        assert!(!blocked.duplicate);

        let now = start + Duration::from_secs(1);
        let allowed = router.explain(PEER, now);
        assert_eq!(allowed.projected_egress_bytes, Some(127));
        assert!(allowed.duplicate);
        let routes = &router.peers[PEER];
        assert_eq!(routes.egress.samples, samples);
        assert_eq!(routes.egress.total, 128);
        assert_eq!(routes.last_data, Some(later));
        assert_eq!(routes.control_bucket.tokens, 97.0);
        assert_eq!(routes.control_bucket.updated, later);
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 96, now),
            ["primary", "backup"]
        );

        for limit in [0, 96, 128] {
            let mut router = measured_router(limit, now, 10.0, 20.0);
            if limit == 128 {
                router.plan(PEER, PacketClass::Bulk, 32, now);
            }
            let route = router.explain(PEER, now);
            assert_eq!(route.reason, RouteReason::RateLimitReached);
            assert_eq!(route.projected_egress_bytes, None);
            assert_eq!(
                router.plan(PEER, PacketClass::SmallInteractive, 96, now),
                ["primary"]
            );
        }
    }

    #[test]
    fn sleeping_link_is_unroutable_and_silent_until_explicitly_woken() {
        let mut router = router(4096);
        let now = Instant::now();
        router.add_link(PEER, LINK, false, false, now);
        router.mark_established(PEER, LINK, now);
        assert_eq!(router.primary(PEER), Some(LINK));
        assert_eq!(router.up_link_count(PEER), 1);

        router.mark_sleeping(PEER, LINK, now);
        assert_eq!(router.events(1)[0].reason, SwitchReason::SidecarSleeping);
        assert_eq!(router.primary(PEER), None);
        assert_eq!(router.up_link_count(PEER), 0);
        assert!(router.plan(PEER, PacketClass::Icmp, 0, now).is_empty());
        assert_eq!(
            serde_json::to_value(LinkState::Sleeping).unwrap(),
            serde_json::json!({"state": "sleeping"})
        );

        let later = now + Duration::from_secs(120);
        router.mark_online(PEER, LINK, later);
        router.mark_offline(PEER, LINK, later);
        router.mark_established(PEER, LINK, later);
        assert_eq!(router.links(PEER)[0].state, LinkState::Sleeping);
        assert!(router.tick(later).is_empty());

        router.mark_waking(PEER, LINK, later);
        assert_eq!(router.links(PEER)[0].state, LinkState::Idle);
        assert!(router.tick(later).is_empty());
        router.mark_online(PEER, LINK, later);
        assert!(matches!(
            router.tick(later).as_slice(),
            [LinkAction::Handshake { .. }]
        ));
    }

    #[test]
    fn probe_round_forces_cadence_and_starts_with_fresh_metrics() {
        let mut router = router(4096);
        let now = Instant::now();
        router.add_link(PEER, LINK, false, false, now);
        router.mark_established(PEER, LINK, now);
        let sample = router.tick(now).pop().unwrap();
        accept_probe(&mut router, sample, now, 100);
        assert_eq!(router.link_cost(PEER, LINK), Some(100.0));
        assert!(!router.peer_is_active(PEER, now));

        let warmup = now + Duration::from_secs(1);
        router.set_probe_active(PEER, LINK, true, warmup);
        let outstanding = router.tick(warmup).pop().unwrap();
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::ActiveProbe
            }
        );
        assert!(!router.peer_is_active(PEER, warmup));

        let measure = warmup + Duration::from_millis(10);
        router.reset_metrics_for_probe(PEER, LINK, measure);
        accept_probe(&mut router, outstanding, warmup, 15);
        assert_eq!(router.link_cost(PEER, LINK), None);
        let sample = router
            .tick(measure + Duration::from_millis(15))
            .pop()
            .unwrap();
        accept_probe(&mut router, sample, measure + Duration::from_millis(15), 20);
        assert_eq!(router.link_cost(PEER, LINK), Some(20.0));

        let done = measure + Duration::from_millis(100);
        router.set_probe_active(PEER, LINK, false, done);
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::IdleProbe
            }
        );
        router.note_traffic(PEER, done);
        assert!(router.peer_is_active(PEER, done + ACTIVE_WINDOW - Duration::from_secs(1)));
        assert!(!router.peer_is_active(PEER, done + ACTIVE_WINDOW));
    }

    #[test]
    fn learns_first_sample_on_a_high_latency_link() {
        let mut router = router(4096);
        let start = Instant::now();
        // The driver may have yet to identify the path as a relay.
        router.add_link(PEER, LINK, false, false, start);
        router.note_traffic(PEER, start);
        router.mark_established(PEER, LINK, start);
        let probe = router.tick(start).pop().unwrap();
        router.tick(start + Duration::from_millis(510));
        assert!(router.links(PEER)[0].state.is_up());

        accept_probe(&mut router, probe, start, 650);
        let link = &router.links(PEER)[0];
        assert!(link.state.is_up());
        assert_eq!(link.rtt_ms, Some(650.0));
        assert_eq!(link.loss_rate, 0.0);
    }

    #[test]
    fn active_direct_loss_promotes_a_responding_relay_within_one_second() {
        let mut r = router(4096).fast_direct(true);
        let t = Instant::now();
        let lan = "direct/192.168.2.1:7733";
        let relay = "direct/derp@relay.example.org";
        for id in [lan, relay] {
            r.add_link(PEER, id, id == relay, id == relay, t);
            r.mark_established(PEER, id, t);
        }
        r.note_traffic(PEER, t);
        for step in 0..=8 {
            let now = t + Duration::from_millis(step * 100);
            for action in r.tick(now) {
                if let LinkAction::Probe { ref link, .. } = action {
                    if step == 0 || link == relay {
                        accept_probe(&mut r, action, now, 5);
                    }
                }
            }
            if step == 0 {
                assert_eq!(r.primary(PEER), Some(lan));
            }
        }
        assert_eq!(r.primary(PEER), Some(relay));
    }

    #[test]
    fn direct_idle_watchdog_respects_power_saving() {
        for (fast, seconds) in [(true, 3), (false, 20)] {
            let start = Instant::now();
            let mut r = router(4096).fast_direct(fast);
            let id = "direct/192.168.1.2:7733";
            r.add_link(PEER, id, false, false, start);
            r.mark_established(PEER, id, start);
            let probe = r.tick(start).pop().unwrap();
            accept_probe(&mut r, probe, start, 5);
            let next = start + Duration::from_secs(seconds);
            assert!(r.tick(next - Duration::from_millis(50)).is_empty());
            assert_eq!(r.tick(next + Duration::from_millis(10)).len(), 1);
            r.tick(next + Duration::from_millis(530));
            assert_eq!(r.links(PEER)[0].state, LinkState::Suspect);
        }
    }

    #[test]
    fn wakes_from_idle_and_recovers_after_five_successful_probes() {
        let started = Instant::now();
        let mut router = router(128 * 1024);
        router.add_link(PEER, "direct", false, false, started);
        router.mark_established(PEER, "direct", started);
        let initial_probe = router.tick(started).pop().unwrap();
        accept_probe(&mut router, initial_probe, started, 10);
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::IdleProbe
            }
        );

        let wake = started + Duration::from_secs(19);
        assert!(router.tick(wake).is_empty());
        router.note_traffic(PEER, wake);
        let wake_probe = router.tick(wake).pop().unwrap();
        accept_probe(&mut router, wake_probe, wake, 10);
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::ActiveProbe
            }
        );

        assert_eq!(router.tick(wake + Duration::from_millis(400)).len(), 1);
        assert_eq!(router.tick(wake + Duration::from_millis(510)).len(), 1);
        assert_eq!(router.links(PEER)[0].state, LinkState::Suspect);

        for offset in [1010, 1410, 1810, 2210] {
            let sent = wake + Duration::from_millis(offset);
            let probe = router.tick(sent).pop().unwrap();
            accept_probe(&mut router, probe, sent, 10);
            assert_eq!(router.links(PEER)[0].state, LinkState::Suspect);
        }
        let sent = wake + Duration::from_millis(2610);
        let probe = router.tick(sent).pop().unwrap();
        accept_probe(&mut router, probe, sent, 10);
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::ActiveProbe
            }
        );

        let idle = wake + ACTIVE_WINDOW;
        assert!(router.tick(idle).is_empty());
        assert_eq!(
            router.links(PEER)[0].state,
            LinkState::Up {
                mode: ProbeMode::IdleProbe
            }
        );
        assert_eq!(router.tick(idle + IDLE_PROBE_INTERVAL).len(), 1);
    }

    #[test]
    fn all_six_channels_use_the_shared_score_for_metrics_and_path_penalties() {
        let now = Instant::now();
        let links = [
            ("direct", false, false, 80.0),
            ("tailscale", false, false, 80.0),
            ("netbird", true, false, 110.0),
            ("easytier", true, false, 110.0),
            ("vnt", false, true, 180.0),
            ("zerotier", true, true, 210.0),
        ];
        let mut measured = router(4096);
        for (id, relay, tcp, _) in links {
            measured.add_link(PEER, id, relay, tcp, now);
            measured.mark_established(PEER, id, now);
            let routes = measured.peers.get_mut(PEER).unwrap();
            let metrics = &mut routes.links.get_mut(id).unwrap().metrics;
            metrics.record(Some(40.0));
            metrics.record(None);
            // 80% loss-free window: one of five samples lost, RTT stays 40 ms.
            for _ in 0..3 {
                metrics.record(Some(40.0));
            }
        }
        for (id, relay, tcp, expected) in links {
            let loss = measured.peers[PEER].links[id].metrics.loss();
            let jitter = measured.peers[PEER].links[id].metrics.jitter_ms;
            let shared = crate::scoring::score_link(Some(40.0), loss, jitter, relay, tcp);
            assert_eq!(measured.link_cost(PEER, id), Some(shared));
            assert!(
                (shared - expected).abs() < 1e-9,
                "{id}: {shared} != {expected}"
            );
        }
        // Equal measured direct paths fall back to the configured preference.
        let mut preferred = router(4096);
        for id in ["direct", "tailscale", "netbird"] {
            preferred.add_link(PEER, id, false, false, now);
            preferred.mark_established(PEER, id, now);
            preferred
                .peers
                .get_mut(PEER)
                .unwrap()
                .links
                .get_mut(id)
                .unwrap()
                .metrics
                .record(Some(40.0));
        }
        preferred.set_preference(PEER, vec!["tailscale".into()]);
        assert_eq!(preferred.primary(PEER), Some("direct"));
        preferred.mark_sleeping(PEER, "direct", now);
        assert_eq!(preferred.primary(PEER), Some("tailscale"));
    }

    #[test]
    fn only_report_a_gap_when_primary_paths_are_actually_lost_then_restored() {
        let start = Instant::now();
        let mut router = router(4096);
        router.add_link(PEER, "direct", false, false, start);
        router.mark_established(PEER, "direct", start);
        assert_eq!(router.events(1)[0].route_gap_ms, None);
        router.mark_offline(PEER, "direct", start + Duration::from_millis(50));
        assert_eq!(router.events(1)[0].route_gap_ms, None);
        router.mark_online(PEER, "direct", start + Duration::from_millis(800));
        router.mark_established(PEER, "direct", start + Duration::from_millis(850));
        assert_eq!(router.events(1)[0].route_gap_ms, Some(800));
        router.add_link(PEER, "backup", false, false, start + Duration::from_secs(1));
        router.mark_established(PEER, "backup", start + Duration::from_secs(1));
        router.mark_offline(PEER, "direct", start + Duration::from_secs(2));
        assert_eq!(router.primary(PEER), Some("backup"));
        assert_eq!(router.events(1)[0].route_gap_ms, None);
    }

    #[test]
    fn hysteresis_requires_three_rounds_and_offline_switches_immediately() {
        let start = Instant::now();
        let mut router = router(128 * 1024);
        router.add_link(PEER, "primary", false, false, start);
        router.add_link(PEER, "backup", false, false, start);
        router.mark_established(PEER, "primary", start);
        router.mark_established(PEER, "backup", start);
        let mut probes = router.tick(start).into_iter();
        accept_probe(&mut router, probes.next().unwrap(), start, 10);
        accept_probe(&mut router, probes.next().unwrap(), start, 50);
        assert_eq!(router.primary(PEER), Some("primary"));

        for elapsed in [400, 800] {
            router.tick(start + Duration::from_millis(elapsed));
            assert_eq!(router.primary(PEER), Some("primary"));
        }
        let switched = start + Duration::from_millis(1200);
        router.tick(switched);
        assert_eq!(router.primary(PEER), Some("backup"));
        assert_eq!(router.events(1)[0].reason, SwitchReason::BetterCost);

        router.mark_offline(PEER, "backup", switched);
        assert_eq!(router.primary(PEER), Some("primary"));
        let event = &router.events(1)[0];
        assert_eq!(event.reason, SwitchReason::SidecarOffline);
        assert_eq!(event.old_link.as_deref(), Some("backup"));
        assert_eq!(event.new_link.as_deref(), Some("primary"));
        assert_eq!(event.detection_ms, 0);
    }

    #[test]
    fn backs_off_after_exhausting_handshake_attempts() {
        let start = Instant::now();
        let mut router = router(128 * 1024);
        router.add_link(PEER, "direct", false, false, start);
        for (idle, retry) in [(0, 0), (3, 4), (7, 9), (12, 16)] {
            let down = start + Duration::from_secs(idle);
            let retry = start + Duration::from_secs(retry);
            if idle > 0 {
                assert!(router.tick(down).is_empty());
                assert_eq!(router.links(PEER)[0].state, LinkState::Down);
                assert!(router.tick(retry - Duration::from_millis(1)).is_empty());
            }
            assert!(matches!(
                router.tick(retry).as_slice(),
                [LinkAction::Handshake { .. }]
            ));
            assert_eq!(router.links(PEER)[0].state, LinkState::Handshaking);
        }
    }

    #[test]
    fn unused_handshake_probe_cannot_turn_a_new_idle_link_suspect() {
        let start = Instant::now();
        let mut router = router(128 * 1024);
        router.add_link(PEER, "direct", false, false, start);
        assert!(matches!(
            router.tick(start).as_slice(),
            [LinkAction::Handshake { .. }]
        ));
        assert!(matches!(
            router.tick(start + Duration::from_millis(25)).as_slice(),
            [LinkAction::Probe { .. }]
        ));
        let sent = start + Duration::from_millis(425);
        let confirmed = router.tick(sent).pop().unwrap();
        accept_probe(&mut router, confirmed, sent, 5);
        assert!(router.tick(start + Duration::from_millis(525)).is_empty());
        let link = &router.links(PEER)[0];
        assert_eq!(
            link.state,
            LinkState::Up {
                mode: ProbeMode::IdleProbe
            }
        );
        assert_eq!(link.loss_rate, 0.0);
    }

    #[test]
    fn send_planner_respects_rolling_egress_and_tcp_duplication_budget() {
        let start = Instant::now();
        let mut router = router(100);
        router.add_link(PEER, "primary", false, false, start);
        router.add_link(PEER, "backup", false, false, start);
        router.mark_established(PEER, "primary", start);
        router.mark_established(PEER, "backup", start);
        let mut probes = router.tick(start).into_iter();
        accept_probe(&mut router, probes.next().unwrap(), start, 20);
        accept_probe(&mut router, probes.next().unwrap(), start, 20);

        let now = start + Duration::from_millis(20);
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 48, now),
            ["primary", "backup"]
        );
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 52, now),
            ["primary"]
        );
        assert_eq!(router.plan(PEER, PacketClass::Icmp, 48, now).len(), 2);
        assert_eq!(router.plan(PEER, PacketClass::Bulk, 70, now), ["primary"]);
        assert_eq!(router.plan(PEER, PacketClass::TcpControl, 60, now).len(), 2);
        assert_eq!(
            router.plan(PEER, PacketClass::TcpControl, 60, now),
            ["primary"]
        );

        let later = now + Duration::from_secs(1);
        assert_eq!(
            router.plan(PEER, PacketClass::SmallInteractive, 48, later),
            ["primary", "backup"]
        );
        assert_eq!(
            router.plan(PEER, PacketClass::TcpControl, 60, later).len(),
            2
        );
    }

    #[test]
    fn multipath_stress_distribution_ordering_and_failover() {
        let start = Instant::now();
        let mut router = measured_router(128 * 1024, start, 10.0, 25.0);
        let flow_count = 257_u64;
        let rounds = 48_u64;
        let mut assignment = BTreeMap::new();
        let mut expected_sequence = BTreeMap::new();

        for round in 0..rounds {
            let now = start + Duration::from_millis(round + 1);
            for flow in 0..flow_count {
                let plan = router.plan_multipath(
                    PEER,
                    PacketClass::Bulk,
                    1200,
                    flow.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                    now,
                );
                assert_eq!(plan.len(), 1, "bulk packets must never be duplicated");
                let link = plan.into_iter().next().unwrap();
                let next = expected_sequence.entry(flow).or_insert(0);
                assert_eq!(*next, round, "per-flow ordering changed");
                *next += 1;
                match assignment.get(&flow) {
                    Some(previous) => assert_eq!(previous, &link, "flow affinity changed"),
                    None => {
                        assignment.insert(flow, link);
                    }
                }
            }
            // The legacy planner stays unchanged with multipath opt-in off.
            assert_eq!(
                router.plan(PEER, PacketClass::Bulk, 1200, now),
                ["primary"]
            );
        }

        let primary_flows = assignment
            .values()
            .filter(|link| link.as_str() == "primary")
            .count();
        let backup_flows = assignment.len() - primary_flows;
        assert!(primary_flows > 0 && backup_flows > 0);
        assert!(primary_flows >= assignment.len() / 4);
        assert!(backup_flows >= assignment.len() / 4);

        let backup_down = start + Duration::from_millis(100);
        router.mark_offline(PEER, "backup", backup_down);
        for (flow, _) in &assignment {
            let plan = router.plan_multipath(
                PEER,
                PacketClass::Bulk,
                1200,
                flow.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                backup_down,
            );
            assert_eq!(plan, ["primary"]);
        }

        let backup_up = backup_down + Duration::from_millis(10);
        router.mark_online(PEER, "backup", backup_up);
        router.mark_established(PEER, "backup", backup_up);
        let primary_down = backup_up + Duration::from_millis(10);
        router.mark_offline(PEER, "primary", primary_down);
        for (flow, _) in &assignment {
            let plan = router.plan_multipath(
                PEER,
                PacketClass::Bulk,
                1200,
                flow.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                primary_down,
            );
            assert_eq!(plan, ["backup"]);
        }
    }

    #[test]
    fn multipath_falls_back_to_primary_when_no_link_is_healthy() {
        let start = Instant::now();
        let mut router = measured_router(128 * 1024, start, 10.0, 25.0);
        let routes = router.peers.get_mut(PEER).unwrap();
        for id in ["primary", "backup"] {
            routes.links.get_mut(id).unwrap().failures = 1;
        }
        for flow in 0..16 {
            assert_eq!(
                router.plan_multipath(PEER, PacketClass::Bulk, 1200, flow, start),
                ["primary"]
            );
        }
    }

    #[test]
    fn multipath_skips_unhealthy_best_links_for_a_third_healthy_link() {
        let start = Instant::now();
        let mut router = router(128 * 1024);
        for (id, ms) in [("primary", 10.0), ("secondary", 20.0), ("third", 40.0)] {
            router.add_link(PEER, id, false, false, start);
            router.mark_established(PEER, id, start);
            let routes = router.peers.get_mut(PEER).unwrap();
            let link = routes.links.get_mut(id).unwrap();
            link.metrics.record(Some(ms));
            if id != "third" {
                link.failures = 1;
            }
        }
        assert_eq!(router.primary(PEER), Some("primary"));
        for flow in 0..16 {
            assert_eq!(
                router.plan_multipath(PEER, PacketClass::Bulk, 1200, flow, start),
                ["third"]
            );
        }
    }

    #[test]
    fn multipath_bulk_does_not_split_across_large_rtt_gap() {
        let start = Instant::now();
        let mut router = measured_router(128 * 1024, start, 10.0, 100.0);
        for flow in 0..64 {
            assert_eq!(
                router.plan_multipath(PEER, PacketClass::Bulk, 1200, flow, start),
                ["primary"]
            );
        }
    }

    #[test]
    fn multipath_bulk_does_not_split_direct_udp_onto_relay_or_tcp() {
        let start = Instant::now();
        for (relay, tcp) in [(true, false), (false, true), (true, true)] {
            let mut router = router(128 * 1024);
            for (id, rtt_ms, is_backup) in
                [("primary", 10.0, false), ("backup", 15.0, true)]
            {
                router.add_link(PEER, id, is_backup && relay, is_backup && tcp, start);
                router.mark_established(PEER, id, start);
                let routes = router.peers.get_mut(PEER).unwrap();
                routes.links.get_mut(id).unwrap().metrics.record(Some(rtt_ms));
            }
            for flow in 0..64 {
                assert_eq!(
                    router.plan_multipath(PEER, PacketClass::Bulk, 1200, flow, start),
                    ["primary"],
                    "relay={relay} tcp={tcp} flow={flow}"
                );
            }
        }
    }
}

#[cfg(test)]
mod r28_baseline {
    use super::*;
    use braid_proto::replay::{ReplayWindow, WINDOW_BITS};

    #[test]
    #[ignore = "run explicitly for deterministic R28 pressure baselines"]
    fn pressure() {
        for mbps in [10_u64, 50, 100, 500, 1000] {
            for gap_ms in [10, 40, 100, 200] {
                let ahead = mbps * 1000 * gap_ms / (1200 * 8);
                let mut replay = ReplayWindow::new();
                let mut rejected = 0;
                for round in 0..100 {
                    let delayed = round * (ahead + 1);
                    for seq in delayed + 1..=delayed + ahead {
                        assert!(replay.check_and_accept(seq));
                    }
                    rejected += usize::from(!replay.check_and_accept(delayed));
                    assert!(!replay.check_and_accept(delayed));
                }
                println!("Mbps={mbps} gap_ms={gap_ms} ahead={ahead} late_rejected={rejected}/100");
                assert_eq!(rejected, if ahead >= WINDOW_BITS as u64 { 100 } else { 0 });
            }
        }
        for bulk in [0, 1200, 12_000] {
            let start = Instant::now();
            let mut router = LinkRouter::new(0.15, 128 * 1024, Duration::from_millis(150));
            for (id, ms) in [("a", 10.), ("b", 20.)] {
                router.add_link("p", id, false, false, start);
                router.mark_established("p", id, start);
                router
                    .peers
                    .get_mut("p")
                    .unwrap()
                    .links
                    .get_mut(id)
                    .unwrap()
                    .metrics
                    .record(Some(ms));
            }
            let mut dup = 0;
            for i in 0..10_000 {
                let now = start + Duration::from_millis(i);
                for _ in 0..bulk / 1200 {
                    router.plan("p", PacketClass::Bulk, 1200, now);
                }
                if i % 10 == 0 {
                    dup += usize::from(
                        router
                            .plan("p", PacketClass::SmallInteractive, 96, now)
                            .len()
                            == 2,
                    );
                }
            }
            println!("bulk_bytes_per_ms={bulk} duplicated={dup}/1000");
            assert!(if bulk == 0 { dup == 1000 } else { dup < 20 });
        }
    }
}
