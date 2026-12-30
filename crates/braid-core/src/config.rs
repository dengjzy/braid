//! Typed YAML configuration for the Braid daemon.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use braid_proto::control::DriverId;
use ed25519_dalek::VerifyingKey;
use ipnet::Ipv4Net;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::identity::{format_public_key, parse_public_key};
use crate::sync::{validate_meta_fields, SignedPeer};

pub const DEFAULT_LISTEN_PORT: u16 = 7733;
pub const DEFAULT_MTU: u16 = 1200;
pub const DEFAULT_EXIT_PROXY_PORT: u16 = 7736;
pub(crate) const MAX_SYNCED_STATIC_DIRECT: usize = 8;
pub(crate) const MAX_SYNCED_UNDERLAY: usize = 8;

// Serialize read/modify/rename across the settings panel and the gossip actor.
pub(crate) fn config_edit_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BraidConfig {
    pub node: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub meta_updated_ms: u64,
    #[serde(default, alias = "identity_file", alias = "identity_key")]
    pub private_key: Option<PathBuf>,
    pub overlay: OverlayConfig,
    #[serde(default)]
    pub drivers: DriversConfig,
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub mesh: MeshConfig,
    #[serde(default)]
    pub membership: Option<crate::membership::Roster>,
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub logging: crate::diagnostics::LogConfig,
    #[serde(default)]
    pub exit_node: ExitNodeConfig,
    #[serde(default)]
    pub lazy: LazyConfig,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerConfig>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub feed_url: String,
    pub channel: crate::update::ReleaseChannel,
    pub check_interval_hours: u16,
    pub download_kib_per_sec: u32,
    pub trusted_signers: Vec<String>,
    pub serve_port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_dir: Option<PathBuf>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            feed_url: String::new(),
            channel: Default::default(),
            check_interval_hours: 6,
            download_kib_per_sec: 0,
            trusted_signers: Vec::new(),
            serve_port: 7737,
            store_dir: None,
        }
    }
}

impl UpdateConfig {
    pub fn trusted_keys(&self) -> Result<Vec<VerifyingKey>> {
        ensure!(self.serve_port != 0, "update.serve_port must be nonzero");
        ensure!(self.check_interval_hours <= 168, "update.check_interval_hours must be 0..=168");
        if !self.feed_url.is_empty() { crate::update::feed_url(&self.feed_url)?; }
        let mut unique = HashSet::new();
        self.trusted_signers
            .iter()
            .map(|value| {
                let key = parse_public_key(value).context("invalid trusted release signer")?;
                ensure!(
                    unique.insert(key.to_bytes()),
                    "duplicate trusted release signer"
                );
                Ok(key)
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExitMode {
    #[default]
    Tun,
    Proxy,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ExitNodeConfig {
    pub advertise: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_node: Option<String>,
    pub mode: ExitMode,
    pub allow_lan: bool,
    pub exit_proxy_port: u16,
    // An explicit null disables the local listener. Omission uses the loopback default.
    pub local_proxy_listen: Option<SocketAddr>,
}

impl Default for ExitNodeConfig {
    fn default() -> Self {
        Self {
            advertise: false,
            use_node: None,
            mode: ExitMode::Tun,
            allow_lan: true,
            exit_proxy_port: DEFAULT_EXIT_PROXY_PORT,
            local_proxy_listen: Some((Ipv4Addr::LOCALHOST, DEFAULT_EXIT_PROXY_PORT).into()),
        }
    }
}

impl ExitNodeConfig {
    pub fn validate(&self, config: &BraidConfig) -> Result<()> {
        if let Some(name) = &self.use_node {
            ensure!(
                !self.advertise,
                "cannot advertise and select an exit node at the same time"
            );
            ensure!(
                name != &config.node,
                "cannot use the local node as its own exit node"
            );
            ensure!(config.peers.contains_key(name), "unknown exit node {name}");
        }
        ensure!(self.exit_proxy_port != 0, "exit_proxy_port must be nonzero");
        if let Some(addr) = self.local_proxy_listen {
            ensure!(
                addr.ip().is_loopback(),
                "local_proxy_listen must bind loopback"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MeshConfig {
    pub sync_metadata: bool,
    pub sync_peers: bool,
}

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            sync_metadata: true,
            sync_peers: true,
        }
    }
}

impl BraidConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let yaml = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Self::from_yaml(&yaml).with_context(|| format!("load {}", path.display()))
    }

    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let mut config: Self = serde_yaml::from_str(yaml).context("parse configuration")?;
        let doc: serde_yaml::Value = serde_yaml::from_str(yaml)?;
        let drivers = &doc["drivers"];
        // A saved manual off switch must survive reloads and key rotation.
        for (name, key, process) in [
            (
                "tailscale",
                "auth_key_file",
                &mut config.drivers.tailscale.process,
            ),
            (
                "netbird",
                "setup_key_file",
                &mut config.drivers.netbird.process,
            ),
            (
                "zerotier",
                "network_id",
                &mut config.drivers.zerotier.process,
            ),
        ] {
            let settings = &drivers[name];
            if settings.get("enabled").is_none()
                && settings[key].as_str().is_some_and(|v| !v.trim().is_empty())
            {
                if name == "zerotier" {
                    ensure!(
                        valid_network_id(settings[key].as_str().unwrap_or_default()),
                        "ZeroTier requires a nonzero 16-digit hexadecimal network ID"
                    );
                }
                process.enabled = true;
            }
        }
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_node_name(&self.node),
            "invalid node name {:?}",
            self.node
        );
        validate_meta_fields(self.note.as_deref(), &self.tags)?;
        if let Some(roster) = &self.membership {
            roster.check_config(self)?;
        }
        self.exit_node.validate(self)?;
        self.update.trusted_keys()?;
        self.logging.validate()?;
        ensure!(
            self.overlay.cidr.contains(&self.overlay.ip),
            "overlay IP {} is outside {}",
            self.overlay.ip,
            self.overlay.cidr
        );
        ensure!(
            (576..=1500).contains(&self.overlay.mtu),
            "overlay MTU must be between 576 and 1500"
        );
        ensure!(
            (0.0..=1.0).contains(&self.routing.hysteresis),
            "routing hysteresis must be between 0 and 1"
        );
        self.lazy.validate()?;
        self.drivers.direct.validate_stun()?;
        for relay in self.drivers.direct.relays() {
            crate::derp::origins(&relay.server, &relay.backups)?;
        }

        self.drivers.validate_embedded()?;

        let mut ips = HashSet::from([self.overlay.ip]);
        let mut keys = HashSet::new();
        for (name, peer) in &self.peers {
            ensure!(
                valid_node_name(name) && !name.eq_ignore_ascii_case(&self.node),
                "invalid peer name {name:?}"
            );
            ensure!(
                self.overlay.cidr.contains(&peer.ip),
                "peer {name:?} overlay IP {} is outside {}",
                peer.ip,
                self.overlay.cidr
            );
            ensure!(ips.insert(peer.ip), "duplicate overlay IP {}", peer.ip);
            ensure!(
                !peer.pubkey.is_weak() && keys.insert(peer.pubkey.to_bytes()),
                "invalid or duplicate Ed25519 public key for peer {name:?}"
            );
            validate_meta_fields(peer.note.as_deref(), &peer.tags)
                .with_context(|| format!("invalid metadata for peer {name:?}"))?;
        }
        Ok(())
    }

    pub fn is_managed_network(&self) -> bool {
        self.membership.as_ref().is_some_and(|r| !r.closed)
    }

    pub fn private_key_path(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(
            self.private_key
                .as_deref()
                .unwrap_or(Path::new("identity.key")),
        )
    }

    pub fn update_store_dir(&self, base: &Path) -> PathBuf {
        base.join(
            self.update
                .store_dir
                .as_deref()
                .unwrap_or(Path::new("releases")),
        )
    }
}

pub(crate) fn valid_node_name(name: &str) -> bool {
    let name = name.as_bytes();
    (1..=63).contains(&name.len())
        && name[0].is_ascii_alphanumeric()
        && name[name.len() - 1].is_ascii_alphanumeric()
        && name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayConfig {
    pub cidr: Ipv4Net,
    pub ip: Ipv4Addr,
    #[serde(default = "default_mtu")]
    pub mtu: u16,
    #[serde(default = "enabled")]
    pub hosts_sync: bool,
    #[serde(default)]
    pub split_dns: bool,
}

fn default_mtu() -> u16 {
    DEFAULT_MTU
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
    Direct,
    Tailscale,
    Netbird,
    Easytier,
    Vnt,
    Zerotier,
}

impl DriverKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Tailscale => "tailscale",
            Self::Netbird => "netbird",
            Self::Easytier => "easytier",
            Self::Vnt => "vnt",
            Self::Zerotier => "zerotier",
        }
    }

