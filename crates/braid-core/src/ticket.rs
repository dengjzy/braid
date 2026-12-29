//! Copy-paste tickets that add a node to another node's peer list.
//!
//! There is no control server yet, so joining is a two-step exchange: the new node
//! consumes a ticket from an existing node and prints the reply that node consumes
//! in turn. A ticket carries only public material: name, overlay address, public
//! key and the addresses the peer can reach it on.

use crate::config::{BraidConfig, DriverKind};
use crate::engine::{canonical_direct, MAX_PATHS_PER_PEER};
use crate::identity::{parse_public_key, Identity};
use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

const PREFIX: &str = "braid1:";
pub const TICKET_VERSION: u8 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Ticket {
    pub version: u8,
    pub node: String,
    pub overlay_ip: Ipv4Addr,
    pub public_key: String,
    #[serde(default)]
    pub direct: Vec<SocketAddr>,
}

impl Ticket {
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("ticket serializes");
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    pub fn decode(text: &str) -> Result<Self> {
        let body = text
            .trim()
            .strip_prefix(PREFIX)
            .context("ticket must start with braid1:")?;
        let bytes = URL_SAFE_NO_PAD
            .decode(body)
            .context("ticket is not valid base64")?;
        let ticket: Self = serde_json::from_slice(&bytes).context("ticket is not valid JSON")?;
        ticket.validate()?;
        Ok(ticket)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == TICKET_VERSION,
            "ticket version {} is not supported",
            self.version
        );
        ensure!(
            crate::config::valid_node_name(&self.node),
            "ticket has an invalid node name {:?}",
            self.node
        );
        parse_public_key(&self.public_key).context("ticket has an invalid public key")?;
        Ok(())
    }

    /// Build the ticket an existing node hands to a new one.
    pub fn of(config: &BraidConfig, public_key: String, direct: Vec<SocketAddr>) -> Self {
        Self {
            version: TICKET_VERSION,
            node: config.node.clone(),
            overlay_ip: config.overlay.ip,
            public_key,
            direct,
        }
    }
}

// A new node may not have a key yet. An existing key must be readable and distinct
// even if the ticket predates a local rename or overlay address change.
fn check_identity(path: &Path, config: &BraidConfig, ticket: &Ticket) -> Result<()> {
    let key = config.private_key_path(path.parent().context("missing config directory")?);
    if key.try_exists()? {
        ensure!(
            Identity::load(key)?.public_key() != parse_public_key(&ticket.public_key)?,
            "ticket uses this node's public key"
        );
    }
    Ok(())
}

fn merge_direct(existing: &[SocketAddr], incoming: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut seen = HashSet::new();
    existing
        .iter()
        .chain(incoming)
        .copied()
        .filter(|addr| seen.insert(canonical_direct(*addr)))
        .collect()
}

/// Also count enabled underlay paths and, for hot joins, dynamically learned links.
pub(crate) fn check_capacity<'a>(
    config: &BraidConfig,
    ticket: &Ticket,
    live: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let peer = config.peers.get(&ticket.node);
    let direct = merge_direct(
        peer.map_or(&[], |p| p.static_direct.as_slice()),
        &ticket.direct,
    );
    let mut paths: HashSet<String> = live.into_iter().map(str::to_owned).collect();
    if config.drivers.direct.enabled {
        paths.extend(
            direct
                .iter()
                .map(|a| format!("direct/{}", canonical_direct(*a))),
        );
    }
    if let Some(peer) = peer {
        for (&driver, addrs) in &peer.underlay {
            if driver == DriverKind::Direct && config.drivers.direct.enabled {
                paths.extend(
                    addrs
                        .iter()
                        .map(|a| format!("direct/{}", canonical_direct(*a))),
                );
            } else if config.drivers.enabled_libraries().any(|(kind, _)| kind == driver) {
                paths.extend(addrs.iter().map(|a| format!("{driver}/{a}")));
            }
        }
    }
    ensure!(
        direct.len() <= MAX_PATHS_PER_PEER && paths.len() <= MAX_PATHS_PER_PEER,
        "peer path limit is {MAX_PATHS_PER_PEER}; remove stale addresses or use a ticket with fewer endpoints"
    );
    Ok(())
}

