//! A network has one publisher. Administrators submit changes over their existing
//! authenticated session. Only a newer, owner-signed roster changes local trust.
use crate::{
    config::{valid_node_name, BraidConfig, PeerConfig},
    identity::{format_public_key, parse_public_key, Identity},
    ticket::Ticket,
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ed25519_dalek::Signature;
use ipnet::Ipv4Net;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
};

const DOMAIN: &[u8] = b"unibraid-membership-v1\0";
const PREFIX: &str = "ubnet1:";
pub(crate) const MAX_BYTES: usize = 32 * 1024;
const MAX_MEMBERS: usize = 128;
const MAX_DIRECT: usize = 8;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Owner,
    Admin,
    Member,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub name: String,
    pub ip: Ipv4Addr,
    pub public_key: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct: Vec<SocketAddr>,
}

impl Member {
    pub fn matches(&self, name: &str, cfg: &PeerConfig) -> bool {
        self.name == name && self.ip == cfg.ip && self.public_key == format_public_key(&cfg.pubkey)
    }
    pub fn from_ticket(ticket: Ticket) -> Result<Self> {
        ensure!(
            ticket.direct.len() <= crate::engine::MAX_PATHS_PER_PEER,
            "邀请地址过多"
        );
        Ok(Self {
            name: ticket.node,
            ip: ticket.overlay_ip,
            public_key: ticket.public_key,
            role: Role::Member,
            direct: ticket.direct.into_iter().take(MAX_DIRECT).collect(),
        })
    }
    pub fn view(&self) -> Value {
        json!({"name":self.name,"ip":self.ip,"public_key":self.public_key,"role":self.role})
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    pub network_id: String,
    pub owner_key: String,
    pub cidr: Ipv4Net,
    pub revision: u64,
    pub members: Vec<Member>,
    pub closed: bool,
    pub signature: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Add { member: Member },
    Revoke { name: String },
    Role { name: String, role: Role },
    Personal,
}

impl Roster {
    pub fn create(config: &BraidConfig, id: &Identity, direct: Vec<SocketAddr>) -> Result<Self> {
        let mut random = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut random);
        let owner_key = id.public_key_string();
        let mut members = vec![Member {
            name: config.node.clone(),
            ip: config.overlay.ip,
            public_key: owner_key.clone(),
            role: Role::Owner,
            direct: direct.into_iter().take(MAX_DIRECT).collect(),
        }];
        for (name, p) in &config.peers {
            members.push(Member {
                name: name.clone(),
                ip: p.ip,
                public_key: format_public_key(&p.pubkey),
                role: Role::Member,
                direct: p
                    .static_direct
                    .iter()
                    .copied()
                    .filter(|a| a.port() > 0)
                    .take(MAX_DIRECT)
                    .collect(),
            });
        }
        let mut roster = Self {
            network_id: hex::encode(random),
            owner_key,
            cidr: config.overlay.cidr,
            revision: config.membership.as_ref().map_or(0, |r| r.revision),
            members,
            closed: false,
            signature: String::new(),
        };
        roster.publish(id)?;
        Ok(roster)
    }
    pub fn by_key(&self, key: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.public_key == key)
    }
    pub fn by_name(&self, name: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.name == name)
    }
    pub fn change(&self, id: &Identity, actor: &str, change: Change) -> Result<Self> {
        ensure!(
            !self.closed && id.public_key_string() == self.owner_key,
            "需要所有者发布变更"
        );
        let role = self.by_key(actor).context("未知成员")?.role;
        self.authorize(role, &change)?;
        let mut next = self.clone();
        match change {
            Change::Add { member } => next.members.push(member),
            Change::Revoke { name } => next.members.retain(|m| m.name != name),
            Change::Role { name, role } => {
                next.members
                    .iter_mut()
                    .find(|m| m.name == name)
                    .context("成员不存在")?
                    .role = role
            }
            Change::Personal => next.closed = true,
        }
        next.publish(id)?;
        Ok(next)
    }
    pub fn authorize(&self, role: Role, change: &Change) -> Result<()> {
        ensure!(
            !self.closed && matches!(role, Role::Owner | Role::Admin),
            "需要管理员权限"
        );
        match change {
            Change::Add { member } => {
                ensure!(member.role == Role::Member, "新设备只能以普通成员身份加入");
                ensure!(
                    !self.members.iter().any(|m| m.ip == member.ip
                        || m.public_key == member.public_key
                        || m.name.eq_ignore_ascii_case(&member.name)),
                    "设备名称、身份或地址冲突"
                );
                self.validate_member(member)?;
                ensure!(self.members.len() < MAX_MEMBERS, "网络成员已满");
            }
            Change::Revoke { name } => {
                let target = self.by_name(name).context("成员不存在")?;
                ensure!(
                    target.role != Role::Owner
                        && (role == Role::Owner || target.role == Role::Member),
                    "不能撤销此角色"
                );
            }
            Change::Role {
                name,
                role: requested,
            } => {
                ensure!(
                    role == Role::Owner && *requested != Role::Owner,
                    "只有所有者可授权管理员"
                );
                let target = self.by_name(name).context("成员不存在")?;
                ensure!(
                    target.role != Role::Owner && target.role != *requested,
                    "无效角色变更"
                );
            }
            Change::Personal => ensure!(role == Role::Owner, "只有所有者可切换网络模式"),
        }
        Ok(())
    }
    fn transcript(&self) -> Result<Vec<u8>> {
        let mut bytes = DOMAIN.to_vec();
        serde_json::to_writer(
            &mut bytes,
            &(
                &self.network_id,
                &self.owner_key,
                self.cidr,
                self.revision,
                &self.members,
                self.closed,
            ),
        )?;
        Ok(bytes)
    }
    fn publish(&mut self, id: &Identity) -> Result<()> {
        self.revision = self.revision.checked_add(1).context("版本号已耗尽")?;
        self.signature = B64.encode(id.sign(&self.transcript()?).to_bytes());
        self.verify()
    }
    fn validate_member(&self, m: &Member) -> Result<()> {
        ensure!(
            valid_node_name(&m.name) && self.cidr.contains(&m.ip),
            "成员名称或网段不匹配"
        );
        ensure!(
            self.cidr.prefix_len() >= 31
                || (m.ip != self.cidr.network() && m.ip != self.cidr.broadcast()),
            "保留的网络或广播地址"
        );
        ensure!(
            format_public_key(&parse_public_key(&m.public_key)?) == m.public_key,
            "设备公钥格式错误"
        );
        ensure!(
            m.direct.len() <= MAX_DIRECT
                && m.direct.iter().all(|a| {
                    a.port() != 0
                        && !a.ip().is_unspecified()
                        && !a.ip().is_multicast()
                        && match a.ip().to_canonical() {
                            std::net::IpAddr::V4(v) => !v.is_broadcast() && !self.cidr.contains(&v),
                            _ => true,
                        }
                }),
            "无效直连地址"
        );
        Ok(())
    }
    pub fn verify(&self) -> Result<()> {
        ensure!(
            self.revision > 0
                && self.network_id.len() == 32
                && self.network_id.bytes().all(|c| c.is_ascii_hexdigit()),
            "网络标识无效"
        );
        ensure!(
            (1..=MAX_MEMBERS).contains(&self.members.len())
                && serde_json::to_vec(self)?.len() <= MAX_BYTES,
            "成员清单过大或为空"
        );
        let key = parse_public_key(&self.owner_key)?;
        let sig = Signature::from_slice(&B64.decode(&self.signature)?)?;
        key.verify_strict(&self.transcript()?, &sig)
            .context("网络清单签名无效")?;
        let (mut names, mut ips, mut keys) = (HashSet::new(), HashSet::new(), HashSet::new());
        for m in &self.members {
            self.validate_member(m)?;
            ensure!(
                (m.role == Role::Owner) == (m.public_key == self.owner_key),
                "成员角色无效"
            );
            ensure!(
                names.insert(m.name.to_ascii_lowercase())
                    && ips.insert(m.ip)
                    && keys.insert(&m.public_key),
                "成员名称、身份或地址冲突"
            );
        }
        ensure!(self.by_key(&self.owner_key).is_some(), "缺少网络所有者");
        Ok(())
    }
    pub fn code(&self) -> Result<String> {
        Ok(format!("{PREFIX}{}", B64.encode(serde_json::to_vec(self)?)))
    }
    pub fn decode(code: &str) -> Result<Self> {
        ensure!(code.len() <= MAX_BYTES * 4 / 3 + 32, "清单过大");
        let bytes = B64
            .decode(
                code.trim()
                    .strip_prefix(PREFIX)
                    .context("请使用 ubnet1 网络清单")?,
            )
            .context("网络清单无效")?;
        let roster: Self = serde_json::from_slice(&bytes).context("网络清单无效")?;
        roster.verify()?;
        Ok(roster)
    }
    pub fn check_config(&self, config: &BraidConfig) -> Result<()> {
        self.verify()?;
        if self.closed {
            return Ok(());
        }
        let local = self.by_name(&config.node).context("本机不在成员清单中")?;
        ensure!(
            config.overlay.cidr == self.cidr && config.overlay.ip == local.ip,
            "受管网络地址必须与清单一致"
        );
        ensure!(
            config.peers.len() + 1 == self.members.len()
                && config
                    .peers
                    .iter()
                    .all(|(name, p)| self.by_name(name).is_some_and(|m| m.matches(name, p))),
            "受管网络只能通过签名成员清单更新设备"
        );
        Ok(())
    }

    // Never implicitly adopt a network over gossip. Initial trust is an explicit
    // import pinned to the independently confirmed owner key.
    pub fn check_import(&self, cfg: &BraidConfig, id: &Identity, owner_key: &str) -> Result<()> {
        ensure!(self.owner_key == owner_key, "请核对所有者公钥");
        let local = self
            .by_key(&id.public_key_string())
            .context("本机尚未获准加入该网络")?;
        ensure!(
            cfg.overlay.cidr == self.cidr && local.name == cfg.node && local.ip == cfg.overlay.ip,
            "本机名称、地址或网段与清单不符"
        );
        if let Some(prev) = &cfg.membership {
            if prev.network_id == self.network_id {
                ensure!(
                    !prev.closed
                        && prev.owner_key == self.owner_key
                        && self.revision > prev.revision,
                    "网络已关闭、所有者不符或清单过期"
                );
                return Ok(());
            }
            ensure!(prev.closed, "请先退出当前受管网络");
        }
        ensure!(!self.closed, "网络已关闭");
        ensure!(
            cfg.peers
                .iter()
                .all(|(n, p)| self.by_name(n).is_some_and(|m| m.matches(n, p))),
            "本机已有其他设备，请先核对成员或使用独立配置"
        );
        Ok(())
    }
}