    pub const fn binary_name(self) -> &'static str {
        let (unix, windows) = match self {
            Self::Direct => ("braid", "braid.exe"),
            Self::Tailscale => ("braid-ts", "braid-ts.exe"),
            Self::Netbird => ("braid-nb", "braid-nb.exe"),
            Self::Easytier => ("braid-et", "braid-et.exe"),
            Self::Vnt => ("braid-vnt", "braid-vnt.exe"),
            Self::Zerotier => ("braid-zt", "braid-zt.exe"),
        };
        if cfg!(windows) {
            windows
        } else {
            unix
        }
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl From<DriverId> for DriverKind {
    fn from(driver: DriverId) -> Self {
        match driver {
            DriverId::Direct => Self::Direct,
            DriverId::Tailscale => Self::Tailscale,
            DriverId::Netbird => Self::Netbird,
            DriverId::Easytier => Self::Easytier,
            DriverId::Vnt => Self::Vnt,
            DriverId::Zerotier => Self::Zerotier,
        }
    }
}

impl From<DriverKind> for DriverId {
    fn from(driver: DriverKind) -> Self {
        match driver {
            DriverKind::Direct => Self::Direct,
            DriverKind::Tailscale => Self::Tailscale,
            DriverKind::Netbird => Self::Netbird,
            DriverKind::Easytier => Self::Easytier,
            DriverKind::Vnt => Self::Vnt,
            DriverKind::Zerotier => Self::Zerotier,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LazyMode {
    #[default]
    Off,
    Asymmetric,
    Symmetric,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeStrategy {
    #[default]
    Staggered,
    Parallel,
    Off,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LazyConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_mode: Option<LazyMode>,
    pub mode: LazyMode,
    pub top_k: usize,
    pub idle_peer_k: usize,
    pub always_on: Vec<DriverKind>,
    pub running_bonus_ms: f64,
    pub probe_strategy: ProbeStrategy,
    #[serde(with = "duration_seconds")]
    pub probe_interval: Duration,
    #[serde(with = "duration_seconds")]
    pub warmup: Duration,
    #[serde(with = "duration_seconds")]
    pub measure: Duration,
    #[serde(with = "duration_seconds")]
    pub sleep_grace: Duration,
    #[serde(with = "duration_seconds")]
    pub replace_after: Duration,
    #[serde(with = "duration_seconds")]
    pub panic_after: Duration,
    #[serde(with = "duration_seconds")]
    pub panic_duration: Duration,
    #[serde(with = "duration_seconds")]
    pub panic_cooldown: Duration,
    #[serde(with = "duration_seconds")]
    pub rendezvous_interval: Duration,
    #[serde(with = "duration_seconds")]
    pub rendezvous_window: Duration,
    pub go_mem_diet: bool,
    pub go_gc: Option<u32>,
    pub go_mem_limit_mb: Option<u32>,
}

impl Default for LazyConfig {
    fn default() -> Self {
        Self {
            resume_mode: None,
            mode: LazyMode::Off,
            top_k: 2,
            idle_peer_k: 1,
            always_on: Vec::new(),
            running_bonus_ms: 10.0,
            probe_strategy: ProbeStrategy::Staggered,
            probe_interval: Duration::from_secs(7200),
            warmup: Duration::from_secs(20),
            measure: Duration::from_secs(30),
            sleep_grace: Duration::from_secs(60),
            replace_after: Duration::from_secs(3),
            panic_after: Duration::from_secs(8),
            panic_duration: Duration::from_secs(90),
            panic_cooldown: Duration::from_secs(300),
            rendezvous_interval: Duration::from_secs(1800),
            rendezvous_window: Duration::from_secs(60),
            go_mem_diet: false,
            go_gc: None,
            go_mem_limit_mb: None,
        }
    }
}

impl LazyConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=5).contains(&self.top_k),
            "lazy.top_k must be between 1 and 5"
        );
        ensure!(
            self.idle_peer_k <= 5,
            "lazy.idle_peer_k must be between 0 and 5"
        );
        ensure!(
            self.running_bonus_ms.is_finite() && self.running_bonus_ms >= 0.0,
            "lazy.running_bonus_ms must be finite and nonnegative"
        );
        let probe_window = self.warmup.saturating_add(self.measure);
        ensure!(
            !probe_window.is_zero() && probe_window <= Duration::from_secs(u64::from(u32::MAX)),
            "lazy.warmup plus lazy.measure must be between 1 and {} seconds",
            u32::MAX
        );
        ensure!(
            self.probe_strategy == ProbeStrategy::Off || !self.probe_interval.is_zero(),
            "lazy.probe_interval must be positive when periodic probing is enabled"
        );
        ensure!(
            !self.panic_duration.is_zero(),
            "lazy.panic_duration must be positive"
        );
        ensure!(
            self.rendezvous_interval.is_zero()
                || self.rendezvous_window <= self.rendezvous_interval,
            "lazy.rendezvous_window must not exceed lazy.rendezvous_interval"
        );
        Ok(())
    }
}

mod duration_seconds {
    use super::{parse_quantity, Deserializer, Duration};
    use serde::Serializer;

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        let seconds = parse_quantity(deserializer, &[("s", 1), ("m", 60), ("h", 3600), ("", 1)])?;
        let seconds = u32::try_from(seconds).map_err(serde::de::Error::custom)?;
        Ok(Duration::from_secs(u64::from(seconds)))
    }

    pub(super) fn serialize<S: Serializer>(
        duration: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(duration.as_secs())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DriversConfig {
    pub direct: DirectConfig,
    pub tailscale: TailscaleConfig,
    pub netbird: NetbirdConfig,
    pub easytier: EasytierConfig,
    pub vnt: VntConfig,
    pub zerotier: ZerotierConfig,
}

/// A pin authenticating a separate executable cannot authenticate linked code.
/// Keep the error typed so offline diagnosis never needs to print untrusted YAML.

#[derive(Debug, thiserror::Error)]
#[error("drivers.{0}.sha256 pins a separate executable. {0} is built into Braid. Verify the whole Braid release and remove this incompatible pin before enabling the channel.")]
pub struct IncompatiblePin(pub DriverKind);

fn valid_network_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id != "0000000000000000"
}

impl DriversConfig {
    pub fn available(driver: DriverKind) -> bool {
        match driver {
            DriverKind::Direct => true,
            DriverKind::Easytier => cfg!(feature = "easytier"),
            DriverKind::Vnt => cfg!(feature = "vnt"),
            DriverKind::Zerotier => cfg!(feature = "zerotier"),
            DriverKind::Tailscale => cfg!(any(feature = "tailscale", feature = "tailscale-rs")),
            DriverKind::Netbird => cfg!(feature = "netbird"),
        }
    }

    pub(crate) fn validate_embedded(&self) -> Result<()> {
        for (driver, options) in self.enabled_libraries() {
            ensure!(
                Self::available(driver),
                "当前版本未包含 {driver} 通道，请使用完整版或禁用该通道"
            );
            ensure!(options.sha256.is_none(), IncompatiblePin(driver));
        }
        Ok(())
    }

    pub fn enabled_libraries(&self) -> impl Iterator<Item = (DriverKind, &ChannelOptions)> {
        self.library_options()
            .into_iter()
            .filter(|(_, options)| options.enabled)
    }

    /// Every optional channel, enabled or not, so the panel can show a disabled driver too.
    pub fn all_library_channels(&self) -> impl Iterator<Item = (DriverKind, &ChannelOptions)> {
        self.library_options().into_iter()
    }

    /// The YAML field that records where this driver's credential is stored.
    pub const fn credential_field(driver: DriverKind) -> Option<&'static str> {
        match driver {
            DriverKind::Tailscale => Some("auth_key_file"),
            DriverKind::Netbird => Some("setup_key_file"),
            DriverKind::Easytier => Some("secret_file"),
            DriverKind::Vnt => Some("token_file"),
            DriverKind::Direct | DriverKind::Zerotier => None,
        }
    }

    /// Configured credential path, if the YAML names one.
    pub fn credential_file(&self, driver: DriverKind) -> Option<&PathBuf> {
        match driver {
            DriverKind::Tailscale => self.tailscale.auth_key_file.as_ref(),
            DriverKind::Netbird => self.netbird.setup_key_file.as_ref(),
            DriverKind::Easytier => self.easytier.secret_file.as_ref(),
            DriverKind::Vnt => self.vnt.token_file.as_ref(),
            DriverKind::Direct | DriverKind::Zerotier => None,
        }
    }

    /// Structured, non-secret driver settings, safe to show in the panel.
    pub fn public_options(&self, kind: DriverKind) -> Map<String, Value> {
        let Some((_, options)) = self
            .library_options()
            .into_iter()
            .find(|(driver, _)| *driver == kind)
        else {
            return Map::new();
        };
        let mut json = options.driver_config.clone();
        match kind {
            DriverKind::Easytier => {
                if let Some(network_name) = &self.easytier.network_name {
                    json.insert("network_name".into(), Value::from(network_name.clone()));
                }
                if let Some(ip) = self.easytier.ip {
                    json.insert("ip".into(), Value::from(ip.to_string()));
                }
                if !self.easytier.peers.is_empty() {
                    json.insert("peers".into(), Value::from(self.easytier.peers.clone()));
                }
            }
            DriverKind::Vnt => {
                if let Some(ip) = self.vnt.ip {
                    json.insert("ip".into(), Value::from(ip.to_string()));
                }
            }
            DriverKind::Zerotier => {
                if let Some(network_id) = &self.zerotier.network_id {
                    json.insert("network_id".into(), Value::from(network_id.clone()));
                }
            }
            DriverKind::Direct | DriverKind::Tailscale | DriverKind::Netbird => {}
        }
        json
    }

    fn library_options(&self) -> [(DriverKind, &ChannelOptions); 5] {
        [
            (DriverKind::Tailscale, &self.tailscale.process),
            (DriverKind::Netbird, &self.netbird.process),
            (DriverKind::Easytier, &self.easytier.process),
            (DriverKind::Vnt, &self.vnt.process),
            (DriverKind::Zerotier, &self.zerotier.process),
        ]
    }