/// Add a peer or merge direct addresses into an existing peer without changing its identity.
pub fn merge_peer(path: &Path, ticket: &Ticket) -> Result<()> {
    let _guard = crate::config::config_edit_lock();
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let config = BraidConfig::from_yaml(&text)?;
    ensure!(!config.is_managed_network(), "受管网络请通过成员管理批准设备");
    validate_local(&config, ticket)?;
    // Recheck under the edit lock, even if the caller already previewed the ticket.
    check_conflict(&config, ticket)?;
    check_identity(path, &config, ticket)?;
    let existing = config.peers.get(&ticket.node);
    let direct = merge_direct(
        existing.map_or(&[], |p| p.static_direct.as_slice()),
        &ticket.direct,
    );
    if existing.is_some_and(|peer| peer.static_direct == direct) {
        return Ok(());
    }

    let mut document: serde_yaml::Value = serde_yaml::from_str(&text)?;
    let root = document
        .as_mapping_mut()
        .context("configuration is not a mapping")?;
    let peers_key = serde_yaml::Value::from("peers");
    if !root.contains_key(&peers_key) {
        root.insert(
            peers_key.clone(),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }
    let peers = root
        .get_mut(&peers_key)
        .and_then(serde_yaml::Value::as_mapping_mut)
        .context("peers is not a mapping")?;

    let entry = peers
        .entry(serde_yaml::Value::from(ticket.node.clone()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()))
        .as_mapping_mut()
        .context("peer is not a mapping")?;
    entry.insert(
        "ip".into(),
        serde_yaml::Value::from(ticket.overlay_ip.to_string()),
    );
    entry.insert(
        "pubkey".into(),
        serde_yaml::Value::from(ticket.public_key.clone()),
    );
    if !direct.is_empty() {
        let addresses = direct
            .iter()
            .map(|addr| serde_yaml::Value::from(addr.to_string()))
            .collect::<Vec<_>>();
        entry.insert(
            "static_direct".into(),
            serde_yaml::Value::Sequence(addresses),
        );
    }

    let rendered = serde_yaml::to_string(&document)?;
    // Write only after the result parses, so a bad ticket cannot corrupt the config.
    BraidConfig::from_yaml(&rendered).context("merged configuration is invalid")?;
    crate::config::rewrite(path, &rendered).map_err(Into::into)
}

/// Write a fresh single-peer configuration, used by the first node a ticket reaches.
pub fn bootstrap(
    path: &Path,
    ticket: &Ticket,
    node: &str,
    overlay_ip: Ipv4Addr,
    listen: SocketAddr,
) -> Result<()> {
    ensure!(!path.exists(), "{} already exists", path.display());
    ensure!(
        crate::config::valid_node_name(node),
        "invalid node name {node:?}"
    );
    ensure!(
        crate::config::valid_node_name(&ticket.node),
        "ticket has an invalid node name {:?}",
        ticket.node
    );
    ensure!(node != ticket.node, "node name collides with the ticket");
    let direct = if ticket.direct.is_empty() {
        String::new()
    } else {
        let list = merge_direct(&[], &ticket.direct)
            .iter()
            .map(|addr| format!("\n      - {addr}"))
            .collect::<String>();
        format!("    static_direct:{list}\n")
    };
    let rendered = format!(
        "node: {node}\n\
         overlay:\n\
         \x20 cidr: 10.173.0.0/16\n\
         \x20 ip: {overlay_ip}\n\
         \x20 mtu: 1200\n\
         drivers:\n\
         \x20 direct:\n\
         \x20   enabled: true\n\
         \x20   listen: \"{listen}\"\n\
         peers:\n\
         \x20 {peer}:\n\
         \x20   ip: {peer_ip}\n\
         \x20   pubkey: {pubkey}\n{direct}",
        peer = ticket.node,
        peer_ip = ticket.overlay_ip,
        pubkey = ticket.public_key,
    );
    let config = BraidConfig::from_yaml(&rendered).context("generated configuration is invalid")?;
    check_identity(path, &config, ticket)?;
    check_capacity(&config, ticket, [])?;
    write_private(path, &rendered)
}

pub(crate) fn write_private(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    crate::config::rewrite(path, text).map_err(Into::into)
}

pub(crate) fn usable_v6(ip: std::net::Ipv6Addr) -> bool {
    let bits = ip.segments()[0];
    bits & 0xe000 == 0x2000 || bits & 0xfe00 == 0xfc00
}

/// LAN pairing applies its own address policy and limit after enumeration.
pub fn local_direct_endpoints(listen: SocketAddr, overlay: Ipv4Net) -> Vec<SocketAddr> {
    interface_endpoints(listen, overlay, usize::MAX)
}

/// Automatically advertised addresses become pinned paths on the receiving
/// peer. Leave room for each library channel and a new Direct path on roaming.
pub fn local_ticket_endpoints(config: &BraidConfig) -> Vec<SocketAddr> {
    let reserve = config.drivers.all_library_channels().count() + 1;
    interface_endpoints(
        config.drivers.direct.listen,
        config.overlay.cidr,
        MAX_PATHS_PER_PEER.saturating_sub(reserve),
    )
}

fn interface_endpoints(listen: SocketAddr, overlay: Ipv4Net, limit: usize) -> Vec<SocketAddr> {
    let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
    select_endpoints(
        listen,
        overlay,
        limit,
        interfaces.iter().map(|i| (i.ip(), i.is_oper_up())),
    )
}

fn select_endpoints(
    listen: SocketAddr,
    overlay: Ipv4Net,
    limit: usize,
    interfaces: impl IntoIterator<Item = (IpAddr, bool)>,
) -> Vec<SocketAddr> {
    let mut candidates = Vec::new();
    for (ip, up) in interfaces {
        if !listen.ip().is_unspecified() && listen.ip() != ip {
            continue;
        }
        let usable = match ip {
            IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !overlay.contains(&v4),
            IpAddr::V6(v6) => listen.is_ipv6() && usable_v6(v6),
        };
        if usable {
            candidates.push((!up, SocketAddr::new(ip, listen.port())));
        }
    }
    // Within each priority group, keep at least one address of each family
    // before extra addresses from a host with many bridges or aliases.
    candidates.sort_unstable();
    let mut seen = HashSet::new();
    candidates.retain(|(_, addr)| seen.insert(*addr));
    if candidates.len() > limit {
        let mut families = HashSet::new();
        let mut ranked: Vec<_> = candidates
            .into_iter()
            .map(|(down, addr)| {
                let extra = !families.insert((down, addr.is_ipv6()));
                (down, extra, addr)
            })
            .collect();
        ranked.sort_unstable();
        return ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, addr)| addr)
            .collect();
    }
    candidates.into_iter().map(|(_, addr)| addr).collect()
}

