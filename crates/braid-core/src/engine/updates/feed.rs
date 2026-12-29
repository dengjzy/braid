use super::{UpdateManager, UpdatesStatus};
use crate::config::{DriverKind, UpdateConfig};
use crate::crypto::unix_time_ms;
use crate::diagnostics::Event;
use crate::update::{
    core_build_version, feed_url, fetch_index, index_cache, parse_semver, save_index,
    ReleaseChannel, SignedIndex, SignedReleaseManifest,
};
use anyhow::Result;
use serde::Serialize;
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

#[derive(Debug, Clone, Serialize)]
pub struct FeedStatus {
    pub state: &'static str,
    pub checked_ms: Option<u64>,
    pub sequence: Option<u64>,
    pub expires_ms: Option<u64>,
    pub error: Option<String>,
}

pub(super) struct Feed {
    pub url: Option<Url>,
    pub index: Option<SignedIndex>,
    next: Instant,
    checked_ms: Option<u64>,
    error: Option<String>,
}

impl Feed {
    pub fn new(config: &UpdateConfig) -> Result<Self> {
        let url = if config.feed_url.is_empty() {
            None
        } else {
            Some(feed_url(&config.feed_url)?)
        };
        Ok(Self {
            url,
            index: None,
            next: Instant::now(),
            checked_ms: None,
            error: None,
        })
    }

    pub fn allows(&self, m: &SignedReleaseManifest) -> bool {
        self.index
            .as_ref()
            .is_some_and(|i| i.allows(m, unix_time_ms()))
    }

    pub fn status(&self, config: &UpdateConfig) -> FeedStatus {
        let expired = self
            .index
            .as_ref()
            .is_some_and(|i| i.expires_ms <= unix_time_ms());
        let state = if !config.enabled {
            "disabled"
        } else if self.url.is_none() {
            "local"
        } else if config.trusted_signers.is_empty() {
            "untrusted"
        } else if expired {
            "expired"
        } else if self.index.is_some() && (self.error.is_some() || self.checked_ms.is_none()) {
            "cached"
        } else if self.error.is_some() {
            "failed"
        } else if self.index.is_some() {
            "verified"
        } else {
            "unchecked"
        };
        FeedStatus {
            state,
            checked_ms: self.checked_ms,
            error: self.error.clone(),
            sequence: self.index.as_ref().map(|i| i.sequence),
            expires_ms: self.index.as_ref().map(|i| i.expires_ms),
        }
    }

    pub fn incompatible(
        &self,
        config: &UpdateConfig,
        drivers: &[DriverKind],
        version: Option<&str>,
        m: &SignedReleaseManifest,
    ) -> Option<String> {
        if self.url.is_some() && !self.allows(m) {
            return Some("release not listed in a current verified index".into());
        }
        let Some(policy) = &m.policy else {
            return (config.channel != ReleaseChannel::Stable)
                .then(|| "legacy releases are stable only".into());
        };
        if policy.expires_ms <= unix_time_ms()
            || m.created_ms > unix_time_ms().saturating_add(300_000)
        {
            return Some("release outside its validity window".into());
        }
        if policy.channel != config.channel {
            return Some("different release channel".into());
        }
        if let Some(missing) = drivers.iter().find(|d| !policy.drivers.contains(d)) {
            return Some(format!("release missing enabled channel {missing}"));
        }
        let installed = version
            .map(str::to_owned)
            .unwrap_or_else(|| core_build_version().0);
        if parse_semver(&installed).ok() < parse_semver(&policy.minimum_version).ok() {
            return Some(format!(
                "requires Braid {} or later",
                policy.minimum_version
            ));
        }
        None
    }
}

impl UpdateManager {
    pub(super) fn load_feed(&mut self) {
        if let Some(url) = &self.feed.url {
            if self.config.enabled && self.base.is_some() && !self.trusted.is_empty() {
                match index_cache(&self.state_dir, url, &self.trusted) {
                    Ok(cache) => self.feed.index = cache,
                    Err(_) => {
                        self.feed.error =
                            Some("cached index expired, invalid or no longer trusted".into())
                    }
                }
            }
        }
    }

