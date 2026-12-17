//! Channel residency and bilateral coordination, independent of process and network I/O.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use braid_proto::control::{ControlMessage, DriverId, WakeReason};
use serde::{Deserialize, Serialize};

use crate::config::{DriverKind, LazyConfig, LazyMode, ProbeStrategy};

const LEASE_TTL: Duration = Duration::from_secs(60);
const LEASE_RENEW: Duration = Duration::from_secs(25);
const LEASE_RETRY: Duration = Duration::from_secs(1);
const MIN_WAKE_WINDOW: Duration = Duration::from_secs(45);
const WAKE_RETRY: Duration = Duration::from_secs(1);
/// Upper bounds for peer-supplied wire durations. Without these a single peer
/// could lock every channel awake or pin a follower's selection for years.
const MAX_PROBE_WINDOW_SECS: u32 = 300;
const MAX_LEASE_TTL_SECS: u32 = 600;
/// Upper bound on control replies buffered between engine ticks.
const MAX_PENDING_MESSAGES: usize = 256;

type Drivers = BTreeSet<DriverKind>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverLifecycle {
    #[default]
    Disabled,
    Sleeping,
    Starting,
    Running,
    Stopping,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LazySnapshot {
    pub mode: LazyMode,
    pub probe_strategy: ProbeStrategy,
    pub probing: bool,
    pub panic_peers: Vec<String>,
    pub rendezvous: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DriverInput {
    pub up: bool,
    pub cost: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct PeerInput {
    pub name: String,
    pub active: bool,
    pub local_is_leader: bool,
    /// Whether at least one path, including Direct, is Up.
    pub reachable: bool,
    pub preference: Vec<DriverKind>,
    pub links: BTreeMap<DriverKind, DriverInput>,
}

impl PeerInput {
    fn up(&self, driver: DriverKind) -> bool {
        self.links.get(&driver).is_some_and(|link| link.up)
    }

    fn cost(&self, driver: DriverKind) -> Option<f64> {
        self.links.get(&driver).and_then(|link| link.cost)
    }
}

#[derive(Debug, Default)]
pub struct LazyPlan {
    /// Every required driver and all of its independent residency reasons.
    pub desired: BTreeMap<DriverKind, Vec<String>>,
    pub reset_metrics: Drivers,
    pub probe_active: Drivers,
    pub messages: Vec<(String, ControlMessage)>,
}

impl LazyPlan {
    fn hold(&mut self, drivers: &Drivers, reason: &str) {
        for &driver in drivers {
            self.desired.entry(driver).or_default().push(reason.into());
        }
    }
}

pub struct LazyController {
    config: LazyConfig,
    enabled: Drivers,
    pinned: Drivers,
    preference: Vec<DriverKind>,
    peers: BTreeMap<String, PeerState>,
    unreferenced: BTreeMap<DriverKind, Instant>,
    manual: Drivers,
    suppressed: Drivers,
    pending_manual: Drivers,
    pending_messages: Vec<(String, ControlMessage)>,
    pending_wakes: BTreeMap<(String, u64), PendingWake>,
    probe_requested: bool,
    last_probe: Instant,
    probe: Option<ProbeCycle>,
    nonce: u64,
    rendezvous: bool,
}

#[derive(Default)]
struct PeerState {
    selected: Drivers,
    target: usize,
    scores: BTreeMap<DriverKind, f64>,
    ever_reachable: bool,
    silence: Option<Instant>,
    panic: Option<Instant>,
    cooldown: Option<Instant>,
    deficient_since: Option<Instant>,
    replacement: Option<(DriverKind, Instant)>,
    tried: Drivers,
    remote_lease: Option<RemoteLease>,
    accept_new_epoch: bool,
    local_lease: Option<LocalLease>,
    unavailable: Drivers,
    wakes: BTreeMap<DriverKind, Instant>,
    /// A synchronized probe supersedes the preceding challenger from this peer.
    probe: Option<RemoteProbe>,
}

struct Hold {
    drivers: Drivers,
    since: Instant,
    duration: Duration,
}

impl Hold {
    fn valid(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < self.duration
    }
}

struct RemoteLease {
    epoch: u64,
    offered: Vec<DriverId>,
    hold: Hold,
}

struct PendingWake {
    hold: Hold,
    retry: Option<(Instant, ControlMessage)>,
}

struct RemoteProbe {
    nonce: u64,
    hold: Hold,
    round: Option<ProbeRound>,
}

struct LocalLease {
    epoch: u64,
    drivers: Drivers,
    sent: Instant,
    acknowledged: bool,
}

struct ProbeCycle {
    staggered: bool,
    pending: VecDeque<DriverKind>,
    round: Option<ProbeRound>,
}

struct ProbeRound {
    candidates: Drivers,
    measured: Drivers,
    incumbents: Drivers,
    started: Instant,
    measuring: Option<Instant>,
}

impl LazyController {
    pub fn new(
        config: LazyConfig,
        mut enabled: Drivers,
        preference: Vec<DriverKind>,
        now: Instant,
    ) -> Self {
        enabled.remove(&DriverKind::Direct);
        // Reuse always-on libraries before opening another fallback on cold start.
        // Per-peer preferences and measured costs still take precedence.
        let mut fallback = config.always_on.clone();
        fallback.extend(preference);
        let pinned = config
            .always_on
            .iter()
            .copied()
            .filter(|driver| enabled.contains(driver))
            .collect();
        Self {
            config,
            enabled,
            pinned,
            preference: fallback,
            peers: BTreeMap::new(),
            unreferenced: BTreeMap::new(),
            manual: Drivers::new(),
            suppressed: Drivers::new(),
            pending_manual: Drivers::new(),
            pending_messages: Vec::new(),
            pending_wakes: BTreeMap::new(),
            probe_requested: false,
            last_probe: now,
            probe: None,
            nonce: 0,
            rendezvous: false,
        }
    }

    pub fn snapshot(&self) -> LazySnapshot {
        LazySnapshot {
            mode: self.config.mode,
            probe_strategy: self.config.probe_strategy,
            probing: self.probe.is_some() || self.peers.values().any(|peer| peer.probe.is_some()),
            panic_peers: self
                .peers
                .iter()
                .filter(|(_, state)| state.panic.is_some())
                .map(|(name, _)| name.clone())
                .collect(),
            rendezvous: self.rendezvous,
        }
    }

    pub fn trigger_probe_all(&mut self) -> Result<()> {
        ensure!(self.config.mode != LazyMode::Off, "lazy channels are off");
        self.probe_requested |= self.probe.is_none();
        Ok(())
    }

    pub fn wake_driver(&mut self, driver: DriverKind) -> Result<()> {
        self.check_driver(driver)?;
        self.suppressed.remove(&driver);
        self.manual.insert(driver);
        self.pending_manual.insert(driver);
        Ok(())
    }

    pub fn sleep_driver(&mut self, driver: DriverKind) -> Result<()> {
        self.check_driver(driver)?;
        ensure!(
            !self.pinned.contains(&driver),
            "{driver} is pinned by always_on"
        );
        self.pending_manual.remove(&driver);
        self.manual.remove(&driver);
        self.suppressed.insert(driver);
        Ok(())
    }

    fn check_driver(&self, driver: DriverKind) -> Result<()> {
        ensure!(self.config.mode != LazyMode::Off, "lazy channels are off");
        ensure!(
            self.enabled.contains(&driver),
            "{driver} is not an enabled channel"
        );
        Ok(())
    }

    pub fn reset_remote_epoch(&mut self, peer: &str) {
        if let Some(state) = self.peers.get_mut(peer) {
            state.accept_new_epoch = true;
            if let Some(probe) = &mut state.probe {
                probe.nonce = 0;
            }
        }
    }

    /// Handle an authenticated message. A true result for Wake, ProbeSync or
    /// WakeAck allows the engine to acknowledge or adopt the requested path.
    pub fn receive(&mut self, peer: &PeerInput, message: &ControlMessage, now: Instant) -> bool {
        if self.config.mode != LazyMode::Symmetric {
            return false;
        }
        let state = self.peers.entry(peer.name.clone()).or_default();
        match message {
            ControlMessage::Wake { drivers, .. } => {
                let drivers = accepted(drivers, &self.enabled, &self.suppressed);
                if drivers.is_empty() {
                    return false;
                }
                state
                    .wakes
                    .extend(drivers.into_iter().map(|driver| (driver, now)));
            }
            ControlMessage::ProbeSync {
                nonce,
                drivers,
                window_secs,
            } => {
                let drivers = accepted(drivers, &self.enabled, &self.suppressed);
                if drivers.is_empty() || *window_secs == 0 {
                    return false;
                }
                let window_secs = (*window_secs).min(MAX_PROBE_WINDOW_SECS);
                if let Some(probe) = state.probe.as_ref().filter(|probe| probe.hold.valid(now)) {
                    if probe.nonce >= *nonce {
                        return probe.nonce == *nonce && probe.hold.drivers == drivers;
                    }
                }
                // If two leaders or manual requests overlap, the canonical
                // leader wins on this edge.
                if peer.local_is_leader && self.probe.is_some() {
                    return false;
                }
                state.probe = Some(RemoteProbe {
                    nonce: *nonce,
                    hold: Hold {
                        drivers,
                        since: now,
                        duration: Duration::from_secs(u64::from(window_secs)),
                    },
                    round: None,
                });
            }
            ControlMessage::WakeAck { nonce, driver, .. } => {
                let key = (peer.name.clone(), *nonce);
                let driver = DriverKind::from(*driver);
                let Some(wake) = self.pending_wakes.get_mut(&key) else {
                    return false;
                };
                let hold = &mut wake.hold;
                if !hold.valid(now) || !hold.drivers.remove(&driver) {
                    return false;
                }
                if hold.drivers.is_empty() {
                    self.pending_wakes.remove(&key);
                }
            }
            ControlMessage::Lease {
                epoch,
                drivers,
                ttl_secs,
            } => {
                if peer.local_is_leader || *ttl_secs == 0 {
                    return false;
                }
                let ttl_secs = (*ttl_secs).min(MAX_LEASE_TTL_SECS);
                let offered = drivers.clone();
                let mut drivers = accepted(drivers, &self.enabled, &self.suppressed);
                if let Some(lease) = state
                    .remote_lease
                    .as_ref()
                    .filter(|lease| !state.accept_new_epoch && lease.hold.valid(now))
                {
                    if *epoch < lease.epoch || (*epoch == lease.epoch && offered != lease.offered) {
                        return false;
                    }
                    if *epoch == lease.epoch {
                        drivers.clone_from(&lease.hold.drivers);
                    }
                }
                state.accept_new_epoch = false;
                let ack = ControlMessage::LeaseAck {
                    epoch: *epoch,
                    drivers: wire_drivers(&drivers),
                };
                state.remote_lease = Some(RemoteLease {
                    epoch: *epoch,
                    offered,
                    hold: Hold {
                        drivers,
                        since: now,
                        duration: Duration::from_secs(u64::from(ttl_secs)),
                    },
                });
                self.queue_pending(peer.name.clone(), ack);
            }
            ControlMessage::LeaseAck { epoch, drivers } => {
                let Some(lease) = state.local_lease.as_mut() else {
                    return false;
                };
                if !peer.local_is_leader || *epoch != lease.epoch {
                    return false;
                }
                let available: Drivers = drivers.iter().copied().map(Into::into).collect();
                state.unavailable = lease.drivers.difference(&available).copied().collect();
                lease.acknowledged = true;
            }
        }
        true
    }

    pub fn tick(
        &mut self,
        peers: &[PeerInput],
        running: &Drivers,
        now: Instant,
        unix_secs: u64,
    ) -> LazyPlan {
        let mut plan = LazyPlan::default();
        if self.config.mode == LazyMode::Off {
            plan.hold(&self.enabled, "resident");
            return plan;
        }

        self.nonce = self.nonce.max(unix_secs.saturating_mul(1 << 16));
        self.pending_wakes.retain(|_, wake| wake.hold.valid(now));
        self.rendezvous = self.config.mode == LazyMode::Symmetric
            && peers.iter().any(|peer| !peer.reachable)
            && in_rendezvous(&self.config, unix_secs);

        let eligible: Drivers = self.enabled.difference(&self.suppressed).copied().collect();
        let completed_probe = self.advance_probe(now, &mut plan);
        let mut replacements: BTreeMap<String, Drivers> = BTreeMap::new();
        let mut lease_changes = Vec::new();
        for peer in peers {
            let state = self.peers.entry(peer.name.clone()).or_default();
            let remote_result = if peer.local_is_leader {
                state.advance_remote_probe(now, self.config.warmup, &mut plan)
            } else {
                None
            };
            state.expire(now, wake_window(&self.config));
            let target = if peer.active {
                self.config.top_k
            } else {
                self.config.idle_peer_k
            };
            state.update_outage(peer, target, &self.config, now);
            let available: Drivers = eligible.difference(&state.unavailable).copied().collect();
            if let Some(lease) = &state.remote_lease {
                state.selected.clone_from(&lease.hold.drivers);
                state.replacement = None;
                state.tried.clear();
                state.target = target;
            } else {
                // A completed round is the only place a healthy running
                // incumbent can lose its slot to a faster challenger.
                if let Some(round) = remote_result.as_ref().or(completed_probe.as_ref()) {
                    state.elect(
                        peer,
                        round,
                        &available,
                        target,
                        self.config.running_bonus_ms,
                    );
                }
                let ranks = ranks(peer, &available, &state.scores, &self.preference);
                if let Some(driver) = state.select(peer, &ranks, running, target, &self.config, now)
                {
                    replacements
                        .entry(peer.name.clone())
                        .or_default()
                        .insert(driver);
                }
            }
            if self.config.mode == LazyMode::Symmetric && peer.local_is_leader && peer.reachable {
                for &driver in &state.selected {
                    if !peer.up(driver)
                        && state
                            .local_lease
                            .as_ref()
                            .is_none_or(|lease| !lease.drivers.contains(&driver))
                    {
                        replacements
                            .entry(peer.name.clone())
                            .or_default()
                            .insert(driver);
                    }
                }
                lease_changes.push(peer.name.clone());
            }
        }

        plan.messages.append(&mut self.pending_messages);
        if self.config.mode == LazyMode::Symmetric {
            for (peer, drivers) in replacements {
                self.send_wake(&peer, drivers, WakeReason::Proactive, now, &mut plan);
            }
            self.coordinate_manual(peers, now, &mut plan);
            for peer in lease_changes {
                self.lease(&peer, now, &mut plan);
            }
        }

        plan.hold(&self.pinned, "always_on");
        plan.hold(&self.manual, "manual");
        for peer in peers {
            let name = &peer.name;
            let state = &self.peers[name];
            if let Some(lease) = &state.remote_lease {
                plan.hold(&lease.hold.drivers, &format!("lease:{name}"));
                if let Some(recovery) = state.recovery_path(peer, &self.enabled) {
                    plan.hold(&[recovery].into(), &format!("recovery:{name}"));
                }
            } else {
                plan.hold(&state.selected, &format!("peer:{name}"));
            }
            if let Some((driver, _)) = state.replacement {
                plan.hold(&[driver].into(), &format!("replacement:{name}"));
            }
            if state.panic.is_some() {
                plan.hold(&self.enabled, &format!("panic:{name}"));
            }
            for &driver in state.wakes.keys() {
                plan.hold(&[driver].into(), &format!("wake:{name}"));
            }
        }
        if self.rendezvous {
            plan.hold(&self.enabled, "rendezvous");
        }

        self.remote_probes(peers, running, now, &mut plan);
        self.schedule_probe(peers, &eligible, running, now, &mut plan);
        if let Some(round) = self.probe.as_ref().and_then(|cycle| cycle.round.as_ref()) {
            plan.hold(&round.candidates, "probe");
            plan.probe_active.extend(&round.measured);
        }

        for &driver in &self.enabled {
            if plan.desired.contains_key(&driver) || !running.contains(&driver) {
                self.unreferenced.remove(&driver);
            } else if !self.suppressed.contains(&driver) {
                let since = self.unreferenced.entry(driver).or_insert(now);
                if now.saturating_duration_since(*since) < self.config.sleep_grace {
                    plan.hold(&[driver].into(), "sleep_grace");
                }
            }
        }
        self.retry_wakes(peers, now, &mut plan);
        plan
    }

    fn nonce(&mut self) -> u64 {
        self.nonce = self.nonce.saturating_add(1);
        self.nonce
    }

    /// Queue a control reply, coalescing repeated same-peer same-variant
    /// messages so a burst of frames cannot grow the buffer without bound.
    fn queue_pending(&mut self, peer: String, message: ControlMessage) {
        let kind = std::mem::discriminant(&message);
        if let Some((_, pending)) = self
            .pending_messages
            .iter_mut()
            .find(|(name, pending)| name == &peer && std::mem::discriminant(pending) == kind)
        {
            *pending = message;
            return;
        }
        if self.pending_messages.len() >= MAX_PENDING_MESSAGES {
            self.pending_messages.remove(0);
        }
        self.pending_messages.push((peer, message));
    }

    fn send_wake(
        &mut self,
        peer: &str,
        drivers: Drivers,
        reason: WakeReason,
        now: Instant,
        plan: &mut LazyPlan,
    ) {
        let nonce = self.nonce();
        let message = ControlMessage::Wake {
            nonce,
            drivers: wire_drivers(&drivers),
            reason,
        };
        self.send_wake_message(peer, nonce, drivers, message, now, plan);
    }

    fn send_wake_message(
        &mut self,
        peer: &str,
        nonce: u64,
        drivers: Drivers,
        message: ControlMessage,
        now: Instant,
        plan: &mut LazyPlan,
    ) {
        let (duration, retry) = match &message {
            ControlMessage::ProbeSync { window_secs, .. } => {
                (Duration::from_secs(u64::from(*window_secs)), None)
            }
            _ => (wake_window(&self.config), Some((now, message.clone()))),
        };
        self.pending_wakes.insert(
            (peer.into(), nonce),
            PendingWake {
                hold: Hold {
                    drivers,
                    since: now,
                    duration,
                },
                retry,
            },
        );
        plan.messages.push((peer.into(), message));
    }

    fn retry_wakes(&mut self, peers: &[PeerInput], now: Instant, plan: &mut LazyPlan) {
        self.pending_wakes.retain(|(name, _), wake| {
            wake.hold
                .drivers
                .retain(|driver| plan.desired.contains_key(driver));
            if let Some((sent, message)) = &mut wake.retry {
                if !wake.hold.drivers.is_empty()
                    && now.saturating_duration_since(*sent) >= WAKE_RETRY
                    && peers
                        .iter()
                        .any(|peer| peer.name == *name && peer.reachable)
                {
                    *sent = now;
                    plan.messages.push((name.clone(), message.clone()));
                }
            }
            !wake.hold.drivers.is_empty()
        });
    }

    fn coordinate_manual(&mut self, peers: &[PeerInput], now: Instant, plan: &mut LazyPlan) {
        if self.pending_manual.is_empty() || !peers.iter().any(|peer| peer.reachable) {
            return;
        }
        let manual = std::mem::take(&mut self.pending_manual);
        for peer in peers.iter().filter(|peer| peer.reachable) {
            self.send_wake(&peer.name, manual.clone(), WakeReason::Manual, now, plan);
        }
    }

    fn lease(&mut self, peer: &str, now: Instant, plan: &mut LazyPlan) {
        let state = &self.peers[peer];
        let changed = state
            .local_lease
            .as_ref()
            .is_none_or(|lease| lease.drivers != state.selected);
        if !changed
            && state.local_lease.as_ref().is_some_and(|lease| {
                let interval = if lease.acknowledged {
                    LEASE_RENEW
                } else {
                    LEASE_RETRY
                };
                now.saturating_duration_since(lease.sent) < interval
            })
        {
            return;
        }
        let epoch = if changed {
            self.nonce()
        } else {
            self.peers[peer]
                .local_lease
                .as_ref()
                .expect("existing lease")
                .epoch
        };
        let state = self.peers.get_mut(peer).expect("configured peer");
        let acknowledged = !changed
            && state
                .local_lease
                .as_ref()
                .is_some_and(|lease| lease.acknowledged);
        state.local_lease = Some(LocalLease {
            epoch,
            drivers: state.selected.clone(),
            sent: now,
            acknowledged,
        });
        plan.messages.push((
            peer.into(),
            ControlMessage::Lease {
                epoch,
                drivers: wire_drivers(&state.selected),
                ttl_secs: seconds(LEASE_TTL).min(MAX_LEASE_TTL_SECS),
            },
        ));
    }

    fn advance_probe(&mut self, now: Instant, plan: &mut LazyPlan) -> Option<ProbeRound> {
        let cycle = self.probe.as_mut()?;
        let round = cycle.round.as_mut()?;
        match round.measuring {
            Some(start) if now.saturating_duration_since(start) >= self.config.measure => {
                cycle.round.take()
            }
            None if now.saturating_duration_since(round.started) >= self.config.warmup => {
                round.measuring = Some(now);
                plan.reset_metrics.extend(&round.measured);
                None
            }
            _ => None,
        }
    }

    fn remote_probes(
        &mut self,
        peers: &[PeerInput],
        running: &Drivers,
        now: Instant,
        plan: &mut LazyPlan,
    ) {
        let incumbents: Drivers = plan.desired.keys().copied().collect();
        let mut occupied = running.clone();
        if let Some(round) = self.probe.as_ref().and_then(|cycle| cycle.round.as_ref()) {
            occupied.extend(&round.candidates);
        }
        for peer in peers {
            let state = self.peers.get_mut(&peer.name).expect("configured peer");
            let Some(probe) = state.probe.as_mut() else {
                continue;
            };
            let candidates = &probe.hold.drivers;
            if probe.round.is_none() {
                if self.config.probe_strategy != ProbeStrategy::Parallel
                    && !can_challenge(&incumbents, &occupied, candidates)
                {
                    continue;
                }
                let measured = if peer.local_is_leader {
                    state.selected.union(candidates).copied().collect()
                } else {
                    candidates.clone()
                };
                let measuring = self.config.warmup.is_zero().then_some(now);
                if peer.local_is_leader && measuring.is_some() {
                    plan.reset_metrics.extend(&measured);
                }
                probe.round = Some(ProbeRound {
                    candidates: candidates.clone(),
                    measured,
                    incumbents: running.clone(),
                    started: now,
                    measuring,
                });
            }
            if let Some(round) = &probe.round {
                occupied.extend(candidates);
                plan.hold(candidates, &format!("probe:{}", peer.name));
                plan.probe_active.extend(&round.measured);
            }
        }
    }

    fn schedule_probe(
        &mut self,
        peers: &[PeerInput],
        eligible: &Drivers,
        running: &Drivers,
        now: Instant,
        plan: &mut LazyPlan,
    ) {
        let manual = self.probe_requested;
        let symmetric = self.config.mode == LazyMode::Symmetric;
        let timed = self.config.probe_strategy != ProbeStrategy::Off
            && now.saturating_duration_since(self.last_probe) >= self.config.probe_interval
            && (!symmetric
                || peers.iter().any(|peer| {
                    peer.local_is_leader || self.peers[&peer.name].remote_lease.is_none()
                }));
        let coordinated = self.peers.values().any(|peer| peer.probe.is_some());
        if self.probe.is_none() && (manual || timed) && !coordinated {
            self.probe_requested = false;
            let staggered = self.config.probe_strategy != ProbeStrategy::Parallel;
            let pending = eligible
                .iter()
                .copied()
                .filter(|driver| !staggered || !plan.desired.contains_key(driver))
                .collect();
            self.probe = Some(ProbeCycle {
                staggered,
                pending,
                round: None,
            });
        }

        let Some(cycle) = self.probe.as_mut() else {
            return;
        };
        if cycle.round.is_some() || coordinated {
            return;
        }
        if cycle.pending.is_empty() {
            self.probe = None;
            self.last_probe = now;
            return;
        }

        let incumbents: Drivers = plan.desired.keys().copied().collect();
        let candidates: Drivers = if cycle.staggered {
            let driver = cycle.pending[0];
            if !can_challenge(&incumbents, running, &[driver].into()) {
                return;
            }
            cycle.pending.pop_front();
            [driver].into()
        } else {
            cycle.pending.drain(..).collect()
        };
        let measured = incumbents.union(&candidates).copied().collect();
        let measuring = self.config.warmup.is_zero().then_some(now);
        if measuring.is_some() {
            plan.reset_metrics.extend(&measured);
        }
        cycle.round = Some(ProbeRound {
            candidates: candidates.clone(),
            measured,
            incumbents: running.clone(),
            started: now,
            measuring,
        });
        if symmetric {
            let nonce = self.nonce();
            for peer in peers.iter().filter(|peer| peer.reachable) {
                self.send_wake_message(
                    &peer.name,
                    nonce,
                    candidates.clone(),
                    ControlMessage::ProbeSync {
                        nonce,
                        drivers: wire_drivers(&candidates),
                        window_secs: seconds(
                            self.config.warmup.saturating_add(self.config.measure),
                        )
                        .min(MAX_PROBE_WINDOW_SECS),
                    },
                    now,
                    plan,
                );
            }
        }
    }
}

impl PeerState {
    fn advance_remote_probe(
        &mut self,
        now: Instant,
        warmup: Duration,
        plan: &mut LazyPlan,
    ) -> Option<ProbeRound> {
        let probe = self.probe.as_mut()?;
        let round = probe.round.as_mut()?;
        if !probe.hold.valid(now) {
            return probe.round.take().filter(|round| round.measuring.is_some());
        }
        if round.measuring.is_none() && now.saturating_duration_since(round.started) >= warmup {
            round.measuring = Some(now);
            plan.reset_metrics.extend(&round.measured);
        }
        None
    }

    fn recovery_path(&self, peer: &PeerInput, enabled: &Drivers) -> Option<DriverKind> {
        let lease = self.remote_lease.as_ref()?;
        if self.target == 0
            || lease.hold.drivers.is_empty()
            || peer.up(DriverKind::Direct)
            || lease.hold.drivers.iter().any(|&driver| peer.up(driver))
        {
            return None;
        }
        enabled.iter().copied().find(|&driver| peer.up(driver))
    }

    fn expire(&mut self, now: Instant, wake_window: Duration) {
        self.wakes
            .retain(|_, start| now.saturating_duration_since(*start) < wake_window);
        if self
            .probe
            .as_ref()
            .is_some_and(|probe| !probe.hold.valid(now))
        {
            self.probe = None;
        }
        if self
            .remote_lease
            .as_ref()
            .is_some_and(|lease| !lease.hold.valid(now))
        {
            self.remote_lease = None;
        }
    }

    fn update_outage(
        &mut self,
        peer: &PeerInput,
        target: usize,
        config: &LazyConfig,
        now: Instant,
    ) {
        if peer.reachable {
            self.ever_reachable = true;
            self.panic = None;
            self.silence = None;
            self.cooldown = None;
            return;
        }
        if target == 0 {
            self.panic = None;
            self.silence = None;
            self.cooldown = None;
        }
        if config.mode != LazyMode::Symmetric || !self.ever_reachable || target == 0 {
            return;
        }
        let silence = *self.silence.get_or_insert(now);
        if let Some(started) = self.panic {
            if now.saturating_duration_since(started) >= config.panic_duration {
                self.panic = None;
                self.cooldown = Some(now);
            }
        } else if now.saturating_duration_since(silence) >= config.panic_after
            && self
                .cooldown
                .is_none_or(|cooled| now.saturating_duration_since(cooled) >= config.panic_cooldown)
        {
            self.panic = Some(now);
        }
    }

    fn select(
        &mut self,
        peer: &PeerInput,
        ranked: &[DriverKind],
        running: &Drivers,
        target: usize,
        config: &LazyConfig,
        now: Instant,
    ) -> Option<DriverKind> {
        if target > self.target {
            self.deficient_since = None;
        }
        self.target = target;
        let previously_selected = self.selected.clone();
        let online = ranked
            .iter()
            .copied()
            .filter(|driver| peer.up(*driver) && previously_selected.contains(driver))
            .chain(
                ranked
                    .iter()
                    .copied()
                    .filter(|driver| peer.up(*driver) && !previously_selected.contains(driver)),
            );
        let mut selected = Drivers::new();
        for driver in online
            .chain(
                ranked
                    .iter()
                    .copied()
                    .filter(|driver| previously_selected.contains(driver)),
            )
            .chain(
                ranked
                    .iter()
                    .copied()
                    .filter(|driver| running.contains(driver)),
            )
            .chain(ranked.iter().copied())
        {
            if selected.len() >= target {
                break;
            }
            selected.insert(driver);
        }
        self.selected = selected;

        if !peer.reachable || ranked.iter().filter(|&&driver| peer.up(driver)).count() >= target {
            self.deficient_since = None;
            self.replacement = None;
            self.tried.clear();
            return None;
        }

        let deficient_since = *self.deficient_since.get_or_insert(now);
        if let Some((driver, start)) = self.replacement {
            if peer.up(driver) || now.saturating_duration_since(start) >= wake_window(config) {
                self.replacement = None;
            } else {
                return None;
            }
        }
        if now.saturating_duration_since(deficient_since) < config.replace_after {
            return None;
        }
        // Symmetric mode can ask the peer to wake a driver already running here.
        let next = ranked.iter().copied().find(|driver| {
            !self.selected.contains(driver)
                && !self.tried.contains(driver)
                && !peer.up(*driver)
                && (config.mode == LazyMode::Symmetric || !running.contains(driver))
        });
        if let Some(driver) = next {
            self.tried.insert(driver);
            self.replacement = Some((driver, now));
        } else {
            self.tried.clear();
            self.deficient_since = Some(now);
        }
        next
    }

    fn elect(
        &mut self,
        peer: &PeerInput,
        round: &ProbeRound,
        available: &Drivers,
        target: usize,
        bonus: f64,
    ) {
        let mut scored: Vec<_> = round
            .measured
            .iter()
            .copied()
            .filter(|driver| available.contains(driver) && peer.up(*driver))
            .filter_map(|driver| {
                let cost = crate::scoring::usable_score(peer.cost(driver))?;
                self.scores.insert(driver, cost);
                let discount = if round.incumbents.contains(&driver) {
                    bonus
                } else {
                    0.0
                };
                Some((driver, cost - discount))
            })
            .collect();
        scored.sort_by(|(left_driver, left_cost), (right_driver, right_cost)| {
            left_cost.total_cmp(right_cost).then_with(|| {
                preference(*left_driver, &peer.preference, &[]).cmp(&preference(
                    *right_driver,
                    &peer.preference,
                    &[],
                ))
            })
        });
        if !scored.is_empty() {
            let mut selected: Drivers = self
                .selected
                .iter()
                .copied()
                .filter(|driver| {
                    available.contains(driver) && peer.up(*driver) && peer.cost(*driver).is_none()
                })
                .take(target)
                .collect();
            for driver in scored.into_iter().map(|(driver, _)| driver) {
                if selected.len() >= target {
                    break;
                }
                selected.insert(driver);
            }
            self.selected = selected;
        }
    }
}

fn can_challenge(incumbents: &Drivers, occupied: &Drivers, candidates: &Drivers) -> bool {
    let extras = occupied
        .union(candidates)
        .filter(|driver| !incumbents.contains(driver));
    extras.take(2).count() <= 1
}

fn ranks(
    peer: &PeerInput,
    available: &Drivers,
    scores: &BTreeMap<DriverKind, f64>,
    fallback: &[DriverKind],
) -> Vec<DriverKind> {
    let mut drivers: Vec<_> = available.iter().copied().collect();
    drivers.sort_by(|&left, &right| {
        let left_score = scores.get(&left).copied().unwrap_or(f64::INFINITY);
        let right_score = scores.get(&right).copied().unwrap_or(f64::INFINITY);
        left_score.total_cmp(&right_score).then_with(|| {
            preference(left, &peer.preference, fallback).cmp(&preference(
                right,
                &peer.preference,
                fallback,
            ))
        })
    });
    drivers
}

fn preference(
    driver: DriverKind,
    local: &[DriverKind],
    fallback: &[DriverKind],
) -> (usize, DriverKind) {
    let rank = local
        .iter()
        .position(|&kind| kind == driver)
        .or_else(|| {
            fallback
                .iter()
                .position(|&kind| kind == driver)
                .map(|index| local.len() + index)
        })
        .unwrap_or(usize::MAX);
    (rank, driver)
}

fn accepted(drivers: &[DriverId], enabled: &Drivers, suppressed: &Drivers) -> Drivers {
    drivers
        .iter()
        .copied()
        .map(DriverKind::from)
        .filter(|driver| enabled.contains(driver) && !suppressed.contains(driver))
        .collect()
}

fn wire_drivers(drivers: &Drivers) -> Vec<DriverId> {
    drivers.iter().copied().map(DriverId::from).collect()
}

fn in_rendezvous(config: &LazyConfig, unix_secs: u64) -> bool {
    let interval = config.rendezvous_interval.as_secs();
    interval != 0 && unix_secs % interval < config.rendezvous_window.as_secs()
}

pub(crate) fn wake_window(config: &LazyConfig) -> Duration {
    config
        .warmup
        .saturating_add(config.measure)
        .max(MIN_WAKE_WINDOW)
}

fn seconds(duration: Duration) -> u32 {
    duration.as_secs().clamp(1, u64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use DriverKind::{Direct, Easytier, Netbird, Tailscale, Vnt, Zerotier};

    const SIDECARS: [DriverKind; 5] = [Tailscale, Netbird, Easytier, Vnt, Zerotier];

    fn config(mode: LazyMode) -> LazyConfig {
        LazyConfig {
            mode,
            probe_strategy: ProbeStrategy::Off,
            warmup: sec(2),
            measure: sec(3),
            replace_after: sec(2),
            sleep_grace: sec(2),
            panic_after: sec(3),
            panic_duration: sec(5),
            panic_cooldown: sec(9),
            rendezvous_interval: Duration::ZERO,
            ..LazyConfig::default()
        }
    }

    fn sec(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn controller(config: LazyConfig, now: Instant) -> LazyController {
        LazyController::new(config, SIDECARS.into(), Vec::new(), now)
    }

    fn peer(name: &str, active: bool, leader: bool, links: &[DriverKind]) -> PeerInput {
        PeerInput {
            name: name.into(),
            active,
            local_is_leader: leader,
            reachable: !links.is_empty(),
            preference: links.to_vec(),
            links: links.iter().map(|&driver| (driver, up(20.0))).collect(),
        }
    }

    fn up(cost: f64) -> DriverInput {
        DriverInput {
            up: true,
            cost: Some(cost),
        }
    }

    fn desired(plan: &LazyPlan) -> Drivers {
        plan.desired.keys().copied().collect()
    }

    fn tick(
        policy: &mut LazyController,
        peer: &PeerInput,
        running: &Drivers,
        now: Instant,
    ) -> LazyPlan {
        policy.tick(std::slice::from_ref(peer), running, now, 101)
    }

    #[test]
    fn cold_start_reuses_resident_library_without_overriding_peer_choice() {
        let now = Instant::now();
        let mut cfg = config(LazyMode::Symmetric);
        cfg.always_on = vec![Easytier];
        cfg.top_k = 1;
        let mut policy = controller(cfg.clone(), now);
        let mut remote = peer("remote", true, true, &[]);
        let plan = tick(&mut policy, &remote, &Drivers::new(), now);
        assert_eq!(desired(&plan), [Easytier].into());

        remote.preference = vec![Netbird];
        let mut policy = controller(cfg, now);
        let plan = tick(&mut policy, &remote, &Drivers::new(), now);
        assert_eq!(desired(&plan), [Easytier, Netbird].into());
    }

    #[test]
    fn off_keeps_all_enabled_channels_resident_and_leaves_direct_out() {
        let now = Instant::now();
        let mut policy = LazyController::new(
            config(LazyMode::Off),
            [Direct, Tailscale, Netbird].into(),
            vec![],
            now,
        );
        let plan = tick(
            &mut policy,
            &peer("node", false, false, &[]),
            &Drivers::new(),
            now,
        );
        assert_eq!(desired(&plan), [Tailscale, Netbird].into());
        assert_eq!(plan.desired[&Tailscale], ["resident"]);
        assert!(plan.messages.is_empty());
        assert!(policy.trigger_probe_all().is_err());
        assert!(policy.sleep_driver(Tailscale).is_err());
    }

    #[test]
    fn multi_peer_residency_is_reference_counted_and_respects_grace() {
        let now = Instant::now();
        let mut config = config(LazyMode::Asymmetric);
        config.always_on = vec![Direct, Vnt];
        let mut policy = controller(config, now);
        let mut home = peer("home", true, false, &[Direct, Tailscale, Netbird]);
        let mut work = peer("work", true, false, &[Easytier, Netbird]);
        let first = policy.tick(&[home.clone(), work.clone()], &Drivers::new(), now, 101);
        let running = desired(&first);
        assert_eq!(running, [Tailscale, Netbird, Easytier, Vnt].into());
        assert_eq!(first.desired[&Netbird], ["peer:home", "peer:work"]);

        home.active = false;
        let one_ref = policy.tick(&[home.clone(), work.clone()], &running, now + sec(1), 102);
        assert_eq!(one_ref.desired[&Netbird], ["peer:work"]);
        work.active = false;
        let grace = policy.tick(&[home.clone(), work.clone()], &running, now + sec(2), 103);
        assert_eq!(grace.desired[&Netbird], ["sleep_grace"]);
        let retired = policy.tick(&[home, work], &running, now + sec(4), 105);
        assert_eq!(desired(&retired), [Tailscale, Easytier, Vnt].into());
        assert_eq!(retired.desired[&Vnt], ["always_on"]);
    }

    #[test]
    fn first_traffic_immediately_promotes_idle_peer_without_extra_challenger() {
        let now = Instant::now();
        let mut policy = controller(config(LazyMode::Asymmetric), now);
        let mut remote = peer("remote", false, false, &[Direct, Netbird]);
        remote.preference.push(Easytier);
        let idle = tick(&mut policy, &remote, &[Netbird].into(), now);
        assert_eq!(desired(&idle), [Netbird].into());
        remote.active = true;
        let promoted = tick(&mut policy, &remote, &[Netbird].into(), now + sec(1));
        assert_eq!(desired(&promoted), [Netbird, Easytier].into());
        assert!(promoted.messages.is_empty());
    }

    #[test]
    fn canonical_lease_overrides_local_ranking_and_expires_or_accepts_a_new_session() {
        let now = Instant::now();
        let mut leader = controller(config(LazyMode::Symmetric), now);
        let mut follower = controller(config(LazyMode::Symmetric), now);
        let low = peer("low", true, true, &[Netbird, Tailscale]);
        let high = peer("high", true, false, &[Netbird, Vnt]);
        let running = [Netbird, Tailscale].into();
        let leader_plan = tick(&mut leader, &low, &running, now);
        let lease = leader_plan
            .messages
            .iter()
            .map(|(_, message)| message)
            .find(|message| matches!(message, ControlMessage::Lease { .. }))
            .unwrap();
        assert!(!leader.receive(&low, lease, now));
        assert!(follower.receive(&high, lease, now));
        let agreed = tick(&mut follower, &high, &[Netbird].into(), now);
        assert_eq!(desired(&agreed), running);
        assert_eq!(agreed.desired[&Tailscale], ["lease:high"]);
        let (_, ack @ ControlMessage::LeaseAck { .. }) = &agreed.messages[0] else {
            panic!("expected lease acknowledgment");
        };
        assert!(leader.receive(&low, ack, now));
        assert!(tick(&mut leader, &low, &running, now + sec(24))
            .messages
            .is_empty());
        assert!(tick(&mut leader, &low, &running, now + sec(25))
            .messages
            .iter()
            .any(|(_, message)| message == lease));

        let restarted = ControlMessage::Lease {
            epoch: 1,
            drivers: vec![DriverId::Netbird, DriverId::Vnt, DriverId::Direct],
            ttl_secs: 2,
        };
        assert!(!follower.receive(&high, &restarted, now + sec(1)));
        follower.reset_remote_epoch("high");
        assert!(follower.receive(&high, &restarted, now + sec(1)));
        let fresh = tick(&mut follower, &high, &[Netbird].into(), now + sec(1));
        assert_eq!(desired(&fresh), [Netbird, Vnt].into());
        assert_eq!(fresh.desired[&Vnt], ["lease:high"]);
        let expired = tick(&mut follower, &high, &[Netbird].into(), now + sec(3));
        assert_eq!(expired.desired[&Vnt], ["peer:high"]);
    }

    #[test]
    fn proactive_wake_uses_surviving_link_and_validates_acknowledgments() {
        let now = Instant::now();
        let mut policy = controller(config(LazyMode::Symmetric), now);
        let mut remote = peer("remote", true, true, &[Tailscale, Netbird]);
        let running = [Tailscale, Netbird].into();
        tick(&mut policy, &remote, &running, now);
        remote.links.remove(&Tailscale);
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(1))),
            running
        );
        let replacement = tick(&mut policy, &remote, &running, now + sec(3));
        assert_eq!(replacement.desired[&Easytier], ["replacement:remote"]);
        let wake = replacement
            .messages
            .iter()
            .map(|(_, message)| message)
            .find(|message| {
                matches!(
                    message,
                    ControlMessage::Wake {
                        reason: WakeReason::Proactive,
                        ..
                    }
                )
            })
            .unwrap();
        let ControlMessage::Wake { nonce, drivers, .. } = wake else {
            unreachable!()
        };
        assert_eq!(drivers, &[DriverId::Easytier]);
        let expanded = [Tailscale, Netbird, Easytier].into();
        let retry = tick(&mut policy, &remote, &expanded, now + sec(4));
        assert!(retry.messages.iter().any(|(_, message)| message == wake));

        let ack = |nonce, driver| ControlMessage::WakeAck {
            nonce,
            driver,
            addrs: vec!["127.0.0.1:7733".parse().unwrap()],
        };
        assert!(!policy.receive(&remote, &ack(*nonce + 1, DriverId::Easytier), now + sec(4)));
        assert!(!policy.receive(&remote, &ack(*nonce, DriverId::Vnt), now + sec(4)));
        assert!(policy.receive(&remote, &ack(*nonce, DriverId::Easytier), now + sec(4)));
        assert!(!policy.receive(&remote, &ack(*nonce, DriverId::Easytier), now + sec(4)));

        remote.links.insert(Easytier, up(10.0));
        let recovered = tick(&mut policy, &remote, &expanded, now + sec(5));
        assert_eq!(recovered.desired[&Tailscale], ["sleep_grace"]);
        assert!(recovered.messages.iter().any(|(_, message)| {
            matches!(
                message,
                ControlMessage::Lease { drivers, .. } if drivers == &[DriverId::Netbird, DriverId::Easytier]
            )
        }));
    }

    #[test]
    fn proactive_wake_can_request_driver_running_for_another_peer() {
        let now = Instant::now();
        let running: Drivers = [Tailscale, Netbird, Easytier].into();
        let mut policy = LazyController::new(
            config(LazyMode::Symmetric),
            running.clone(),
            Vec::new(),
            now,
        );
        let mut peers = [
            peer("affected", true, true, &[Tailscale, Netbird]),
            peer("other", false, false, &[Easytier]),
        ];
        let initial = policy.tick(&peers, &running, now, 101);
        assert_eq!(initial.desired[&Easytier], ["peer:other"]);

        peers[0].links.remove(&Tailscale);
        let deficient = policy.tick(&peers, &running, now + sec(1), 102);
        assert_eq!(deficient.desired[&Easytier], ["peer:other"]);

        let replacement = policy.tick(&peers, &running, now + sec(3), 104);
        assert_eq!(
            replacement.desired[&Easytier],
            ["replacement:affected", "peer:other"]
        );
        assert!(replacement.messages.iter().any(|(name, message)| {
            name == "affected"
                && matches!(
                    message,
                    ControlMessage::Wake { drivers, reason: WakeReason::Proactive, .. }
                        if drivers == &[DriverId::Easytier]
                )
        }));
    }

    #[test]
    fn panic_requires_prior_reachability_and_retries_after_cooldown() {
        let now = Instant::now();
        let mut policy = controller(config(LazyMode::Symmetric), now);
        let mut remote = peer("remote", true, true, &[]);
        let running = [Tailscale, Netbird].into();
        assert_eq!(desired(&tick(&mut policy, &remote, &running, now)), running);
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(20))),
            running
        );
        remote.reachable = true;
        remote.links.insert(Tailscale, up(12.0));
        tick(&mut policy, &remote, &running, now + sec(21));

        remote.reachable = false;
        remote.links.clear();
        tick(&mut policy, &remote, &running, now + sec(22));
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(24))),
            running
        );
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(25))),
            SIDECARS.into()
        );
        assert_eq!(policy.snapshot().panic_peers, ["remote"]);
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(30))),
            running
        );
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(38))),
            running
        );
        assert_eq!(
            desired(&tick(&mut policy, &remote, &running, now + sec(39))),
            SIDECARS.into()
        );

        remote.reachable = true;
        remote.links.insert(Easytier, up(12.0));
        let recovered = tick(&mut policy, &remote, &running, now + sec(40));
        assert!(policy.snapshot().panic_peers.is_empty());
        assert_eq!(recovered.desired[&Easytier], ["peer:remote"]);
        assert!(!recovered.desired.contains_key(&Vnt));
    }

    #[test]
    fn utc_rendezvous_wakes_cold_isolated_peer_only_during_slot() {
        let now = Instant::now();
        let mut config = config(LazyMode::Symmetric);
        config.rendezvous_interval = sec(30);
        config.rendezvous_window = sec(5);
        let mut policy = controller(config, now);
        let mut peers = [peer("remote", false, false, &[])];
        let running = [Tailscale].into();
        assert_eq!(desired(&policy.tick(&peers, &running, now, 29)), running);
        assert_eq!(
            desired(&policy.tick(&peers, &running, now, 30)),
            SIDECARS.into()
        );
        assert!(policy.snapshot().rendezvous);
        assert_eq!(
            desired(&policy.tick(&peers, &running, now, 34)),
            SIDECARS.into()
        );
        assert_eq!(desired(&policy.tick(&peers, &running, now, 35)), running);
        assert!(!policy.snapshot().rendezvous);
        peers[0].reachable = true;
        assert_eq!(desired(&policy.tick(&peers, &running, now, 60)), running);
    }

    #[test]
    fn staggered_probe_discards_warmup_applies_bonus_and_waits_for_reap() {
        let now = Instant::now();
        let mut config = config(LazyMode::Asymmetric);
        config.probe_strategy = ProbeStrategy::Staggered;
        config.probe_interval = sec(10);
        let mut policy = controller(config, now);
        let mut remote = peer("remote", true, false, &[Tailscale, Netbird]);
        let resident = [Tailscale, Netbird].into();
        let expanded = [Tailscale, Netbird, Easytier].into();
        let initial = tick(&mut policy, &remote, &resident, now + sec(9));
        assert_eq!(desired(&initial), resident);

        let warmup = tick(&mut policy, &remote, &resident, now + sec(10));
        assert_eq!(desired(&warmup), expanded);
        assert_eq!(warmup.probe_active, expanded);
        assert!(warmup.reset_metrics.is_empty());
        remote.links.insert(Easytier, up(1.0));
        let steady = tick(&mut policy, &remote, &expanded, now + sec(12));
        assert_eq!(steady.reset_metrics, expanded);
        remote.links.insert(Tailscale, up(10.0));
        remote.links.insert(Netbird, up(30.0));
        remote.links.insert(Easytier, up(25.0));

        let loser = tick(&mut policy, &remote, &expanded, now + sec(15));
        assert_eq!(loser.desired[&Easytier], ["sleep_grace"]);
        assert!(!loser.desired.contains_key(&Vnt));
        let stopping = tick(&mut policy, &remote, &expanded, now + sec(17));
        assert_eq!(desired(&stopping), resident);
        remote.links.remove(&Easytier);
        let next = tick(&mut policy, &remote, &resident, now + sec(18));
        assert_eq!(desired(&next), [Tailscale, Netbird, Vnt].into());
    }

    #[test]
    fn timed_probe_falls_back_locally_until_a_remote_leader_leases_the_peer() {
        let now = Instant::now();
        let mut config = config(LazyMode::Symmetric);
        config.probe_strategy = ProbeStrategy::Staggered;
        config.probe_interval = sec(10);
        let remote = peer("remote", true, false, &[Tailscale, Netbird]);
        let resident = [Tailscale, Netbird].into();
        let mut leased = controller(config.clone(), now);
        assert!(leased.receive(
            &remote,
            &ControlMessage::Lease {
                epoch: 1,
                drivers: vec![DriverId::Tailscale, DriverId::Netbird],
                ttl_secs: 60,
            },
            now,
        ));
        let plan = tick(&mut leased, &remote, &resident, now + sec(10));
        assert_eq!(desired(&plan), resident);
        assert!(!leased.snapshot().probing);

        let mut unleased = controller(config, now);
        let plan = tick(&mut unleased, &remote, &resident, now + sec(10));
        assert_eq!(desired(&plan), [Tailscale, Netbird, Easytier].into());
        assert!(unleased.snapshot().probing);
    }

    #[test]
    fn parallel_probe_wakes_all_and_elects_distinct_winners() {
        let now = Instant::now();
        let mut config = config(LazyMode::Asymmetric);
        config.probe_strategy = ProbeStrategy::Parallel;
        config.warmup = Duration::ZERO;
        config.sleep_grace = Duration::ZERO;
        let mut policy = controller(config, now);
        let mut remote = peer("remote", true, false, &[Tailscale, Netbird]);
        let resident = [Tailscale, Netbird].into();
        tick(&mut policy, &remote, &resident, now);
        policy.trigger_probe_all().unwrap();
        let measured = tick(&mut policy, &remote, &resident, now);
        assert_eq!(desired(&measured), SIDECARS.into());
        assert_eq!(measured.reset_metrics, SIDECARS.into());
        remote.links.insert(Tailscale, up(10.0));
        remote.links.insert(Netbird, up(35.0));
        remote.links.insert(Easytier, up(8.0));
        remote.links.insert(Vnt, up(50.0));
        let final_plan = tick(&mut policy, &remote, &SIDECARS.into(), now + sec(3));
        assert_eq!(desired(&final_plan), [Tailscale, Easytier].into());
        assert!(!policy.snapshot().probing);
    }

    #[test]
    fn synchronized_stagger_waits_for_previous_challenger_to_stop() {
        let now = Instant::now();
        let mut config = config(LazyMode::Symmetric);
        config.probe_strategy = ProbeStrategy::Staggered;
        let mut policy = controller(config, now);
        let remote = peer("remote", true, false, &[Tailscale, Netbird]);
        let resident = [Tailscale, Netbird].into();
        let sync = |nonce, driver| ControlMessage::ProbeSync {
            nonce,
            drivers: vec![driver],
            window_secs: 5,
        };
        let initial = sync(1, DriverId::Easytier);
        assert!(policy.receive(&remote, &initial, now));
        assert_eq!(
            desired(&tick(&mut policy, &remote, &resident, now)),
            [Tailscale, Netbird, Easytier].into()
        );
        let expanded = [Tailscale, Netbird, Easytier].into();
        assert!(policy.receive(&remote, &sync(2, DriverId::Vnt), now + sec(5)));
        let waiting = tick(&mut policy, &remote, &expanded, now + sec(5));
        assert_eq!(waiting.desired[&Easytier], ["sleep_grace"]);
        assert!(!waiting.desired.contains_key(&Vnt));
        let starting = tick(&mut policy, &remote, &resident, now + sec(8));
        assert_eq!(desired(&starting), [Tailscale, Netbird, Vnt].into());
    }

    #[test]
    fn wire_durations_are_clamped_to_safe_maxima() {
        let now = Instant::now();
        let mut policy = controller(config(LazyMode::Symmetric), now);
        let remote = peer("remote", true, false, &[Tailscale]);
        assert!(policy.receive(
            &remote,
            &ControlMessage::ProbeSync {
                nonce: 1,
                drivers: vec![DriverId::Tailscale],
                window_secs: u32::MAX,
            },
            now,
        ));
        let probe = policy.peers["remote"].probe.as_ref().unwrap();
        assert_eq!(
            probe.hold.duration,
            Duration::from_secs(u64::from(MAX_PROBE_WINDOW_SECS))
        );
        assert!(probe
            .hold
            .valid(now + Duration::from_secs(u64::from(MAX_PROBE_WINDOW_SECS)) - sec(1)));
        assert!(!probe
            .hold
            .valid(now + Duration::from_secs(u64::from(MAX_PROBE_WINDOW_SECS))));

        assert!(policy.receive(
            &remote,
            &ControlMessage::Lease {
                epoch: 1,
                drivers: vec![DriverId::Tailscale],
                ttl_secs: u32::MAX,
            },
            now,
        ));
        let lease = policy.peers["remote"].remote_lease.as_ref().unwrap();
        assert_eq!(
            lease.hold.duration,
            Duration::from_secs(u64::from(MAX_LEASE_TTL_SECS))
        );
        assert!(lease
            .hold
            .valid(now + Duration::from_secs(u64::from(MAX_LEASE_TTL_SECS)) - sec(1)));
        assert!(!lease
            .hold
            .valid(now + Duration::from_secs(u64::from(MAX_LEASE_TTL_SECS))));
    }

    #[test]
    fn repeated_leases_coalesce_pending_acks_and_pending_messages_are_bounded() {
        let now = Instant::now();
        let mut policy = controller(config(LazyMode::Symmetric), now);
        let remote = peer("remote", true, false, &[Tailscale]);
        for epoch in 1..=1_000 {
            assert!(policy.receive(
                &remote,
                &ControlMessage::Lease {
                    epoch,
                    drivers: vec![DriverId::Tailscale],
                    ttl_secs: 60,
                },
                now,
            ));
        }
        assert_eq!(policy.pending_messages.len(), 1);
        let (name, message) = &policy.pending_messages[0];
        assert_eq!(name, "remote");
        assert!(matches!(
            message,
            ControlMessage::LeaseAck { epoch: 1_000, .. }
        ));

        for index in 0..(MAX_PENDING_MESSAGES + 20) {
            let other = peer(&format!("peer-{index}"), true, false, &[Tailscale]);
            assert!(policy.receive(
                &other,
                &ControlMessage::Lease {
                    epoch: 1,
                    drivers: vec![DriverId::Tailscale],
                    ttl_secs: 60,
                },
                now,
            ));
        }
        assert_eq!(policy.pending_messages.len(), MAX_PENDING_MESSAGES);
    }

    #[test]
    fn manual_pins_and_suppression_are_reversible_and_respect_operator_pins() {
        let now = Instant::now();
        let mut config = config(LazyMode::Asymmetric);
        config.always_on = vec![Vnt];
        let mut policy = controller(config, now);
        let remote = peer("remote", false, false, &[Tailscale, Netbird]);
        assert!(policy.sleep_driver(Vnt).is_err());
        assert!(policy.wake_driver(Direct).is_err());
        policy.wake_driver(Zerotier).unwrap();
        let pinned = tick(&mut policy, &remote, &[Tailscale, Vnt].into(), now);
        assert_eq!(pinned.desired[&Zerotier], ["manual"]);
        policy.sleep_driver(Tailscale).unwrap();
        policy.sleep_driver(Zerotier).unwrap();
        let sleeping = tick(&mut policy, &remote, &desired(&pinned), now);
        assert_eq!(desired(&sleeping), [Netbird, Vnt].into());
        policy.wake_driver(Zerotier).unwrap();
        let awake = tick(&mut policy, &remote, &desired(&sleeping), now);
        assert_eq!(desired(&awake), [Netbird, Vnt, Zerotier].into());
    }
}