/// A ticket as the panel wants to show it before the user commits.
pub struct Preview {
    pub already_exists: bool,
    pub conflict: Option<String>,
}

/// Check a ticket against the local configuration without writing anything.
///
/// A conflict is reported as a message rather than an error so the panel can show
/// the decoded ticket and an inline warning in one response.
pub fn preview(config: &BraidConfig, ticket: &Ticket) -> Preview {
    let already_exists = config.peers.contains_key(&ticket.node);
    let conflict = validate_local(config, ticket)
        .err()
        .or_else(|| check_conflict(config, ticket).err())
        .map(|error| error.to_string());
    Preview {
        already_exists,
        conflict,
    }
}

/// Reject a ticket that cannot describe a peer on this overlay.
pub fn validate_local(config: &BraidConfig, ticket: &Ticket) -> Result<()> {
    ensure!(
        !config.node.eq_ignore_ascii_case(&ticket.node),
        "ticket belongs to this node"
    );
    ensure!(
        crate::config::valid_node_name(&ticket.node),
        "ticket has an invalid node name {:?}",
        ticket.node
    );
    ensure!(
        config.overlay.cidr.contains(&ticket.overlay_ip),
        "peer address {} is outside {}",
        ticket.overlay_ip,
        config.overlay.cidr
    );
    ensure!(
        ticket.overlay_ip != config.overlay.ip,
        "peer address {} is this node's address",
        ticket.overlay_ip
    );
    if let Some((name, _)) = config
        .peers
        .iter()
        .find(|(name, peer)| peer.ip == ticket.overlay_ip && name.as_str() != ticket.node)
    {
        bail!(
            "peer address {} is already used by {name}",
            ticket.overlay_ip
        );
    }
    Ok(())
}

