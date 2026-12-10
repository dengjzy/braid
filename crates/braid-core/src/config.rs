//! Typed YAML configuration for the Braid daemon.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use ipnet::Ipv4Net;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::identity::parse_public_key;

pub const DEFAULT_LISTEN_PORT: u16 = 7733;
pub const DEFAULT_MTU: u16 = 1200;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BraidConfig {
    pub node: String,
    #[serde(default, alias = "identity_file", alias = "identity_key")]
    pub private_key: Option<PathBuf>,
    pub overlay: OverlayConfig,
    #[serde(default)]
    pub drivers: DriversConfig,
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub peers: BTreeMap<String, PeerConfig>,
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

fn valid_node_name(name: &str) -> bool {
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
        let mut json = self
            .sidecar_options()
            .into_iter()
            .find(|(driver, _)| *driver == kind)
            .map(|(_, options)| options.driver_config.clone())
            .unwrap_or_default();
        let (credential, file) = match kind {
            DriverKind::Direct => return Ok(json),
            DriverKind::Tailscale => ("auth_key", self.tailscale.auth_key_file.as_ref()),
            DriverKind::Netbird => ("setup_key", self.netbird.setup_key_file.as_ref()),
            DriverKind::Easytier => {
                if let Some(network_name) = &self.easytier.network_name {
                    json.insert("network_name".into(), Value::from(network_name.clone()));
                }
                if let Some(ip) = self.easytier.ip {
                    json.insert("ip".into(), Value::from(ip.to_string()));
                }
                if !self.easytier.peers.is_empty() {
                    json.insert("peers".into(), serde_json::to_value(&self.easytier.peers)?);
                }
                ("secret", self.easytier.secret_file.as_ref())
            }
            DriverKind::Vnt => {
                if let Some(ip) = self.vnt.ip {
                    json.insert("ip".into(), Value::from(ip.to_string()));
                }
                ("token", self.vnt.token_file.as_ref())
            }
            DriverKind::Zerotier => {
                if let Some(network_id) = &self.zerotier.network_id {
                    json.insert("network_id".into(), Value::from(network_id.clone()));
                }
                return Ok(json);
            }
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
    #[serde(alias = "dup_rate_limit", deserialize_with = "parse_byte_rate")]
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

/// Fields the settings page can change without rewriting the whole file.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayEdit {
    pub node: Option<String>,
    pub cidr: Option<Ipv4Net>,
    pub ip: Option<Ipv4Addr>,
    pub mtu: Option<u16>,
    pub hosts_sync: Option<bool>,
}

impl BraidConfig {
    /// Rewrite only the overlay block, then prove the result still loads.
    pub fn apply_overlay_edit(path: &Path, edit: &OverlayEdit) -> Result<()> {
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
            .context("overlay needs a CIDR")?;
        let ip = edit
            .ip
            .or_else(|| current_overlay_ip(overlay))
            .context("overlay needs an address")?;
        anyhow::ensure!(cidr.contains(&ip), "overlay address {ip} is outside {cidr}");
        overlay.insert("cidr".into(), serde_yaml::Value::from(cidr.to_string()));
        overlay.insert("ip".into(), serde_yaml::Value::from(ip.to_string()));
        if let Some(mtu) = edit.mtu {
            overlay.insert("mtu".into(), serde_yaml::Value::from(mtu));
        }
        if let Some(hosts_sync) = edit.hosts_sync {
            overlay.insert("hosts_sync".into(), serde_yaml::Value::from(hosts_sync));
        }
        let rendered = serde_yaml::to_string(&document)?;
        // Reject an edit that would leave peers outside the new network.
        BraidConfig::from_yaml(&rendered).context("edited configuration is invalid")?;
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

fn rewrite(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
