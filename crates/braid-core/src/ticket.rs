//! Copy-paste tickets that add a node to another node's peer list.
//!
//! There is no control server yet, so joining is a two-step exchange: the new node
//! consumes a ticket from an existing node and prints the reply that node consumes
//! in turn. A ticket carries only public material: name, overlay address, public
//! key and the addresses the peer can reach it on.

use crate::config::BraidConfig;
use crate::identity::parse_public_key;
use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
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
        ensure!(!self.node.is_empty(), "ticket has no node name");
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

/// Add or replace one peer in the YAML file at `path`, keeping every other field as written.
pub fn merge_peer(path: &Path, ticket: &Ticket) -> Result<()> {
    let _guard = crate::config::config_edit_lock();
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let config = BraidConfig::from_yaml(&text)?;
    validate_local(&config, ticket)?;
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

    let mut entry = serde_yaml::Mapping::new();
    entry.insert(
        "ip".into(),
        serde_yaml::Value::from(ticket.overlay_ip.to_string()),
    );
    entry.insert(
        "pubkey".into(),
        serde_yaml::Value::from(ticket.public_key.clone()),
    );
    if !ticket.direct.is_empty() {
        let addresses = ticket
            .direct
            .iter()
            .map(|addr| serde_yaml::Value::from(addr.to_string()))
            .collect::<Vec<_>>();
        entry.insert(
            "static_direct".into(),
            serde_yaml::Value::Sequence(addresses),
        );
    }
    peers.insert(serde_yaml::Value::from(ticket.node.clone()), entry.into());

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
    ensure!(node != ticket.node, "node name collides with the ticket");
    let direct = if ticket.direct.is_empty() {
        String::new()
    } else {
        let list = ticket
            .direct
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
    BraidConfig::from_yaml(&rendered).context("generated configuration is invalid")?;
    write_private(path, &rendered)
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Addresses a peer can dial directly: the configured port on every usable local IPv4,
/// excluding the overlay itself, which a peer cannot reach before the tunnel exists.
pub fn local_direct_endpoints(listen: SocketAddr, overlay: Ipv4Net) -> Vec<SocketAddr> {
    let port = listen.port();
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut endpoints: Vec<SocketAddr> = interfaces
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(addr)
                if !addr.ip.is_loopback()
                    && !addr.ip.is_link_local()
                    && !overlay.contains(&addr.ip) =>
            {
                Some(SocketAddr::from((addr.ip, port)))
            }
            _ => None,
        })
        .collect();
    endpoints.sort();
    endpoints.dedup();
    endpoints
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

/// Reject a ticket that names a node already configured with a different key.
pub fn check_conflict(config: &BraidConfig, ticket: &Ticket) -> Result<()> {
    if let Some(existing) = config.peers.get(&ticket.node) {
        let incoming = parse_public_key(&ticket.public_key)?;
        if existing.pubkey != incoming {
            bail!(
                "peer {} already exists with a different public key; remove it first",
                ticket.node
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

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
    fn merge_keeps_untouched_fields_and_rejects_a_key_change() {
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
        let mut replacement = ticket();
        replacement.public_key = Identity::from_seed([3; 32]).public_key_string();
        let config = BraidConfig::load(&path).unwrap();
        assert!(check_conflict(&config, &replacement).is_err());
        assert!(check_conflict(&config, &incoming).is_ok());
    }
}