/// Re-joining can add endpoints, but cannot rename a peer or change its key or overlay IP.
pub fn check_conflict(config: &BraidConfig, ticket: &Ticket) -> Result<()> {
    let incoming = parse_public_key(&ticket.public_key)?;
    if let Some(existing) = config.peers.get(&ticket.node) {
        if existing.pubkey != incoming {
            bail!(
                "peer {} already exists with a different public key; remove it first",
                ticket.node
            );
        }
        ensure!(
            existing.ip == ticket.overlay_ip,
            "peer {} already uses overlay IP {}, not {}",
            ticket.node,
            existing.ip,
            ticket.overlay_ip
        );
    } else if let Some((name, _)) = config
        .peers
        .iter()
        .find(|(_, peer)| peer.pubkey == incoming)
    {
        bail!("public key already belongs to peer {name}");
    }
    check_capacity(config, ticket, [])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        let key = Identity::from_seed([7; 32]).public_key_string();
        Ticket {
            version: TICKET_VERSION,
            node: "nas".into(),
            overlay_ip: "10.173.0.10".parse().unwrap(),
            public_key: key,
            direct: vec!["192.168.1.10:7733".parse().unwrap()],
        }
    }

    #[test]
    fn ticket_round_trips_through_text() {
        let original = ticket();
        assert_eq!(Ticket::decode(&original.encode()).unwrap(), original);
    }

    #[test]
    fn rejects_foreign_prefix_wrong_version_and_bad_key() {
        assert!(Ticket::decode("nope").is_err());
        let mut wrong = ticket();
        wrong.version = 9;
        assert!(Ticket::decode(&wrong.encode()).is_err());
        let mut bad = ticket();
        bad.public_key = "ed25519:nope".into();
        assert!(Ticket::decode(&bad.encode()).is_err());
    }

    #[test]
    fn a_ticket_exchange_links_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let nas_path = dir.path().join("nas.yaml");
        let laptop_path = dir.path().join("laptop.yaml");
        let nas_key = Identity::from_seed([7; 32]).public_key_string();
        let laptop_key = Identity::from_seed([9; 32]).public_key_string();

        // The new node starts from the existing node's ticket.
        let from_nas = ticket();
        bootstrap(
            &laptop_path,
            &from_nas,
            "laptop",
            "10.173.0.20".parse().unwrap(),
            "[::]:7733".parse().unwrap(),
        )
        .unwrap();
        let laptop = BraidConfig::load(&laptop_path).unwrap();
        assert_eq!(laptop.node, "laptop");
        assert_eq!(
            laptop.peers["nas"].ip,
            "10.173.0.10".parse::<Ipv4Addr>().unwrap()
        );
        assert_eq!(laptop.peers["nas"].static_direct.len(), 1);

        // Its reply travels back and seeds the existing node's list.
        let reply = Ticket::of(
            &laptop,
            laptop_key.clone(),
            vec!["192.168.1.20:7733".parse().unwrap()],
        );
        bootstrap(
            &nas_path,
            &reply,
            "nas",
            "10.173.0.10".parse().unwrap(),
            "[::]:7733".parse().unwrap(),
        )
        .unwrap();
        let nas = BraidConfig::load(&nas_path).unwrap();
        assert_eq!(
            nas.peers["laptop"].pubkey.to_bytes(),
            parse_public_key(&laptop_key).unwrap().to_bytes()
        );
        assert_eq!(nas.peers["laptop"].static_direct.len(), 1);

        // Re-merging the same identity is idempotent, a different key is refused.
        merge_peer(&nas_path, &reply).unwrap();
        let mut rotated = reply.clone();
        rotated.public_key = nas_key;
        assert!(check_conflict(&BraidConfig::load(&nas_path).unwrap(), &rotated).is_err());
    }

    #[test]
    fn preview_reports_existing_and_conflicting_tickets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let incoming = ticket();
        bootstrap(
            &path,
            &incoming,
            "laptop",
            "10.173.0.20".parse().unwrap(),
            "[::]:7733".parse().unwrap(),
        )
        .unwrap();
        let config = BraidConfig::load(&path).unwrap();

        let clean = preview(&config, &incoming);
        assert!(clean.already_exists);
        assert!(clean.conflict.is_none());

        let mut rotated = ticket();
        rotated.public_key = Identity::from_seed([3; 32]).public_key_string();
        assert!(preview(&config, &rotated).conflict.is_some());

        let mut self_ticket = ticket();
        self_ticket.node = "laptop".into();
        assert!(preview(&config, &self_ticket).conflict.is_some());

        let mut outside = ticket();
        outside.node = "phone".into();
        outside.overlay_ip = "10.174.0.30".parse().unwrap();
        assert!(preview(&config, &outside).conflict.is_some());

        let mut duplicate = ticket();
        duplicate.node = "phone".into();
        assert!(
            preview(&config, &duplicate).conflict.is_some(),
            "an address already used by another peer conflicts"
        );
    }

    #[test]
    fn rejects_yaml_injection_in_ticket_and_local_node_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let injected = [
            "nas\n  evil: true",
            "nas: evil",
            "nas\"quoted\"",
            "nas'quoted'",
            "nas\n",
            " nas",
            "nas name",
            "nas{brace}",
        ];
        for bad in injected {
            let mut incoming = ticket();
            incoming.node = bad.into();
            assert!(incoming.validate().is_err(), "ticket node {bad:?}");
            assert!(
                Ticket::decode(&incoming.encode()).is_err(),
                "decoded ticket node {bad:?}"
            );
            assert!(
                bootstrap(
                    &path,
                    &incoming,
                    "laptop",
                    "10.173.0.20".parse().unwrap(),
                    "[::]:7733".parse().unwrap(),
                )
                .is_err(),
                "bootstrap with ticket node {bad:?}"
            );
            assert!(!path.exists());
            let valid = ticket();
            assert!(
                bootstrap(
                    &path,
                    &valid,
                    bad,
                    "10.173.0.20".parse().unwrap(),
                    "[::]:7733".parse().unwrap(),
                )
                .is_err(),
                "bootstrap with local node {bad:?}"
            );
            assert!(!path.exists());
        }
    }

    #[test]
    fn local_identity_cannot_be_reimported_under_a_different_name_and_ip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let mut incoming = ticket();
        incoming.public_key = incoming.public_key.trim_end_matches('=').into();
        let identity = Identity::from_seed([7; 32]);
        identity.write(dir.path().join("identity.key")).unwrap();
        assert!(bootstrap(
            &path,
            &incoming,
            "laptop",
            "10.173.0.20".parse().unwrap(),
            "[::]:7733".parse().unwrap()
        )
        .is_err());
        assert!(!path.exists());
        fs::rename(
            dir.path().join("identity.key"),
            dir.path().join("custom.key"),
        )
        .unwrap();
        let yaml = "node: laptop\nprivate_key: custom.key\noverlay: {ip: 10.173.0.20, cidr: 10.173.0.0/16}\n";
        fs::write(&path, yaml).unwrap();
        assert!(merge_peer(&path, &incoming).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), yaml);
    }

    #[test]
    fn automatic_tickets_bound_many_interfaces_and_keep_both_families() {
        let listen = "[::]:7733".parse().unwrap();
        let overlay = "172.29.73.0/24".parse().unwrap();
        let mut interfaces = vec![
            ("127.0.0.1".parse().unwrap(), true),
            ("172.29.73.10".parse().unwrap(), true),
            ("10.0.0.1".parse().unwrap(), false),
            ("192.168.0.1".parse().unwrap(), true),
            ("fd42::1".parse().unwrap(), true),
        ];
        interfaces.extend((1..=40).map(|i| (IpAddr::from([192, 168, 0, i]), true)));
        let endpoints = select_endpoints(listen, overlay, 10, interfaces.clone());
        assert_eq!(endpoints.len(), 10);
        assert_eq!(endpoints.iter().collect::<HashSet<_>>().len(), 10);
        assert!(endpoints.contains(&"[fd42::1]:7733".parse().unwrap()));
        assert!(endpoints.iter().all(|a| match a.ip() {
            IpAddr::V4(ip) => ip.octets()[..3] == [192, 168, 0],
            IpAddr::V6(_) => true,
        }));
        interfaces.reverse();
        assert_eq!(
            select_endpoints(listen, overlay, 10, interfaces.clone()),
            endpoints
        );
        let pinned: SocketAddr = "192.168.0.40:7733".parse().unwrap();
        assert_eq!(select_endpoints(pinned, overlay, 10, interfaces), [pinned]);
    }

    #[test]
    fn excess_paths_are_rejected_before_bootstrap_or_merge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let mut incoming = ticket();
        incoming.direct = (1..=MAX_PATHS_PER_PEER + 1)
            .map(|port| SocketAddr::from(([127, 0, 0, 1], port as u16)))
            .collect();
        let create = |ticket: &Ticket| {
            bootstrap(
                &path,
                ticket,
                "laptop",
                "10.173.0.20".parse().unwrap(),
                "[::]:7733".parse().unwrap(),
            )
        };
        assert!(create(&incoming).is_err());
        assert!(!path.exists());
        let extra = incoming.direct.pop().unwrap();
        incoming.direct.push(incoming.direct[0]);
        create(&incoming).unwrap();
        let config = BraidConfig::load(&path).unwrap();
        assert_eq!(config.peers["nas"].static_direct.len(), MAX_PATHS_PER_PEER);
        assert!(preview(&config, &incoming).conflict.is_none());
        assert!(check_capacity(&config, &incoming, ["tailscale/100.64.0.5:7733"]).is_err());
        let before = fs::read(&path).unwrap();
        incoming.direct = vec![extra];
        assert!(preview(&config, &incoming).conflict.is_some());
        assert!(merge_peer(&path, &incoming).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn merge_preserves_annotations_and_routes_and_rejects_identity_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("braid.yaml");
        let incoming = ticket();
        bootstrap(
            &path,
            &incoming,
            "laptop",
            "10.173.0.20".parse().unwrap(),
            "[::]:7733".parse().unwrap(),
        )
        .unwrap();
        let yaml = fs::read_to_string(&path).unwrap();
        let extra_fields = "    note: private\n    tags: [lab]\n    meta_updated_ms: 42\n    underlay:\n      tailscale: ['100.64.0.1:7733']\n";
        fs::write(&path, format!("{yaml}{extra_fields}")).unwrap();

        let mut extra = incoming.clone();
        let addr: SocketAddr = "192.168.1.11:7733".parse().unwrap();
        extra.direct.extend([addr, addr]);
        merge_peer(&path, &extra).unwrap();
        let config = BraidConfig::load(&path).unwrap();
        let peer = &config.peers["nas"];
        assert_eq!(peer.static_direct, [incoming.direct[0], addr]);
        assert_eq!(peer.note.as_deref(), Some("private"));
        assert_eq!(peer.tags, ["lab"]);
        assert_eq!(peer.meta_updated_ms, 42);
        assert_eq!(
            peer.underlay[&crate::config::DriverKind::Tailscale][0].to_string(),
            "100.64.0.1:7733"
        );

        let merged = fs::read(&path).unwrap();
        merge_peer(&path, &extra).unwrap();
        extra.direct.clear();
        merge_peer(&path, &extra).unwrap();
        assert_eq!(fs::read(&path).unwrap(), merged);

        let mut rotated = incoming.clone();
        rotated.public_key = Identity::from_seed([3; 32]).public_key_string();
        let mut moved = incoming;
        moved.overlay_ip = "10.173.0.21".parse().unwrap();
        let mut renamed = moved.clone();
        renamed.node = "new-name".into();
        for conflict in [rotated, moved, renamed] {
            assert!(preview(&config, &conflict).conflict.is_some());
            assert!(merge_peer(&path, &conflict).is_err());
            assert_eq!(fs::read(&path).unwrap(), merged);
        }
    }
}