    /// Resolve credentials in the core before passing settings to the driver.
    pub fn driver_options(&self, kind: DriverKind, base_dir: &Path) -> Result<Map<String, Value>> {
        let mut json = self.public_options(kind);
        let (credential, file) = match kind {
            DriverKind::Direct | DriverKind::Zerotier => return Ok(json),
            DriverKind::Tailscale => ("auth_key", self.tailscale.auth_key_file.as_ref()),
            DriverKind::Netbird => ("setup_key", self.netbird.setup_key_file.as_ref()),
            DriverKind::Easytier => ("network_secret", self.easytier.secret_file.as_ref()),
            DriverKind::Vnt => ("token", self.vnt.token_file.as_ref()),
        };
        if let Some(file) = file {
            let path = base_dir.join(file);
            let value = fs::read_to_string(&path)
                .with_context(|| format!("read {kind} credentials from {}", path.display()))?;
            json.insert(credential.into(), Value::from(value.trim()));
        }
        Ok(json)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DirectConfig {
    pub stun_enabled: Option<bool>,
    pub stun: Option<SocketAddr>,
    pub stun_servers: Vec<String>,
    pub relay_server: Option<String>,
    pub derp: Option<crate::derp::Route>,
    pub derp_peers: Vec<crate::derp::Route>,
    pub enabled: bool,
    pub listen: SocketAddr,
}

pub const DEFAULT_STUN: &str = "stun.cloudflare.com:3478";

impl DirectConfig {
    pub fn uses_stun(&self) -> bool {
        self.stun_enabled.unwrap_or_else(|| {
            !cfg!(any(target_os = "android", target_os = "ios"))
                || self.stun.is_some()
                || !self.stun_servers.is_empty()
        })
    }

    pub fn stun_hosts(&self) -> Vec<String> {
        if self.stun_servers.is_empty() && self.stun.is_none() {
            vec![DEFAULT_STUN.to_owned()]
        } else {
            self.stun_servers.clone()
        }
    }

    fn validate_stun(&self) -> Result<()> {
        ensure!(self.stun_servers.len() <= 5, "最多填写五个 STUN 地址");
        for server in &self.stun_servers {
            let (host, port) = server.rsplit_once(':').context("请输入 STUN 域名:端口")?;
            ensure!(
                host.len() <= 253 && host.contains('.')
                    && host.split('.').all(|part| !part.is_empty() && part.len() <= 63
                        && !part.starts_with('-') && !part.ends_with('-')
                        && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
                    && port.parse::<u16>().is_ok_and(|p| p > 0),
                "请输入有效的 STUN 域名和端口，例如 stun.cloudflare.com:3478"
            );
        }
        Ok(())
    }

    pub fn relays(&self) -> impl Iterator<Item = &crate::derp::Route> {
        self.derp.iter().chain(self.derp_peers.iter())
    }
}
impl Default for DirectConfig {
    fn default() -> Self {
        Self {
            stun_enabled: None,
            stun: None,
            stun_servers: Vec::new(),
            relay_server: None,
            derp: None,
            derp_peers: vec![],
            enabled: true,
            listen: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), DEFAULT_LISTEN_PORT),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ChannelOptions {
    pub enabled: bool,
    pub binary: Option<PathBuf>,
    pub sha256: Option<String>,
    pub listen_port: u16,
    pub driver_config: Map<String, Value>,
}

impl Default for ChannelOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            binary: None,
            sha256: None,
            listen_port: DEFAULT_LISTEN_PORT,
            driver_config: Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TailscaleConfig {
    #[serde(flatten)]
    pub process: ChannelOptions,
    pub auth_key_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct NetbirdConfig {
    #[serde(flatten)]
    pub process: ChannelOptions,
    pub setup_key_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct EasytierConfig {
    #[serde(flatten)]
    pub process: ChannelOptions,
    pub network_name: Option<String>,
    pub secret_file: Option<PathBuf>,
    pub ip: Option<Ipv4Addr>,
    pub peers: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VntConfig {
    #[serde(flatten)]
    pub process: ChannelOptions,
    pub token_file: Option<PathBuf>,
    pub ip: Option<Ipv4Addr>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ZerotierConfig {
    #[serde(flatten)]
    pub process: ChannelOptions,
    pub network_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoutingConfig {
    pub hysteresis: f64,
    pub dup_small_bytes: usize,
    #[serde(
        alias = "dup_rate_limit",
        alias = "dup_rate_limit_bytes_per_second",
        deserialize_with = "parse_byte_rate"
    )]
    pub dup_rate_limit_bytes_per_sec: u64,
    #[serde(alias = "dup_max_rtt_diff", deserialize_with = "parse_milliseconds")]
    pub dup_max_rtt_diff_ms: u64,
    pub prefer: BTreeMap<String, Vec<DriverKind>>,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            hysteresis: 0.15,
            dup_small_bytes: 512,
            dup_rate_limit_bytes_per_sec: 128 * 1024,
            dup_max_rtt_diff_ms: 150,
            prefer: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerConfig {
    pub ip: Ipv4Addr,
    #[serde(deserialize_with = "deserialize_pubkey")]
    pub pubkey: VerifyingKey,
    #[serde(default)]
    pub static_direct: Vec<SocketAddr>,
    #[serde(
        default,
        alias = "underlays",
        alias = "underlay_addresses",
        deserialize_with = "deserialize_underlay"
    )]
    pub underlay: BTreeMap<DriverKind, Vec<SocketAddr>>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub meta_updated_ms: u64,
}

fn deserialize_pubkey<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<VerifyingKey, D::Error> {
    parse_public_key(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

fn deserialize_underlay<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<DriverKind, Vec<SocketAddr>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Endpoints {
        Single(SocketAddr),
        Multiple(Vec<SocketAddr>),
    }

    let options = BTreeMap::<DriverKind, Endpoints>::deserialize(deserializer)?;
    Ok(options
        .into_iter()
        .map(|(kind, endpoints)| {
            let endpoints = match endpoints {
                Endpoints::Single(endpoint) => vec![endpoint],
                Endpoints::Multiple(endpoints) => endpoints,
            };
            (kind, endpoints)
        })
        .collect())
}

fn parse_byte_rate<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    parse_quantity(
        deserializer,
        &[("MiB/s", 1024 * 1024), ("KiB/s", 1024), ("B/s", 1)],
    )
}

fn parse_milliseconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    parse_quantity(deserializer, &[("ms", 1), ("s", 1000)])
}

fn parse_quantity<'de, D: Deserializer<'de>>(
    deserializer: D,
    units: &[(&str, u64)],
) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Quantity {
        Number(u64),
        Text(String),
    }

    match Quantity::deserialize(deserializer)? {
        Quantity::Number(number) => Ok(number),
        Quantity::Text(text) => {
            let (number, multiplier) = units
                .iter()
                .find_map(|&(suffix, multiplier)| {
                    text.trim()
                        .strip_suffix(suffix)
                        .map(|number| (number.trim(), multiplier))
                })
                .ok_or_else(|| serde::de::Error::custom("invalid quantity unit"))?;
            number
                .parse::<u64>()
                .ok()
                .and_then(|value| value.checked_mul(multiplier))
                .ok_or_else(|| serde::de::Error::custom("quantity is invalid or too large"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    const OVERLAY: &str = "node: laptop\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.0.20\n";

    #[test]
    fn configured_providers_start_independently_and_respect_manual_off() {
        let yaml = format!(
            "{OVERLAY}drivers:
  tailscale: {{auth_key_file: secrets/ts.key}}
  netbird: {{setup_key_file: secrets/nb.key, enabled: false}}
  zerotier: {{network_id: '8056c2e21c000001'}}
"
        );
        let cfg = BraidConfig::from_yaml(&yaml).unwrap();
        assert!(cfg.drivers.tailscale.process.enabled);
        assert!(!cfg.drivers.netbird.process.enabled);
        assert!(cfg.drivers.zerotier.process.enabled);
        let cfg = BraidConfig::from_yaml(&yaml.replace(", enabled: false", "")).unwrap();
        assert_eq!(cfg.drivers.enabled_libraries().count(), 3);
        assert!(BraidConfig::from_yaml(&yaml.replace("8056c2e21c000001", "invalid")).is_err());
        assert_eq!(
            BraidConfig::from_yaml(OVERLAY)
                .unwrap()
                .drivers
                .enabled_libraries()
                .count(),
            0
        );
    }

    #[test]
    fn late_panel_response_cannot_overwrite_newer_saved_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        fs::write(&path, OVERLAY).unwrap();
        BraidConfig::apply_node_meta(&path, "laptop", Some("new"), &["ok".into()], 42).unwrap();
        let saved = fs::read(&path).unwrap();
        BraidConfig::apply_node_meta(&path, "laptop", None, &[], 41).unwrap();
        assert_eq!(fs::read(&path).unwrap(), saved);
    }

    #[test]
    fn synced_peer_endpoint_lists_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        fs::write(&path, OVERLAY).unwrap();
        let signer = Identity::generate();
        let peer_key = Identity::generate().public_key();
        let mut static_direct: Vec<SocketAddr> = (0..12)
            .map(|port| SocketAddr::from(([198, 51, 100, 1], 4000 + port)))
            .collect();
        static_direct.insert(0, "127.0.0.1:0".parse().unwrap());
        let underlay = BTreeMap::from([
            (
                DriverKind::Tailscale,
                (0..6)
                    .map(|port| SocketAddr::from(([100, 64, 0, 1], 4000 + port)))
                    .collect::<Vec<_>>(),
            ),
            (
                DriverKind::Netbird,
                (0..6)
                    .map(|port| SocketAddr::from(([100, 64, 0, 2], 4000 + port)))
                    .collect::<Vec<_>>(),
            ),
        ]);
        let record = SignedPeer::sign(
            &signer,
            "nas".into(),
            "10.173.0.10".parse().unwrap(),
            peer_key,
            static_direct,
            underlay,
            None,
            &[],
            0,
        )
        .unwrap();
        assert!(BraidConfig::upsert_synced_peer(&path, &record).unwrap());
        let fresh = BraidConfig::load(&path).unwrap();
        let peer = &fresh.peers["nas"];
        assert_eq!(peer.static_direct.len(), MAX_SYNCED_STATIC_DIRECT);
        assert!(!peer.static_direct.contains(&"127.0.0.1:0".parse().unwrap()));
        let underlay_count: usize = peer.underlay.values().map(Vec::len).sum();
        assert_eq!(underlay_count, MAX_SYNCED_UNDERLAY);

        // A second record for the same peer cannot grow past the caps either.
        let more = SignedPeer::sign(
            &signer,
            "nas".into(),
            "10.173.0.10".parse().unwrap(),
            peer_key,
            (0..12)
                .map(|port| SocketAddr::from(([198, 51, 100, 2], 5000 + port)))
                .collect(),
            BTreeMap::from([(
                DriverKind::Tailscale,
                (0..12)
                    .map(|port| SocketAddr::from(([100, 64, 0, 2], 5000 + port)))
                    .collect(),
            )]),
            None,
            &[],
            0,
        )
        .unwrap();
        assert!(!BraidConfig::upsert_synced_peer(&path, &more).unwrap());
        let fresh = BraidConfig::load(&path).unwrap();
        let peer = &fresh.peers["nas"];
        assert_eq!(peer.static_direct.len(), MAX_SYNCED_STATIC_DIRECT);
        let underlay_count: usize = peer.underlay.values().map(Vec::len).sum();
        assert_eq!(underlay_count, MAX_SYNCED_UNDERLAY);
    }

    #[test]
    fn synced_underlay_preserves_the_first_address_of_each_driver() {
        use DriverKind::{Easytier, Netbird, Tailscale, Zerotier};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        fs::write(&path, OVERLAY).unwrap();
        let signer = Identity::generate();
        let peer_key = Identity::generate().public_key();
        let record = |underlay| {
            SignedPeer::sign(
                &signer,
                "nas".into(),
                "10.173.0.10".parse().unwrap(),
                peer_key,
                vec![],
                underlay,
                None,
                &[],
                0,
            )
            .unwrap()
        };
        let addr = |i| SocketAddr::from(([192, 0, 2, i], 7734));
        let crowded = BTreeMap::from([
            (Tailscale, (1..=6).map(addr).collect()),
            (Netbird, vec![addr(7)]),
            (Easytier, vec![addr(8)]),
            (Zerotier, vec![addr(9)]),
        ]);
        let mut expected = crowded.clone();
        expected.get_mut(&Tailscale).unwrap().pop();
        let announce = record(crowded.clone());
        let saved = || {
            BraidConfig::load(&path).unwrap().peers["nas"]
                .underlay
                .clone()
        };

        // A new peer and an oversized local address book need the same cap.
        assert!(BraidConfig::upsert_synced_peer(&path, &announce).unwrap());
        assert_eq!(saved(), expected);
        let edit = |underlay| {
            BraidConfig::apply_peer_edit(
                &path,
                "nas",
                &PeerEdit {
                    underlay: Some(underlay),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        edit(crowded.clone());
        assert!(BraidConfig::upsert_synced_peer(&path, &record(BTreeMap::new())).unwrap());
        assert_eq!(saved(), expected);

        // A newly announced channel may replace a redundant address, but
        // later alternatives must not displace the saved first addresses.
        let mut full = crowded;
        full.remove(&Zerotier);
        edit(full);
        let update = record(BTreeMap::from([
            (Netbird, vec![addr(10)]),
            (
                Zerotier,
                vec!["192.0.2.9:0".parse().unwrap(), addr(9), addr(11)],
            ),
        ]));
        assert!(BraidConfig::upsert_synced_peer(&path, &update).unwrap());
        assert_eq!(saved(), expected);
        assert!(!BraidConfig::upsert_synced_peer(&path, &update).unwrap());
    }

    #[test]
    fn membership_persistence_respects_local_metadata_opt_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        fs::write(&path, format!("{OVERLAY}mesh: {{sync_metadata: false}}\n")).unwrap();
        let signer = Identity::generate();
        let peer_key = Identity::generate().public_key();
        let record = |direct| {
            SignedPeer::sign(
                &signer,
                "nas".into(),
                "10.173.0.10".parse().unwrap(),
                peer_key,
                direct,
                BTreeMap::new(),
                Some("remote"),
                &["work".into()],
                42,
            )
            .unwrap()
        };
        assert!(BraidConfig::upsert_synced_peer(&path, &record(vec![])).unwrap());
        let fresh = BraidConfig::load(&path).unwrap();
        let peer = &fresh.peers["nas"];
        assert!(peer.note.is_none() && peer.tags.is_empty());
        assert_eq!(peer.meta_updated_ms, 0);

        BraidConfig::apply_node_meta(&path, "nas", Some("mine"), &["home".into()], 7).unwrap();
        let addr = "127.0.0.1:7733".parse().unwrap();
        assert!(BraidConfig::upsert_synced_peer(&path, &record(vec![addr])).unwrap());
        let updated = BraidConfig::load(&path).unwrap();
        let peer = &updated.peers["nas"];
        assert_eq!(peer.static_direct, [addr]);
        assert_eq!(peer.note.as_deref(), Some("mine"));
        assert_eq!(peer.tags, ["home"]);
        assert_eq!(peer.meta_updated_ms, 7);
    }

    #[test]
    fn release_trust_validation_and_atomic_config_edits() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let path = base.join("braid.yaml");
        let defaults = BraidConfig::from_yaml(OVERLAY).unwrap();
        assert_eq!(defaults.update, UpdateConfig::default());
        assert_eq!(defaults.update_store_dir(base), base.join("releases"));
        let original = format!("{OVERLAY}update: {{store_dir: cache/packages}}\n");
        fs::write(&path, &original).unwrap();
        let key = Identity::generate().public_key_string();
        for keys in [
            vec!["invalid".into()],
            vec![format!("ed25519:{}", "A".repeat(43))],
            vec![key.clone(), key.trim_end_matches('=').into()],
        ] {
            let edit = UpdateConfigEdit {
                trusted_signers: Some(keys),
                ..Default::default()
            };
            assert!(BraidConfig::apply_update_config_edit(&path, &edit).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        let edit = UpdateConfigEdit {
            enabled: Some(false),
            serve_port: Some(8100),
            trusted_signers: Some(vec![key.clone()]),
            ..Default::default()
        };
        let updated = BraidConfig::apply_update_config_edit(&path, &edit).unwrap();
        assert_eq!(updated.update_store_dir(base), base.join("cache/packages"));
        assert_eq!(updated.update, BraidConfig::load(&path).unwrap().update);
        assert_eq!(
            updated.update.trusted_keys().unwrap(),
            [parse_public_key(&key).unwrap()]
        );
        assert!(!updated.update.enabled);
        assert_eq!(updated.update.serve_port, 8100);
    }

    #[test]
    fn an_enabled_channel_cannot_pin_a_separate_executable() {
        let pin = "1".repeat(64);
        let yaml = format!("{OVERLAY}drivers:\n  vnt: {{enabled: true, sha256: '{pin}'}}\n");
        assert!(BraidConfig::from_yaml(&yaml)
            .and_then(|c| c.drivers.validate_embedded())
            .is_err());
    }

    #[test]
    fn exit_defaults_and_role_validation() {
        let defaults = BraidConfig::from_yaml(OVERLAY).unwrap().exit_node;
        assert_eq!(defaults.mode, ExitMode::Tun);
        assert_eq!(defaults.exit_proxy_port, 7736);
        assert_eq!(
            defaults.local_proxy_listen,
            Some("127.0.0.1:7736".parse().unwrap())
        );
        assert!(defaults.allow_lan);
        assert!(!defaults.advertise);
        assert_eq!(defaults.use_node, None);
        let key = Identity::from_seed([1; 32]).public_key_string();
        let config = format!("{OVERLAY}peers:\n  nas:\n    ip: 10.173.0.10\n    pubkey: {key}\n");
        for block in [
            "{advertise: true, use_node: nas}",
            "{use_node: laptop}",
            "{use_node: unknown}",
            "{exit_proxy_port: 0}",
            "{local_proxy_listen: '0.0.0.0:7736'}",
            "{unknown_field: true}",
        ] {
            assert!(
                BraidConfig::from_yaml(&format!("{config}exit_node: {block}")).is_err(),
                "{block}"
            );
        }
        let partial =
            BraidConfig::from_yaml(&format!("{config}exit_node: {{mode: proxy}}")).unwrap();
        assert_eq!(
            partial.exit_node.local_proxy_listen,
            defaults.local_proxy_listen
        );
    }

    #[test]
    fn defaults_and_documented_routing_units() {
        let key = Identity::from_seed([1; 32]).public_key_string();
        let config = BraidConfig::from_yaml(&format!(
            "{OVERLAY}\
             drivers:\n  tailscale:\n    enabled: true\n    listen_port: 9123\n    auth_key_file: ts.key\n\
             routing:\n  dup_rate_limit: 128KiB/s\n  dup_max_rtt_diff: 150ms\n  prefer:\n    nas: [direct, tailscale]\n\
             peers:\n  nas:\n    ip: 10.173.0.10\n    pubkey: {key}\n    static_direct: ['[::1]:7933']\n    underlay:\n      tailscale: [100.64.0.10:9123]\n",
        ))
        .unwrap();
        assert_eq!(config.overlay.mtu, 1200);
        assert!(config.overlay.hosts_sync);
        assert!(!config.overlay.split_dns);
        assert_eq!(config.routing.dup_rate_limit_bytes_per_sec, 131_072);
        assert_eq!(config.routing.dup_max_rtt_diff_ms, 150);
        assert_eq!(
            config.routing.prefer["nas"],
            [DriverKind::Direct, DriverKind::Tailscale]
        );
        let (kind, process) = config.drivers.enabled_libraries().next().unwrap();
        assert_eq!(kind, DriverKind::Tailscale);
        assert_eq!(process.listen_port, 9123);
        assert_eq!(
            config.peers["nas"].underlay[&kind],
            ["100.64.0.10:9123".parse().unwrap()]
        );

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("ts.key"), "test-key\n").unwrap();
        assert_eq!(
            config.drivers.driver_options(kind, dir.path()).unwrap()["auth_key"],
            "test-key"
        );
        assert_eq!(
            config.private_key_path(dir.path()),
            dir.path().join("identity.key")
        );
    }

    #[test]
    fn easytier_secret_file_uses_the_embedded_driver_option() {
        let config = BraidConfig::from_yaml(&format!(
            "{OVERLAY}drivers:\n  easytier:\n    enabled: true\n    secret_file: et.key\n",
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let value = "fixture-value";
        fs::write(dir.path().join("et.key"), format!("{value}\n")).unwrap();
        let options = config
            .drivers
            .driver_options(DriverKind::Easytier, dir.path())
            .unwrap();
        assert_eq!(options["network_secret"], value);
    }

    #[test]
    fn overlay_edit_validates_partial_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        fs::write(&path, OVERLAY).unwrap();
        let parsed = BraidConfig::apply_overlay_edit(
            &path,
            &OverlayEdit {
                ip: Some("10.174.0.20".parse().unwrap()),
                ..OverlayEdit::default()
            },
        );
        assert!(
            parsed.is_err(),
            "an address outside the CIDR must be refused"
        );
        assert_eq!(
            BraidConfig::load(&path).unwrap().overlay.ip,
            "10.173.0.20".parse::<Ipv4Addr>().unwrap()
        );
        BraidConfig::apply_overlay_edit(
            &path,
            &OverlayEdit {
                mtu: Some(1400),
                node: Some("laptop-2".into()),
                ..OverlayEdit::default()
            },
        )
        .unwrap();
        let edited = BraidConfig::load(&path).unwrap();
        assert_eq!(edited.overlay.mtu, 1400);
        assert_eq!(edited.node, "laptop-2");
        assert_eq!(
            edited.overlay.ip,
            "10.173.0.20".parse::<Ipv4Addr>().unwrap()
        );
    }

    #[test]
    fn edits_drivers_routing_peers_and_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let key = Identity::from_seed([1; 32]).public_key_string();
        fs::write(
            &path,
            format!(
                "{OVERLAY}peers:\n  nas:\n    ip: 10.173.0.10\n    pubkey: {key}\n    static_direct: ['192.168.1.10:7733']\n"
            ),
        )
        .unwrap();

        // Disabled channels stay visible to the panel but are not started.
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(config.drivers.all_library_channels().count(), 5);
        assert_eq!(config.drivers.enabled_libraries().count(), 0);

        BraidConfig::apply_driver_edit(
            &path,
            &DriverEdit {
                driver: DriverKind::Zerotier,
                enabled: Some(true),
                listen_port: Some(9123),
                network_id: Some("8056c2e21c000001".into()),
                ..DriverEdit::default()
            },
        )
        .unwrap();
        let config = BraidConfig::load(&path).unwrap();
        assert!(config.drivers.zerotier.process.enabled);
        assert_eq!(config.drivers.zerotier.process.listen_port, 9123);
        assert_eq!(
            config.drivers.zerotier.network_id.as_deref(),
            Some("8056c2e21c000001")
        );
        assert_eq!(
            config.drivers.public_options(DriverKind::Zerotier)["network_id"],
            "8056c2e21c000001"
        );

        BraidConfig::apply_routing_edit(
            &path,
            &RoutingEdit {
                hysteresis: Some(0.3),
                dup_small_bytes: Some(1024),
                prefer: Some(vec![PreferEdit {
                    peer: "nas".into(),
                    drivers: vec![DriverKind::Tailscale, DriverKind::Direct],
                }]),
                ..RoutingEdit::default()
            },
        )
        .unwrap();
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(config.routing.hysteresis, 0.3);
        assert_eq!(config.routing.dup_small_bytes, 1024);
        assert_eq!(
            config.routing.prefer["nas"],
            [DriverKind::Tailscale, DriverKind::Direct]
        );
        assert!(BraidConfig::apply_routing_edit(
            &path,
            &RoutingEdit {
                hysteresis: Some(1.5),
                ..RoutingEdit::default()
            },
        )
        .is_err());

        BraidConfig::set_credential_file(&path, DriverKind::Tailscale, "secrets/tailscale.key")
            .unwrap();
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(
            config.drivers.tailscale.auth_key_file,
            Some(PathBuf::from("secrets/tailscale.key"))
        );
        assert_eq!(
            config
                .credential_path(dir.path(), DriverKind::Tailscale)
                .unwrap(),
            dir.path().join("secrets/tailscale.key")
        );

        let edit: PeerEdit = serde_json::from_str(
            r#"{"underlay": [{"driver": "tailscale", "addresses": ["100.64.0.10:7733"]}]}"#,
        )
        .unwrap();
        assert_eq!(
            edit.underlay.unwrap()[&DriverKind::Tailscale],
            ["100.64.0.10:7733".parse().unwrap()]
        );

        BraidConfig::apply_peer_edit(
            &path,
            "nas",
            &PeerEdit {
                ip: Some("10.173.0.11".parse().unwrap()),
                static_direct: Some(vec!["192.168.1.11:7733".parse().unwrap()]),
                underlay: None,
            },
        )
        .unwrap();
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(
            config.peers["nas"].ip,
            "10.173.0.11".parse::<Ipv4Addr>().unwrap()
        );
        assert_eq!(config.peers["nas"].static_direct.len(), 1);
        assert!(BraidConfig::apply_peer_edit(&path, "ghost", &PeerEdit::default()).is_err());

        assert!(BraidConfig::remove_peer(&path, "nas").unwrap());
        assert!(!BraidConfig::remove_peer(&path, "nas").unwrap());
        assert!(BraidConfig::load(&path).unwrap().peers.is_empty());
    }

    #[test]
    fn rejects_invalid_cidr_membership_mtu_and_peer_identity() {
        assert!(BraidConfig::from_yaml(&OVERLAY.replace("10.173.0.20", "10.174.0.20")).is_err());
        for mtu in [575, 1501] {
            assert!(BraidConfig::from_yaml(&format!("{OVERLAY}  mtu: {mtu}\n")).is_err());
        }
        let key = Identity::from_seed([1; 32]).public_key_string();
        let second = Identity::from_seed([2; 32]).public_key_string();
        let peers = format!(
            "peers:\n  nas:\n    ip: 10.173.0.10\n    pubkey: {key}\n  desktop:\n    ip: 10.173.0.10\n    pubkey: {second}\n",
        );
        assert!(BraidConfig::from_yaml(&format!("{OVERLAY}{peers}")).is_err());
        let malformed =
            format!("{OVERLAY}peers:\n  nas:\n    ip: 10.173.0.10\n    pubkey: ed25519:bad\n");
        assert!(BraidConfig::from_yaml(&malformed).is_err());
    }

    #[test]
    fn lazy_is_opt_in_with_documented_defaults() {
        let config = BraidConfig::from_yaml(OVERLAY).unwrap();
        let lazy = config.lazy;
        assert_eq!(lazy.mode, LazyMode::Off);
        assert_eq!(lazy.probe_strategy, ProbeStrategy::Staggered);
        assert_eq!((lazy.top_k, lazy.idle_peer_k), (2, 1));
        assert!(lazy.always_on.is_empty());
        assert_eq!(lazy.running_bonus_ms, 10.0);
        assert_eq!(lazy.probe_interval, Duration::from_secs(7200));
        assert_eq!(lazy.warmup, Duration::from_secs(20));
        assert_eq!(lazy.measure, Duration::from_secs(30));
        assert_eq!(lazy.sleep_grace, Duration::from_secs(60));
        assert_eq!(lazy.replace_after, Duration::from_secs(3));
        assert_eq!(lazy.panic_after, Duration::from_secs(8));
        assert_eq!(lazy.panic_duration, Duration::from_secs(90));
        assert_eq!(lazy.panic_cooldown, Duration::from_secs(300));
        assert_eq!(lazy.rendezvous_interval, Duration::from_secs(1800));
        assert_eq!(lazy.rendezvous_window, Duration::from_secs(60));
        assert_eq!(
            lazy,
            BraidConfig::from_yaml(&format!("{OVERLAY}lazy: {{}}\n"))
                .unwrap()
                .lazy
        );
    }

    #[test]
    fn lazy_config_accepts_all_documented_duration_units_and_modes() {
        let config = BraidConfig::from_yaml(&format!(
            "{OVERLAY}lazy:\n  mode: symmetric\n  always_on: [easytier, direct]\n  idle_peer_k: 0\n  probe_strategy: parallel\n  probe_interval: 3h\n  warmup: 1m\n  measure: 8s\n  sleep_grace: 3\n  panic_cooldown: '10'\n  rendezvous_interval: 0\n"
        )).unwrap();
        let lazy = config.lazy;
        assert_eq!(lazy.mode, LazyMode::Symmetric);
        assert_eq!(lazy.always_on, [DriverKind::Easytier, DriverKind::Direct]);
        assert_eq!(lazy.idle_peer_k, 0);
        assert_eq!(lazy.probe_strategy, ProbeStrategy::Parallel);
        assert_eq!(lazy.probe_interval, Duration::from_secs(10800));
        assert_eq!(lazy.warmup, Duration::from_secs(60));
        assert_eq!(lazy.measure, Duration::from_secs(8));
        assert_eq!(lazy.sleep_grace, Duration::from_secs(3));
        assert_eq!(lazy.panic_cooldown, Duration::from_secs(10));
        assert!(lazy.rendezvous_interval.is_zero());
        assert_eq!(
            lazy,
            serde_yaml::from_str(&serde_yaml::to_string(&lazy).unwrap()).unwrap()
        );

        let config = BraidConfig::from_yaml(&format!(
            "{OVERLAY}lazy: {{mode: asymmetric, probe_strategy: off, probe_interval: 0}}\n"
        ))
        .unwrap();
        assert_eq!(config.lazy.mode, LazyMode::Asymmetric);
        assert_eq!(config.lazy.probe_strategy, ProbeStrategy::Off);
    }

    #[test]
    fn rejects_invalid_lazy_configuration() {
        for invalid in [
            "mode: enabled",
            "probe_strategy: unknown",
            "top_k: 0",
            "top_k: 6",
            "idle_peer_k: 6",
            "always_on: [unknown]",
            "running_bonus_ms: -0.1",
            "running_bonus_ms: .inf",
            "running_bonus_ms: .nan",
            "warmup: 0, measure: 0",
            "warmup: -1",
            "warmup: 100ms",
            "warmup: 4294967295, measure: 1",
            "probe_interval: 0",
            "panic_duration: 0",
            "rendezvous_interval: 59s",
            "sleep_grace: 18446744073709551615h",
            "probe_stratgey: off",
        ] {
            assert!(
                BraidConfig::from_yaml(&format!("{OVERLAY}lazy: {{{invalid}}}\n")).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn ignored_memory_settings_preserve_channel_policy() {
        let config = BraidConfig::from_yaml(&format!(
            "{OVERLAY}lazy: {{go_mem_diet: true, go_gc: 37, go_mem_limit_mb: 48}}\n"
        ))
        .unwrap();
        assert_eq!(config.lazy.mode, LazyMode::Off);
        assert_eq!(config.lazy.go_gc, Some(37));
    }
}

/// Why a configuration edit was refused.
#[derive(Debug)]
pub enum EditError {
    /// The request is wrong: bad address, out-of-range value, failed validation.
    Invalid(String),
    /// The thing being edited is not in the file.
    NotFound(String),
    /// Reading or writing the file failed.
    Internal(anyhow::Error),
}

impl EditError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }
}

impl fmt::Display for EditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for EditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for EditError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<std::io::Error> for EditError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl From<serde_yaml::Error> for EditError {
    fn from(error: serde_yaml::Error) -> Self {
        Self::Invalid(format!("invalid YAML: {error}"))
    }
}

/// Partial exit-node settings. An explicit null listener disables local proxying.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExitNodeEdit {
    pub advertise: Option<bool>,
    pub use_node: Option<String>,
    pub clear_use_node: bool,
    pub mode: Option<ExitMode>,
    pub allow_lan: Option<bool>,
    pub exit_proxy_port: Option<u16>,
    #[serde(deserialize_with = "deserialize_listen_edit")]
    pub local_proxy_listen: Option<Option<SocketAddr>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfigEdit {
    pub enabled: Option<bool>,
    pub feed_url: Option<String>,
    pub channel: Option<crate::update::ReleaseChannel>,
    pub check_interval_hours: Option<u16>,
    pub download_kib_per_sec: Option<u32>,
    pub trusted_signers: Option<Vec<String>>,
    pub serve_port: Option<u16>,
}

impl From<UpdateConfig> for UpdateConfigEdit {
    fn from(config: UpdateConfig) -> Self {
        Self {
            enabled: Some(config.enabled),
            feed_url: Some(config.feed_url),
            channel: Some(config.channel),
            check_interval_hours: Some(config.check_interval_hours),
            download_kib_per_sec: Some(config.download_kib_per_sec),
            trusted_signers: Some(config.trusted_signers),
            serve_port: Some(config.serve_port),
        }
    }
}

fn deserialize_listen_edit<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<SocketAddr>>, D::Error> {
    Option::<SocketAddr>::deserialize(deserializer).map(Some)
}

impl ExitNodeEdit {
    pub(crate) fn apply(&self, config: &BraidConfig) -> Result<ExitNodeConfig, EditError> {
        if self.clear_use_node && self.use_node.is_some() {
            return Err(EditError::invalid("use_node and clear_use_node conflict"));
        }
        let current = &config.exit_node;
        let next = ExitNodeConfig {
            advertise: self.advertise.unwrap_or(current.advertise),
            use_node: if self.clear_use_node {
                None
            } else {
                self.use_node.clone().or_else(|| current.use_node.clone())
            },
            mode: self.mode.unwrap_or(current.mode),
            allow_lan: self.allow_lan.unwrap_or(current.allow_lan),
            exit_proxy_port: self.exit_proxy_port.unwrap_or(current.exit_proxy_port),
            local_proxy_listen: self
                .local_proxy_listen
                .unwrap_or(current.local_proxy_listen),
        };
        next.validate(config)
            .map_err(|error| EditError::invalid(error.to_string()))?;
        Ok(next)
    }
}

impl From<ExitNodeConfig> for ExitNodeEdit {
    fn from(config: ExitNodeConfig) -> Self {
        Self {
            advertise: Some(config.advertise),
            clear_use_node: config.use_node.is_none(),
            use_node: config.use_node,
            mode: Some(config.mode),
            allow_lan: Some(config.allow_lan),
            exit_proxy_port: Some(config.exit_proxy_port),
            local_proxy_listen: Some(config.local_proxy_listen),
        }
    }
}

/// Fields the settings page can change without rewriting the whole file.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayEdit {
    pub power_saving: Option<bool>,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub cidr: Option<Ipv4Net>,
    #[serde(default)]
    pub ip: Option<Ipv4Addr>,
    #[serde(default)]
    pub mtu: Option<u16>,
    #[serde(default)]
    pub hosts_sync: Option<bool>,
    #[serde(default)]
    pub split_dns: Option<bool>,
    #[serde(default)]
    pub sync_metadata: Option<bool>,
    #[serde(default)]
    pub sync_peers: Option<bool>,
}

/// One driver's settings as submitted by the panel; every field but `driver` is optional.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverEdit {
    pub stun_enabled: Option<bool>,
    pub stun_servers: Option<Vec<String>>,
    pub driver: DriverKind,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub listen: Option<SocketAddr>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub network_id: Option<String>,
    #[serde(default)]
    pub network_name: Option<String>,
    #[serde(default)]
    pub ip: Option<Ipv4Addr>,
    #[serde(default)]
    pub peers: Option<Vec<String>>,
}

impl Default for DriverEdit {
    fn default() -> Self {
        Self {
            driver: DriverKind::Direct,
            stun_enabled: None,
            stun_servers: None,
            enabled: None,
            listen: None,
            listen_port: None,
            network_id: None,
            network_name: None,
            ip: None,
            peers: None,
        }
    }
}

/// One peer's routing-related settings.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerEdit {
    #[serde(default)]
    pub ip: Option<Ipv4Addr>,
    #[serde(default)]
    pub static_direct: Option<Vec<SocketAddr>>,
    #[serde(default, deserialize_with = "deserialize_underlay_edit")]
    pub underlay: Option<BTreeMap<DriverKind, Vec<SocketAddr>>>,
}

/// The panel's `underlay` shape: a list of `{driver, addresses}` objects.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnderlayEntry {
    driver: DriverKind,
    addresses: Vec<SocketAddr>,
}

fn deserialize_underlay_edit<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BTreeMap<DriverKind, Vec<SocketAddr>>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Form {
        Entries(Vec<UnderlayEntry>),
        Map(BTreeMap<DriverKind, Vec<SocketAddr>>),
    }

    Ok(Some(match Form::deserialize(deserializer)? {
        Form::Entries(entries) => entries
            .into_iter()
            .map(|entry| (entry.driver, entry.addresses))
            .collect(),
        Form::Map(map) => map,
    }))
}

/// One peer's driver preference in `routing.prefer`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferEdit {
    pub peer: String,
    pub drivers: Vec<DriverKind>,
}

/// Fields of the `routing` block the panel can change.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingEdit {
    #[serde(default)]
    pub hysteresis: Option<f64>,
    #[serde(default)]
    pub dup_small_bytes: Option<usize>,
    #[serde(default)]
    pub dup_rate_limit_bytes_per_second: Option<u64>,
    #[serde(default)]
    pub dup_max_rtt_diff_ms: Option<u64>,
    #[serde(default)]
    pub prefer: Option<Vec<PreferEdit>>,
}

impl BraidConfig {
    pub fn apply_update_config_edit(
        path: &Path,
        edit: &UpdateConfigEdit,
    ) -> Result<Self, EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut config = Self::from_yaml(&text)?;
        if let Some(enabled) = edit.enabled {
            config.update.enabled = enabled;
        }
        if let Some(url) = &edit.feed_url { config.update.feed_url = url.trim().to_owned(); }
        if let Some(channel) = edit.channel { config.update.channel = channel; }
        if let Some(hours) = edit.check_interval_hours { config.update.check_interval_hours = hours; }
        if let Some(rate) = edit.download_kib_per_sec { config.update.download_kib_per_sec = rate; }
        if let Some(keys) = &edit.trusted_signers {
            config.update.trusted_signers.clone_from(keys);
        }
        if let Some(port) = edit.serve_port {
            config.update.serve_port = port;
        }
        config
            .update
            .trusted_keys()
            .map_err(|err| EditError::invalid(err.to_string()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        document["update"] = serde_yaml::to_value(&config.update)?;
        rewrite(path, &serde_yaml::to_string(&document)?)?;
        Ok(config)
    }

    pub fn apply_exit_node_edit(path: &Path, edit: &ExitNodeEdit) -> Result<Self, EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut config = Self::from_yaml(&text)?;
        config.exit_node = edit.apply(&config)?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        document["exit_node"] = serde_yaml::to_value(&config.exit_node)?;
        rewrite(path, &serde_yaml::to_string(&document)?)?;
        Ok(config)
    }

    /// Rewrite only the overlay block, then prove the result still loads.
    pub fn apply_overlay_edit(path: &Path, edit: &OverlayEdit) -> Result<(), EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        if let Some(node) = &edit.node {
            root.insert("node".into(), serde_yaml::Value::from(node.clone()));
        }
        let key = serde_yaml::Value::from("overlay");
        let overlay = root
            .entry(key)
            .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()))
            .as_mapping_mut()
            .context("overlay is not a mapping")?;
        // A partial edit keeps whatever the file already says for the fields it omits.
        let cidr = edit
            .cidr
            .or_else(|| current_overlay_cidr(overlay))
            .ok_or_else(|| EditError::invalid("overlay needs a CIDR"))?;
        let ip = edit
            .ip
            .or_else(|| current_overlay_ip(overlay))
            .ok_or_else(|| EditError::invalid("overlay needs an address"))?;
        if !cidr.contains(&ip) {
            return Err(EditError::invalid(format!(
                "overlay address {ip} is outside {cidr}"
            )));
        }
        overlay.insert("cidr".into(), serde_yaml::Value::from(cidr.to_string()));
        overlay.insert("ip".into(), serde_yaml::Value::from(ip.to_string()));
        if let Some(mtu) = edit.mtu {
            overlay.insert("mtu".into(), serde_yaml::Value::from(u64::from(mtu)));
        }
        if let Some(hosts_sync) = edit.hosts_sync {
            overlay.insert("hosts_sync".into(), serde_yaml::Value::from(hosts_sync));
        }
        if let Some(split_dns) = edit.split_dns {
            overlay.insert("split_dns".into(), serde_yaml::Value::from(split_dns));
        }
        if let Some(enabled) = edit.power_saving {
            let policy = BraidConfig::from_yaml(&text)?.lazy;
            if enabled != (policy.mode != LazyMode::Off) {
                let lazy = child_mapping(root, "lazy")?;
                let mode = if enabled {
                    // Leave implicit defaults intact when restoring an existing policy.
                    if lazy.is_empty() {
                        lazy.insert("top_k".into(), 1u64.into());
                    }
                    lazy.remove("resume_mode");
                    match policy.resume_mode {
                        Some(LazyMode::Asymmetric) => LazyMode::Asymmetric,
                        _ => LazyMode::Symmetric,
                    }
                } else {
                    if policy.mode == LazyMode::Asymmetric {
                        lazy.insert("resume_mode".into(), serde_yaml::to_value(policy.mode)?);
                    } else {
                        lazy.remove("resume_mode");
                    }
                    LazyMode::Off
                };
                lazy.insert("mode".into(), serde_yaml::to_value(mode)?);
            }
        }
        if edit.sync_metadata.is_some() || edit.sync_peers.is_some() {
            let mesh = child_mapping(root, "mesh")?;
            if let Some(sync_metadata) = edit.sync_metadata {
                mesh.insert(
                    "sync_metadata".into(),
                    serde_yaml::Value::from(sync_metadata),
                );
            }
            if let Some(sync_peers) = edit.sync_peers {
                mesh.insert("sync_peers".into(), serde_yaml::Value::from(sync_peers));
            }
        }
        let rendered = serde_yaml::to_string(&document)?;
        // Reject an edit that would leave peers outside the new network.
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Apply one driver's settings to the `drivers` block.
    pub fn apply_driver_edit(path: &Path, edit: &DriverEdit) -> Result<(), EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let drivers = child_mapping(root, "drivers")?;
        let entry = child_mapping(drivers, edit.driver.as_str())?;
        if let Some(enabled) = edit.enabled {
            entry.insert("enabled".into(), serde_yaml::Value::from(enabled));
        }
        match edit.driver {
            DriverKind::Direct => {
                if let Some(enabled) = edit.stun_enabled {
                    entry.insert("stun_enabled".into(), enabled.into());
                }
                if let Some(servers) = &edit.stun_servers {
                    entry.remove("stun");
                    entry.insert("stun_servers".into(), string_sequence(servers));
                }
                if let Some(listen) = edit.listen {
                    entry.insert("listen".into(), serde_yaml::Value::from(listen.to_string()));
                }
            }
            DriverKind::Easytier => {
                if let Some(network_name) = &edit.network_name {
                    entry.insert(
                        "network_name".into(),
                        serde_yaml::Value::from(network_name.clone()),
                    );
                }
                if let Some(ip) = edit.ip {
                    entry.insert("ip".into(), serde_yaml::Value::from(ip.to_string()));
                }
                if let Some(peers) = &edit.peers {
                    entry.insert("peers".into(), string_sequence(peers));
                }
            }
            DriverKind::Vnt => {
                if let Some(ip) = edit.ip {
                    entry.insert("ip".into(), serde_yaml::Value::from(ip.to_string()));
                }
            }
            DriverKind::Zerotier => {
                if let Some(network_id) = &edit.network_id {
                    if !network_id.is_empty() && !valid_network_id(network_id) {
                        return Err(EditError::invalid(
                            "ZeroTier 网络 ID 应为非零的 16 位十六进制数",
                        ));
                    }
                    if edit.enabled.is_none() {
                        entry.insert("enabled".into(), (!network_id.is_empty()).into());
                    }
                    entry.insert(
                        "network_id".into(),
                        serde_yaml::Value::from(network_id.clone()),
                    );
                }
            }
            DriverKind::Tailscale | DriverKind::Netbird => {}
        }
        if edit.driver != DriverKind::Direct {
            if let Some(port) = edit.listen_port {
                entry.insert(
                    "listen_port".into(),
                    serde_yaml::Value::from(u64::from(port)),
                );
            }
        }
        let rendered = serde_yaml::to_string(&document)?;
        let updated = BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        // The embedded ZeroTier engine uses this port in the virtual UDP
        // datagram. Its outer UDP socket independently requests a free port.
        // Keep older profiles editable so the user can disable a broken channel.
        let zt = &updated.drivers.zerotier.process;
        if edit.driver == DriverKind::Zerotier && zt.enabled && zt.listen_port == 0 {
            return Err(EditError::invalid(
                "ZeroTier 网络内 UDP 端口须为 1–65535 之间的整数",
            ));
        }
        rewrite(path, &rendered)
    }

    /// Apply the editable half of the `routing` block.
    pub fn apply_routing_edit(path: &Path, edit: &RoutingEdit) -> Result<(), EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let routing = child_mapping(root, "routing")?;
        if let Some(hysteresis) = edit.hysteresis {
            routing.insert("hysteresis".into(), serde_yaml::Value::from(hysteresis));
        }
        if let Some(bytes) = edit.dup_small_bytes {
            routing.insert(
                "dup_small_bytes".into(),
                serde_yaml::Value::from(bytes as u64),
            );
        }
        if let Some(rate) = edit.dup_rate_limit_bytes_per_second {
            routing.insert(
                "dup_rate_limit_bytes_per_sec".into(),
                serde_yaml::Value::from(rate),
            );
        }
        if let Some(diff) = edit.dup_max_rtt_diff_ms {
            routing.insert("dup_max_rtt_diff_ms".into(), serde_yaml::Value::from(diff));
        }
        if let Some(prefer) = &edit.prefer {
            let key = serde_yaml::Value::from("prefer");
            if prefer.is_empty() {
                routing.remove(&key);
            } else {
                let mut mapping = serde_yaml::Mapping::new();
                for entry in prefer {
                    let drivers = entry
                        .drivers
                        .iter()
                        .map(|driver| serde_yaml::Value::from(driver.to_string()))
                        .collect();
                    mapping.insert(
                        serde_yaml::Value::from(entry.peer.clone()),
                        serde_yaml::Value::Sequence(drivers),
                    );
                }
                routing.insert(key, serde_yaml::Value::Mapping(mapping));
            }
        }
        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Replace one existing peer's addresses, keeping the rest of the file as written.
    pub fn apply_peer_edit(path: &Path, name: &str, edit: &PeerEdit) -> Result<(), EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let peers = peers_mapping(root)?;
        let entry = peers
            .get_mut(serde_yaml::Value::from(name))
            .and_then(serde_yaml::Value::as_mapping_mut)
            .ok_or_else(|| EditError::not_found(format!("unknown peer {name}")))?;
        if let Some(ip) = edit.ip {
            entry.insert("ip".into(), serde_yaml::Value::from(ip.to_string()));
        }
        if let Some(static_direct) = &edit.static_direct {
            let addresses = static_direct
                .iter()
                .map(|address| serde_yaml::Value::from(address.to_string()))
                .collect();
            entry.insert(
                "static_direct".into(),
                serde_yaml::Value::Sequence(addresses),
            );
        }
        if let Some(underlay) = &edit.underlay {
            let mut mapping = serde_yaml::Mapping::new();
            for (driver, addresses) in underlay {
                let addresses = addresses
                    .iter()
                    .map(|address| serde_yaml::Value::from(address.to_string()))
                    .collect();
                mapping.insert(
                    serde_yaml::Value::from(driver.to_string()),
                    serde_yaml::Value::Sequence(addresses),
                );
            }
            entry.insert("underlay".into(), serde_yaml::Value::Mapping(mapping));
        }
        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Remove a peer and any routing preference naming it. `Ok(false)` means it was absent.
    pub fn remove_peer(path: &Path, name: &str) -> Result<bool, EditError> {
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let peer_key = serde_yaml::Value::from(name);
        let removed = root
            .get_mut(serde_yaml::Value::from("peers"))
            .and_then(serde_yaml::Value::as_mapping_mut)
            .and_then(|peers| peers.remove(&peer_key))
            .is_some();
        if !removed {
            return Ok(false);
        }
        // A stale mailbox would otherwise block startup and future pairings.
        if let Some(direct) = root
            .get_mut("drivers")
            .and_then(|v| v.get_mut("direct"))
            .and_then(serde_yaml::Value::as_mapping_mut)
        {
            if direct
                .get("derp")
                .and_then(|r| r.get("peer"))
                .and_then(|v| v.as_str())
                == Some(name)
            {
                direct.remove("derp");
            }
            if let Some(list) = direct
                .get_mut("derp_peers")
                .and_then(|v| v.as_sequence_mut())
            {
                list.retain(|r| r.get("peer").and_then(|v| v.as_str()) != Some(name));
            }
        }
        if let Some(prefer) = root
            .get_mut(serde_yaml::Value::from("routing"))
            .and_then(serde_yaml::Value::as_mapping_mut)
            .and_then(|routing| routing.get_mut(serde_yaml::Value::from("prefer")))
            .and_then(serde_yaml::Value::as_mapping_mut)
        {
            prefer.remove(&peer_key);
        }
        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)?;
        Ok(true)
    }

    /// Persist a node's note, tags, and LWW timestamp into `braid.yaml` (either local node or a peer).
    pub fn apply_node_meta(
        path: &Path,
        name: &str,
        note: Option<&str>,
        tags: &[String],
        updated_ms: u64,
    ) -> Result<(), EditError> {
        let (clean_note, clean_tags) = crate::sync::normalize_meta(note, tags)
            .map_err(|e| EditError::invalid(e.to_string()))?;
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let local_name = root
            .get(serde_yaml::Value::from("node"))
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let target = if local_name == name {
            root
        } else {
            let peers = peers_mapping(root)?;
            peers
                .get_mut(serde_yaml::Value::from(name))
                .and_then(serde_yaml::Value::as_mapping_mut)
                .ok_or_else(|| EditError::not_found(format!("unknown node {name}")))?
        };
        // The panel may finish persisting an earlier response after a newer edit.
        // Equal timestamps are resolved by the engine using signer IDs.
        if target
            .get("meta_updated_ms")
            .and_then(serde_yaml::Value::as_u64)
            .is_some_and(|saved| saved > updated_ms)
        {
            return Ok(());
        }
        write_meta_fields(target, clean_note.as_deref(), &clean_tags, updated_ms);
        let rendered = serde_yaml::to_string(&document)?;
        if rendered == text {
            return Ok(());
        }
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Persist a peer received via encrypted mesh sync (adding it if new, or merging endpoints/meta).
    pub fn upsert_synced_peer(path: &Path, record: &SignedPeer) -> Result<bool, EditError> {
        // Defense in depth: a compromised peer may sign a record with many
        // endpoints. Never let it grow the YAML or install bogus bypasses.
        fn allowed(addr: &SocketAddr, overlay: Ipv4Net) -> bool {
            if addr.port() == 0 {
                return false;
            }
            let v4 = match addr.ip() {
                IpAddr::V4(ip) => ip,
                IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                    Some(ip) => ip,
                    None => return !ip.is_unspecified() && !ip.is_multicast(),
                },
            };
            !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !overlay.contains(&v4)
        }
        type Underlay = BTreeMap<DriverKind, Vec<SocketAddr>>;
        fn merge_underlay(saved: &Underlay, incoming: &Underlay, overlay: Ipv4Net) -> Underlay {
            fn endpoints(map: &Underlay) -> impl Iterator<Item = (DriverKind, SocketAddr)> + '_ {
                map.iter()
                    .flat_map(|(&driver, addrs)| addrs.iter().map(move |&addr| (driver, addr)))
            }

            // Reserve one address per driver before spending the remaining
            // slots on alternatives. Saved endpoints win within each pass.
            let mut merged = Underlay::new();
            let mut remaining = MAX_SYNCED_UNDERLAY;
            for first_only in [true, false] {
                let announced = endpoints(incoming).filter(|(_, addr)| allowed(addr, overlay));
                for (driver, addr) in endpoints(saved).chain(announced) {
                    if remaining == 0 {
                        return merged;
                    }
                    let list = merged.entry(driver).or_default();
                    if (first_only && !list.is_empty()) || list.contains(&addr) {
                        continue;
                    }
                    list.push(addr);
                    remaining -= 1;
                }
            }
            merged
        }
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let current = BraidConfig::from_yaml(&text)
            .map_err(|error| EditError::invalid(format!("invalid config: {error:#}")))?;
        let (peer_key, _) = record
            .verify()
            .map_err(|error| EditError::invalid(error.to_string()))?;
        if record.name.eq_ignore_ascii_case(&current.node)
            || record.ip == current.overlay.ip
            || !current.overlay.cidr.contains(&record.ip)
        {
            return Ok(false);
        }

        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let peers = child_mapping(root, "peers")?;

        if let Some((existing_name, existing_cfg)) = current
            .peers
            .iter()
            .find(|(_, peer)| peer.pubkey == peer_key)
        {
            // Existing peer by pubkey: merge endpoints & newer metadata, never alter overlay IP.
            let entry = peers
                .get_mut(serde_yaml::Value::from(existing_name.as_str()))
                .and_then(serde_yaml::Value::as_mapping_mut)
                .ok_or_else(|| EditError::not_found(format!("unknown peer {existing_name}")))?;
            let mut changed = false;
            {
                let mut merged = existing_cfg.static_direct.clone();
                let mut static_changed = false;
                if merged.len() > MAX_SYNCED_STATIC_DIRECT {
                    merged.truncate(MAX_SYNCED_STATIC_DIRECT);
                    static_changed = true;
                }
                for addr in &record.static_direct {
                    if merged.len() >= MAX_SYNCED_STATIC_DIRECT {
                        break;
                    }
                    if allowed(addr, current.overlay.cidr) && !merged.contains(addr) {
                        merged.push(*addr);
                        static_changed = true;
                    }
                }
                if static_changed {
                    changed = true;
                    let seq = merged
                        .iter()
                        .map(|addr| serde_yaml::Value::from(addr.to_string()))
                        .collect();
                    entry.insert("static_direct".into(), serde_yaml::Value::Sequence(seq));
                }
            }
            let merged = merge_underlay(
                &existing_cfg.underlay,
                &record.underlay,
                current.overlay.cidr,
            );
            if merged != existing_cfg.underlay {
                entry.insert("underlay".into(), serde_yaml::to_value(merged)?);
                changed = true;
            }
            if current.mesh.sync_metadata && record.updated_ms > existing_cfg.meta_updated_ms {
                let note = record.note_option();
                write_meta_fields(entry, note.as_deref(), &record.tags, record.updated_ms);
                changed = true;
            }
            if !changed {
                return Ok(false);
            }
        } else {
            // New peer: refuse any name or IP collision with existing peers.
            if current.peers.contains_key(&record.name)
                || current.peers.values().any(|peer| peer.ip == record.ip)
            {
                return Ok(false);
            }
            let mut entry = serde_yaml::Mapping::new();
            entry.insert("ip".into(), serde_yaml::Value::from(record.ip.to_string()));
            entry.insert(
                "pubkey".into(),
                serde_yaml::Value::from(format_public_key(&peer_key)),
            );
            if !record.static_direct.is_empty() {
                let mut addresses = Vec::new();
                for addr in &record.static_direct {
                    if addresses.len() >= MAX_SYNCED_STATIC_DIRECT {
                        break;
                    }
                    if allowed(addr, current.overlay.cidr) && !addresses.contains(addr) {
                        addresses.push(*addr);
                    }
                }
                if !addresses.is_empty() {
                    entry.insert(
                        "static_direct".into(),
                        serde_yaml::Value::Sequence(
                            addresses
                                .iter()
                                .map(|a| serde_yaml::Value::from(a.to_string()))
                                .collect(),
                        ),
                    );
                }
            }
            let underlay = merge_underlay(&Underlay::new(), &record.underlay, current.overlay.cidr);
            if !underlay.is_empty() {
                entry.insert("underlay".into(), serde_yaml::to_value(underlay)?);
            }
            if current.mesh.sync_metadata && record.updated_ms > 0 {
                let note = record.note_option();
                write_meta_fields(&mut entry, note.as_deref(), &record.tags, record.updated_ms);
            }
            peers.insert(
                serde_yaml::Value::from(record.name.clone()),
                serde_yaml::Value::Mapping(entry),
            );
        }

        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)?;
        Ok(true)
    }

    /// Record where a driver's credential lives so the engine reads it on the next start.
    pub fn set_credential_file(
        path: &Path,
        driver: DriverKind,
        relative: &str,
    ) -> Result<(), EditError> {
        Self::link_credential(path, driver, Some(relative), false)
    }

    pub(crate) fn link_credential(
        path: &Path,
        driver: DriverKind,
        relative: Option<&str>,
        activate: bool,
    ) -> Result<(), EditError> {
        let field = DriversConfig::credential_field(driver).ok_or_else(|| {
            EditError::invalid(format!("{driver} does not take a credential file"))
        })?;
        let _guard = config_edit_lock();
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
        let root = document
            .as_mapping_mut()
            .context("configuration is not a mapping")?;
        let drivers = child_mapping(root, "drivers")?;
        let entry = child_mapping(drivers, driver.as_str())?;
        if let Some(relative) = relative {
            entry.insert(field.into(), relative.into());
        }
        if activate {
            entry.insert("enabled".into(), true.into());
        }
        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Path a credential is stored at, plus whether that path is the default.
    pub fn credential_path(&self, base: &Path, driver: DriverKind) -> Result<PathBuf> {
        let configured = match driver {
            DriverKind::Tailscale => self.drivers.tailscale.auth_key_file.clone(),
            DriverKind::Netbird => self.drivers.netbird.setup_key_file.clone(),
            DriverKind::Easytier => self.drivers.easytier.secret_file.clone(),
            DriverKind::Vnt => self.drivers.vnt.token_file.clone(),
            DriverKind::Zerotier | DriverKind::Direct => {
                anyhow::bail!("{driver} does not take a credential file")
            }
        };
        Ok(base.join(
            configured.unwrap_or_else(|| PathBuf::from("secrets").join(format!("{driver}.key"))),
        ))
    }
}

