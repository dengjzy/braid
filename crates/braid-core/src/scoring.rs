//! Shared quality scoring for every Braid channel.
//!
//! Direct, Tailscale, NetBird, EasyTier, VNT and ZeroTier can each report
//! different path metadata, but routing compares every available path with the
//! same score. Lower is always better.

use braid_proto::channel::{FLAG_RELAY_PATH, FLAG_TCP_FALLBACK};
use braid_proto::rpc::PathKind;

use crate::config::DriverKind;
use crate::link_router::DirectKind;

/// RTT assumed only while a link has no successful probe sample yet.
pub const DEFAULT_RTT_MS: f64 = 500.0;
/// Multiplier applied to the measured loss ratio.
pub const LOSS_WEIGHT: f64 = 5.0;
/// Fixed penalty for a path that traverses a relay.
pub const RELAY_PENALTY_MS: f64 = 30.0;
/// Fixed penalty for a path that uses TCP.
pub const TCP_PENALTY_MS: f64 = 100.0;

/// Measured metrics shared by every channel path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualityMetrics {
    pub rtt_ms: Option<f64>,
    pub loss_rate: f64,
    pub jitter_ms: f64,
}

impl QualityMetrics {
    pub const fn new(rtt_ms: Option<f64>, loss_rate: f64, jitter_ms: f64) -> Self {
        Self {
            rtt_ms,
            loss_rate,
            jitter_ms,
        }
    }

    pub fn score(self, class: PathClass) -> f64 {
        let rtt_ms = self.rtt_ms.unwrap_or(DEFAULT_RTT_MS);
        rtt_ms * (1.0 + LOSS_WEIGHT * self.loss_rate)
            + class.relay_penalty()
            + class.tcp_penalty()
            + self.jitter_ms
    }
}

/// Transport-independent path classification used by the scoring policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PathClass {
    pub relay: bool,
    pub tcp: bool,
}

impl PathClass {
    pub const DIRECT: Self = Self {
        relay: false,
        tcp: false,
    };
    pub const RELAY: Self = Self {
        relay: true,
        tcp: false,
    };
    pub const TCP: Self = Self {
        relay: false,
        tcp: true,
    };
    pub const TCP_RELAY: Self = Self {
        relay: true,
        tcp: true,
    };

    pub const fn new(relay: bool, tcp: bool) -> Self {
        Self { relay, tcp }
    }

    /// Map a Direct path kind to the same relay/TCP penalties used by the
    /// optional channels. DERP and the TCP bridge both traverse TCP through a
    /// relay, matching the explicit flags set when those paths are attached.
    pub const fn from_direct_kind(kind: DirectKind) -> Self {
        match kind {
            DirectKind::Lan | DirectKind::Private | DirectKind::P2p => Self::DIRECT,
            DirectKind::Derp | DirectKind::TcpRelay => Self::TCP_RELAY,
        }
    }

    pub const fn from_flags(flags: u8) -> Self {
        Self::new(flags & FLAG_RELAY_PATH != 0, flags & FLAG_TCP_FALLBACK != 0)
    }

    pub const fn relay_penalty(self) -> f64 {
        if self.relay {
            RELAY_PENALTY_MS
        } else {
            0.0
        }
    }

    pub const fn tcp_penalty(self) -> f64 {
        if self.tcp {
            TCP_PENALTY_MS
        } else {
            0.0
        }
    }
}

/// Normalize channel path metadata into the shared policy classification.
///
/// Direct uses its address-derived path kind. All other channels use their
/// control-plane path kind plus positive receive hints, so a missing hint never
/// removes a known relay classification.
pub fn classify_path(
    driver: DriverKind,
    path: PathKind,
    flags: u8,
    direct_kind: Option<DirectKind>,
) -> PathClass {
    match driver {
        DriverKind::Direct => {
            direct_kind.map_or_else(|| PathClass::from_flags(flags), PathClass::from_direct_kind)
        }
        DriverKind::Tailscale
        | DriverKind::Netbird
        | DriverKind::Easytier
        | DriverKind::Vnt
        | DriverKind::Zerotier => {
            let relay = path == PathKind::Relay || flags & FLAG_RELAY_PATH != 0;
            PathClass::new(relay, flags & FLAG_TCP_FALLBACK != 0)
        }
    }
}

/// Score a link from its measured metrics and normalized path class.
pub fn score(metrics: QualityMetrics, class: PathClass) -> f64 {
    metrics.score(class)
}

/// Convenience entry point for the link router's stored fields.
pub fn score_link(
    rtt_ms: Option<f64>,
    loss_rate: f64,
    jitter_ms: f64,
    relay: bool,
    tcp: bool,
) -> f64 {
    score(
        QualityMetrics::new(rtt_ms, loss_rate, jitter_ms),
        PathClass::new(relay, tcp),
    )
}