// Persist the authorization record and the peer projection in one private atomic
// config replacement. Preserve unrelated edits, credentials and local transports.
pub(crate) fn persist(path: &Path, current: &BraidConfig, roster: &Roster) -> Result<BraidConfig> {
    use serde_yaml::Value as Yaml;
    let _lock = crate::config::config_edit_lock();
    let text = std::fs::read_to_string(path)?;
    let disk = BraidConfig::from_yaml(&text)?;
    ensure!(
        current.membership == disk.membership
            && current.node == disk.node
            && current.overlay.ip == disk.overlay.ip
            && current.overlay.cidr == disk.overlay.cidr
            && current.peers.len() == disk.peers.len()
            && current.peers.iter().all(|(n, p)| disk
                .peers
                .get(n)
                .is_some_and(|d| p.ip == d.ip && p.pubkey == d.pubkey)),
        "本机配置已有变更，请重新加载后再操作"
    );
    let mut doc: Yaml = serde_yaml::from_str(&text)?;
    doc["membership"] = serde_yaml::to_value(roster)?;
    for (n, p) in &disk.peers {
        if roster.by_name(n).is_some_and(|m| m.matches(n, p)) {
            continue;
        }
        if let Some(peers) = doc["peers"].as_mapping_mut() {
            peers.remove(n.as_str());
        }
        if let Some(prefer) = doc
            .get_mut("routing")
            .and_then(|r| r.get_mut("prefer"))
            .and_then(Yaml::as_mapping_mut)
        {
            prefer.remove(n.as_str());
        }
        if let Some(exit) = doc.get_mut("exit_node").and_then(Yaml::as_mapping_mut) {
            if exit.get("use_node").and_then(Yaml::as_str) == Some(n.as_str()) {
                exit.remove("use_node");
            }
        }
        if let Some(d) = doc
            .get_mut("drivers")
            .and_then(|d| d.get_mut("direct"))
            .and_then(Yaml::as_mapping_mut)
        {
            if d.get("derp")
                .and_then(|r| r.get("peer"))
                .and_then(Yaml::as_str)
                == Some(n.as_str())
            {
                d.remove("derp");
            }
            if let Some(peers) = d.get_mut("derp_peers").and_then(Yaml::as_sequence_mut) {
                peers.retain(|r| r.get("peer").and_then(Yaml::as_str) != Some(n.as_str()));
            }
        }
    }
    for m in &roster.members {
        if m.name == disk.node
            || disk
                .peers
                .get(&m.name)
                .is_some_and(|p| m.matches(&m.name, p))
        {
            continue;
        }
        doc["peers"][m.name.as_str()] = serde_yaml::to_value(
            json!({"ip":m.ip,"pubkey":m.public_key,"static_direct":m.direct}),
        )?;
    }
    let yaml = serde_yaml::to_string(&doc)?;
    let saved = BraidConfig::from_yaml(&yaml)?;
    crate::config::rewrite(path, &yaml)?;
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "node: hub\noverlay: {ip: 172.29.73.1, cidr: 172.29.73.0/24}\n";
    fn fixture() -> (BraidConfig, Identity, Roster, Member) {
        let owner = Identity::generate();
        let cfg = BraidConfig::from_yaml(YAML).unwrap();
        let roster = Roster::create(&cfg, &owner, vec![]).unwrap();
        let member = Member {
            name: "desk".into(),
            ip: "172.29.73.2".parse().unwrap(),
            role: Role::Member,
            public_key: Identity::generate().public_key_string(),
            direct: vec!["192.168.5.30:7733".parse().unwrap()],
        };
        (cfg, owner, roster, member)
    }

    #[test]
    fn signed_roster_roundtrip_checks_authority_address_and_revision() {
        let (_, owner, first, member) = fixture();
        let next = first
            .change(&owner, &first.owner_key, Change::Add { member })
            .unwrap();
        assert_eq!(Roster::decode(&next.code().unwrap()).unwrap(), next);
        for field in ["role", "ip", "network", "revision", "closed", "path"] {
            let mut tampered = next.clone();
            match field {
                "role" => tampered.members[1].role = Role::Admin,
                "ip" => tampered.members[1].ip = "172.29.73.3".parse().unwrap(),
                "network" => tampered.network_id = "a".repeat(32),
                "revision" => tampered.revision += 1,
                "closed" => tampered.closed = true,
                "path" => tampered.members[1].direct.clear(),
                _ => unreachable!(),
            }
            assert!(Roster::decode(&tampered.code().unwrap()).is_err());
        }
        assert!(Roster::decode(&"A".repeat(MAX_BYTES * 2)).is_err());
    }

    #[test]
    fn administrators_cannot_promote_or_modify_the_owner_and_addresses_are_unique() {
        let (_, owner, first, m) = fixture();
        let add = Change::Add { member: m.clone() };
        assert!(first.authorize(Role::Member, &add).is_err());
        let next = first.change(&owner, &first.owner_key, add).unwrap();
        let promoted = next
            .change(
                &owner,
                &first.owner_key,
                Change::Role {
                    name: m.name.clone(),
                    role: Role::Admin,
                },
            )
            .unwrap();
        for change in [
            Change::Personal,
            Change::Revoke { name: "hub".into() },
            Change::Revoke {
                name: m.name.clone(),
            },
            Change::Role {
                name: m.name.clone(),
                role: Role::Owner,
            },
            Change::Add {
                member: Member {
                    name: "other".into(),
                    ip: "172.29.73.5".parse().unwrap(),
                    public_key: Identity::generate().public_key_string(),
                    role: Role::Admin,
                    direct: vec![],
                },
            },
        ] {
            assert!(promoted.change(&owner, &m.public_key, change).is_err());
        }
        for ip in [
            "172.29.73.0",
            "172.29.73.1",
            "172.29.73.2",
            "172.29.73.255",
            "172.29.74.2",
        ] {
            let other = Member {
                name: "other".into(),
                public_key: Identity::generate().public_key_string(),
                ip: ip.parse().unwrap(),
                ..m.clone()
            };
            assert!(next
                .authorize(Role::Owner, &Change::Add { member: other })
                .is_err());
        }
    }

    #[test]
    fn private_atomic_projection_rejects_stale_writers_and_unsigned_edits() {
        let (cfg, owner, roster, m) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("braid.yaml");
        crate::config::rewrite(&path, YAML).unwrap();
        let next = roster
            .change(&owner, &roster.owner_key, Change::Add { member: m.clone() })
            .unwrap();
        let saved = persist(&path, &cfg, &next).unwrap();
        assert!(m.matches(&m.name, &saved.peers["desk"]));
        assert!(persist(&path, &cfg, &roster).is_err());
        let mut changed = saved.clone();
        changed.peers.clear();
        assert!(changed.validate().is_err());
        assert_eq!(
            BraidConfig::load(&path).unwrap().membership,
            Some(next.clone())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        let closed = next
            .change(&owner, &next.owner_key, Change::Personal)
            .unwrap();
        let back = persist(&path, &saved, &closed).unwrap();
        assert!(!back.is_managed_network());
        assert_eq!(back.peers.len(), 1);
        assert!(next.check_import(&back, &owner, &next.owner_key).is_err());
    }
}