fn child_mapping<'a>(
    mapping: &'a mut serde_yaml::Mapping,
    key: &str,
) -> Result<&'a mut serde_yaml::Mapping, EditError> {
    let key = serde_yaml::Value::from(key);
    if !mapping.contains_key(&key) {
        mapping.insert(key.clone(), serde_yaml::Value::Mapping(Default::default()));
    }
    mapping
        .get_mut(&key)
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| EditError::invalid(format!("{key:?} is not a mapping")))
}

fn peers_mapping(root: &mut serde_yaml::Mapping) -> Result<&mut serde_yaml::Mapping, EditError> {
    root.get_mut(serde_yaml::Value::from("peers"))
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| EditError::not_found("no peers are configured"))
}

fn write_meta_fields(
    mapping: &mut serde_yaml::Mapping,
    note: Option<&str>,
    tags: &[String],
    updated_ms: u64,
) {
    let note_key = serde_yaml::Value::from("note");
    if let Some(text) = note {
        mapping.insert(note_key, serde_yaml::Value::from(text.to_owned()));
    } else {
        mapping.remove(&note_key);
    }
    let tags_key = serde_yaml::Value::from("tags");
    if tags.is_empty() {
        mapping.remove(&tags_key);
    } else {
        mapping.insert(tags_key, string_sequence(tags));
    }
    let ts_key = serde_yaml::Value::from("meta_updated_ms");
    if updated_ms > 0 {
        mapping.insert(ts_key, serde_yaml::Value::from(updated_ms));
    } else {
        mapping.remove(&ts_key);
    }
}

fn string_sequence(values: &[String]) -> serde_yaml::Value {
    serde_yaml::Value::Sequence(
        values
            .iter()
            .map(|value| serde_yaml::Value::from(value.as_str()))
            .collect(),
    )
}

fn current_overlay_cidr(overlay: &serde_yaml::Mapping) -> Option<Ipv4Net> {
    overlay
        .get(serde_yaml::Value::from("cidr"))
        .and_then(serde_yaml::Value::as_str)
        .and_then(|value| value.parse().ok())
}

fn current_overlay_ip(overlay: &serde_yaml::Mapping) -> Option<Ipv4Addr> {
    overlay
        .get(serde_yaml::Value::from("ip"))
        .and_then(serde_yaml::Value::as_str)
        .and_then(|value| value.parse().ok())
}

/// Replace the file atomically, leaving it readable only by its owner.
pub(crate) fn rewrite(path: &Path, text: &str) -> Result<(), EditError> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write;
    file.write_all(text.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    file.as_file()
        .sync_all()
        .with_context(|| format!("sync {}", path.display()))?;
    file.persist(path)
        .map_err(|error| EditError::Internal(error.error.into()))?;
    Ok(())
}