/// Only finite costs can participate in routing or lazy-channel election.
pub fn usable_score(score: Option<f64>) -> Option<f64> {
    score.filter(|score| score.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_DRIVERS: [DriverKind; 6] = [
        DriverKind::Direct,
        DriverKind::Tailscale,
        DriverKind::Netbird,
        DriverKind::Easytier,
        DriverKind::Vnt,
        DriverKind::Zerotier,
    ];

    fn close(left: f64, right: f64) {
        assert!((left - right).abs() < 1e-9, "expected {right}, got {left}");
    }

    #[test]
    fn score_formula_covers_rtt_loss_jitter_and_path_penalties() {
        close(score_link(Some(20.0), 0.0, 0.0, false, false), 20.0);
        close(score_link(Some(20.0), 0.25, 0.0, false, false), 45.0);
        close(score_link(Some(20.0), 0.25, 4.0, false, false), 49.0);
        close(score_link(Some(20.0), 0.0, 0.0, true, false), 50.0);
        close(score_link(Some(20.0), 0.0, 0.0, false, true), 120.0);
        close(score_link(Some(20.0), 0.0, 0.0, true, true), 150.0);
        close(score_link(None, 0.0, 0.0, false, false), DEFAULT_RTT_MS);
        close(
            score_link(None, 0.25, 4.0, true, true),
            DEFAULT_RTT_MS * 2.25 + RELAY_PENALTY_MS + TCP_PENALTY_MS + 4.0,
        );
    }

    #[test]
    fn direct_kinds_map_to_the_shared_path_classes() {
        assert_eq!(
            PathClass::from_direct_kind(DirectKind::Lan),
            PathClass::DIRECT
        );
        assert_eq!(
            PathClass::from_direct_kind(DirectKind::Private),
            PathClass::DIRECT
        );
        assert_eq!(
            PathClass::from_direct_kind(DirectKind::P2p),
            PathClass::DIRECT
        );
        assert_eq!(
            PathClass::from_direct_kind(DirectKind::Derp),
            PathClass::TCP_RELAY
        );
        assert_eq!(
            PathClass::from_direct_kind(DirectKind::TcpRelay),
            PathClass::TCP_RELAY
        );
    }

    #[test]
    fn all_six_channels_share_one_score_and_path_classification() {
        let metrics = QualityMetrics::new(Some(80.0), 0.05, 3.0);
        close(metrics.score(PathClass::DIRECT), 80.0 * 1.25 + 3.0);
        let expected = metrics.score(PathClass::TCP_RELAY);
        for driver in ALL_DRIVERS {
            let class = classify_path(
                driver,
                PathKind::Relay,
                FLAG_TCP_FALLBACK,
                Some(DirectKind::Derp),
            );
            assert_eq!(class, PathClass::TCP_RELAY);
            close(metrics.score(class), expected);
            close(
                score(metrics, class),
                score_link(Some(80.0), 0.05, 3.0, true, true),
            );
        }
    }

    #[test]
    fn every_channel_normalizes_path_kinds_and_positive_hints() {
        for driver in ALL_DRIVERS {
            let direct_kind = (driver == DriverKind::Direct).then_some(DirectKind::P2p);
            assert_eq!(
                classify_path(driver, PathKind::Direct, 0, direct_kind),
                PathClass::DIRECT
            );
            assert_eq!(
                classify_path(driver, PathKind::Unknown, 0, direct_kind),
                PathClass::DIRECT
            );
            if driver != DriverKind::Direct {
                assert_eq!(
                    classify_path(driver, PathKind::Relay, 0, None),
                    PathClass::RELAY
                );
                assert_eq!(
                    classify_path(driver, PathKind::Direct, FLAG_RELAY_PATH, None),
                    PathClass::RELAY
                );
                assert_eq!(
                    classify_path(
                        driver,
                        PathKind::Direct,
                        FLAG_RELAY_PATH | FLAG_TCP_FALLBACK,
                        None
                    ),
                    PathClass::TCP_RELAY
                );
            }
        }
    }

    #[test]
    fn direct_flags_are_used_only_without_a_direct_kind() {
        let flags = FLAG_RELAY_PATH | FLAG_TCP_FALLBACK;
        assert_eq!(
            classify_path(DriverKind::Direct, PathKind::Unknown, flags, None),
            PathClass::TCP_RELAY
        );
        assert_eq!(
            classify_path(
                DriverKind::Direct,
                PathKind::Unknown,
                flags,
                Some(DirectKind::Lan)
            ),
            PathClass::DIRECT
        );
    }

    #[test]
    fn unusable_scores_are_rejected_and_penalties_are_monotonic() {
        assert_eq!(usable_score(Some(12.5)), Some(12.5));
        assert_eq!(usable_score(Some(f64::NAN)), None);
        assert_eq!(usable_score(Some(f64::INFINITY)), None);
        assert_eq!(usable_score(None), None);

        let metrics = QualityMetrics::new(Some(10.0), 0.0, 0.0);
        assert!(metrics.score(PathClass::DIRECT) < metrics.score(PathClass::RELAY));
        assert!(metrics.score(PathClass::RELAY) < metrics.score(PathClass::TCP_RELAY));
        assert!(metrics.score(PathClass::DIRECT) < metrics.score(PathClass::TCP));
    }
}