    pub(super) async fn check_feed(&mut self, manual: bool) {
        let hours = self.config.check_interval_hours;
        if !self.config.enabled
            || self.base.is_none()
            || self.trusted.is_empty()
            || (!manual && (hours == 0 || Instant::now() < self.feed.next))
        {
            return;
        }
        let Some(url) = &self.feed.url else { return };
        self.feed.next = Instant::now() + Duration::from_secs(hours as u64 * 3600);
        let mut stop = self.engine.shutdown.subscribe();
        let response = tokio::select! {
            _ = stop.wait_for(|stopped| *stopped) => return,
            response = fetch_index(url) => response,
        };
        // Never forward raw HTTP, storage or deserialization errors to support logs.
        let checked = response.and_then(|index| {
            save_index(&self.state_dir, url, &index, &self.trusted)?;
            Ok(index)
        });
        self.feed.checked_ms = Some(unix_time_ms());
        match checked {
            Ok(index) => {
                self.feed.index = Some(index);
                self.feed.error = None;
                self.engine.log_event(Event::UpdateChecked);
            }
            Err(error) => {
                self.feed.error = Some(error.to_string());
                self.engine.log_event(Event::UpdateCheckFailed);
                tracing::warn!("release index unavailable or rejected");
            }
        }
    }

    pub(super) async fn manual_check(&mut self) -> Result<UpdatesStatus> {
        self.check_feed(true).await;
        self.scan(true, self.config.enabled).await?;
        if self.feed.url.is_none() && self.config.enabled {
            self.engine.log_event(Event::UpdateChecked);
        }
        self.status().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use crate::update::{current_target, ComponentKind, ReleasePolicy, ReleaseSpec};

    #[test]
    fn channel_enabled_drivers_version_and_legacy_policy_cannot_be_bypassed() {
        let cfg = UpdateConfig::default();
        let feed = Feed::new(&cfg).unwrap();
        let signer = Identity::generate();
        let spec = ReleaseSpec {
            component: ComponentKind::Core,
            target: current_target().into(),
            semver: "1.0.0".into(),
            rank: 3,
            proto_abi: 1,
            notes: None,
        };
        let now = unix_time_ms();
        let policy = ReleasePolicy {
            channel: ReleaseChannel::Stable,
            drivers: vec![DriverKind::Direct],
            minimum_version: "0.2.0".into(),
            expires_ms: now + 3600_000,
            commit: None,
        };
        let m = SignedReleaseManifest::sign_with_policy(
            &signer,
            &spec,
            "1".repeat(64),
            10,
            now,
            Some(policy),
        )
        .unwrap();
        assert!(feed.incompatible(&cfg, &[], Some("0.2.0"), &m).is_none());
        assert!(feed
            .incompatible(&cfg, &[DriverKind::Netbird], Some("0.2.0"), &m)
            .is_some());
        assert!(feed.incompatible(&cfg, &[], Some("0.1.0"), &m).is_some());
        let beta = UpdateConfig {
            channel: ReleaseChannel::Beta,
            ..cfg.clone()
        };
        assert!(feed.incompatible(&beta, &[], Some("0.2.0"), &m).is_some());
        let legacy = SignedReleaseManifest::sign(&signer, &spec, "2".repeat(64), 10, now).unwrap();
        assert!(feed.incompatible(&beta, &[], None, &legacy).is_some());
        assert!(feed.incompatible(&cfg, &[], None, &legacy).is_none());
        let cfg = UpdateConfig {
            feed_url: "https://example.org/index.json".into(),
            trusted_signers: vec![signer.public_key_string()],
            ..cfg
        };
        let mut feed = Feed::new(&cfg).unwrap();
        assert!(feed.incompatible(&cfg, &[], Some("0.2.0"), &m).is_some());
        feed.index = Some(SignedIndex::sign(&signer, 1, now + 60_000, vec![m.clone()]).unwrap());
        assert!(feed.incompatible(&cfg, &[], Some("0.2.0"), &m).is_none());
        assert!(feed
            .incompatible(&cfg, &[], Some("0.2.0"), &legacy)
            .is_some());
        feed.index.as_mut().unwrap().expires_ms = now;
        assert!(feed.incompatible(&cfg, &[], Some("0.2.0"), &m).is_some());
        assert_eq!(feed.status(&cfg).state, "expired");
    }
}
