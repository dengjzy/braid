//! Typed YAML configuration for the Braid daemon.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use ipnet::Ipv4Net;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::identity::{format_public_key, parse_public_key};
use crate::sync::{validate_meta_fields, SignedPeer};

pub const DEFAULT_LISTEN_PORT: u16 = 7733;
pub const DEFAULT_MTU: u16 = 1200;
pub const DEFAULT_EXIT_PROXY_PORT: u16 = 7736;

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
    pub exit_node: ExitNodeConfig,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerConfig>,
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
        let config: Self = serde_yaml::from_str(yaml).context("parse configuration")?;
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
        self.exit_node.validate(self)?;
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

    pub fn private_key_path(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(
            self.private_key
                .as_deref()
                .unwrap_or(Path::new("identity.key")),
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
        match self {
            Self::Direct => "braid",
            Self::Tailscale => "braid-ts",
            Self::Netbird => "braid-nb",
            Self::Easytier => "braid-et",
            Self::Vnt => "braid-vnt",
            Self::Zerotier => "braid-zt",
        }
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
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

impl DriversConfig {
    pub fn sidecars(&self) -> impl Iterator<Item = (DriverKind, &SidecarOptions)> {
        self.sidecar_options()
            .into_iter()
            .filter(|(_, options)| options.enabled)
    }

    /// Every sidecar, enabled or not, so the panel can show a disabled driver too.
    pub fn all_sidecars(&self) -> impl Iterator<Item = (DriverKind, &SidecarOptions)> {
        self.sidecar_options().into_iter()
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
            .sidecar_options()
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

    fn sidecar_options(&self) -> [(DriverKind, &SidecarOptions); 5] {
        [
            (DriverKind::Tailscale, &self.tailscale.process),
            (DriverKind::Netbird, &self.netbird.process),
            (DriverKind::Easytier, &self.easytier.process),
            (DriverKind::Vnt, &self.vnt.process),
            (DriverKind::Zerotier, &self.zerotier.process),
        ]
    }

    /// Resolve credentials in the core and send their values over the control socket.
    pub fn driver_options(&self, kind: DriverKind, base_dir: &Path) -> Result<Map<String, Value>> {
        let mut json = self.public_options(kind);
        let (credential, file) = match kind {
            DriverKind::Direct | DriverKind::Zerotier => return Ok(json),
            DriverKind::Tailscale => ("auth_key", self.tailscale.auth_key_file.as_ref()),
            DriverKind::Netbird => ("setup_key", self.netbird.setup_key_file.as_ref()),
            DriverKind::Easytier => ("secret", self.easytier.secret_file.as_ref()),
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
    pub enabled: bool,
    pub listen: SocketAddr,
}

impl Default for DirectConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), DEFAULT_LISTEN_PORT),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SidecarOptions {
    pub enabled: bool,
    pub binary: Option<PathBuf>,
    pub sha256: Option<String>,
    pub listen_port: u16,
    pub driver_config: Map<String, Value>,
}

impl Default for SidecarOptions {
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
    pub process: SidecarOptions,
    pub auth_key_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct NetbirdConfig {
    #[serde(flatten)]
    pub process: SidecarOptions,
    pub setup_key_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct EasytierConfig {
    #[serde(flatten)]
    pub process: SidecarOptions,
    pub network_name: Option<String>,
    pub secret_file: Option<PathBuf>,
    pub ip: Option<Ipv4Addr>,
    pub peers: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VntConfig {
    #[serde(flatten)]
    pub process: SidecarOptions,
    pub token_file: Option<PathBuf>,
    pub ip: Option<Ipv4Addr>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ZerotierConfig {
    #[serde(flatten)]
    pub process: SidecarOptions,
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
        let (kind, process) = config.drivers.sidecars().next().unwrap();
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

        // Disabled sidecars stay visible to the panel but are not started.
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(config.drivers.all_sidecars().count(), 5);
        assert_eq!(config.drivers.sidecars().count(), 0);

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
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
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
        write_meta_fields(target, clean_note.as_deref(), &clean_tags, updated_ms);
        let rendered = serde_yaml::to_string(&document)?;
        BraidConfig::from_yaml(&rendered).map_err(|error| {
            EditError::invalid(format!("edited configuration is invalid: {error:#}"))
        })?;
        rewrite(path, &rendered)
    }

    /// Persist a peer received via encrypted mesh sync (adding it if new, or merging endpoints/meta).
    pub fn upsert_synced_peer(path: &Path, record: &SignedPeer) -> Result<bool, EditError> {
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
            if !record.static_direct.is_empty() {
                let mut merged = existing_cfg.static_direct.clone();
                for addr in &record.static_direct {
                    if !merged.contains(addr) {
                        merged.push(*addr);
                        changed = true;
                    }
                }
                if changed {
                    let seq = merged
                        .iter()
                        .map(|addr| serde_yaml::Value::from(addr.to_string()))
                        .collect();
                    entry.insert("static_direct".into(), serde_yaml::Value::Sequence(seq));
                }
            }
            if !record.underlay.is_empty() {
                let mut merged = existing_cfg.underlay.clone();
                let mut underlay_changed = false;
                for (&driver, addrs) in &record.underlay {
                    let list = merged.entry(driver).or_default();
                    for addr in addrs {
                        if !list.contains(addr) {
                            list.push(*addr);
                            underlay_changed = true;
                        }
                    }
                }
                if underlay_changed {
                    changed = true;
                    let mut map = serde_yaml::Mapping::new();
                    for (driver, addrs) in merged {
                        map.insert(
                            serde_yaml::Value::from(driver.to_string()),
                            serde_yaml::Value::Sequence(
                                addrs
                                    .iter()
                                    .map(|a| serde_yaml::Value::from(a.to_string()))
                                    .collect(),
                            ),
                        );
                    }
                    entry.insert("underlay".into(), serde_yaml::Value::Mapping(map));
                }
            }
            if record.updated_ms > existing_cfg.meta_updated_ms {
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
                entry.insert(
                    "static_direct".into(),
                    serde_yaml::Value::Sequence(
                        record
                            .static_direct
                            .iter()
                            .map(|a| serde_yaml::Value::from(a.to_string()))
                            .collect(),
                    ),
                );
            }
            if !record.underlay.is_empty() {
                let mut map = serde_yaml::Mapping::new();
                for (driver, addrs) in &record.underlay {
                    if !addrs.is_empty() {
                        map.insert(
                            serde_yaml::Value::from(driver.to_string()),
                            serde_yaml::Value::Sequence(
                                addrs
                                    .iter()
                                    .map(|a| serde_yaml::Value::from(a.to_string()))
                                    .collect(),
                            ),
                        );
                    }
                }
                if !map.is_empty() {
                    entry.insert("underlay".into(), serde_yaml::Value::Mapping(map));
                }
            }
            let note = record.note_option();
            write_meta_fields(&mut entry, note.as_deref(), &record.tags, record.updated_ms);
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
        entry.insert(
            serde_yaml::Value::from(field),
            serde_yaml::Value::from(relative.to_owned()),
        );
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
