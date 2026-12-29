use super::*;
use crate::membership::{Change, Member, Role, Roster, MAX_BYTES};
use crate::ticket::Ticket;
use anyhow::bail;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde_json::{json, Value};

// Never raise the control frame limit for a large network. Only one bounded
// transfer per authenticated sender is retained. Incomplete snapshots grant no rights.
const CHUNK: usize = 576;
const MAX_CHUNKS: usize = MAX_BYTES.div_ceil(CHUNK);

#[derive(Default)]
pub(super) struct State {
    confirmed: HashMap<String, (u32, u32)>,
    owner_path: Option<(Path, Instant)>,
    transfers: HashMap<String, Transfer>,
    sent: HashMap<String, Instant>,
}

struct Transfer {
    revision: u64,
    parts: Vec<Option<Vec<u8>>>,
    started: Instant,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    revision: Option<u64>,
    ticket: Option<String>,
    code: Option<String>,
    owner_key: Option<String>,
    role: Option<Role>,
    name: Option<String>,
    expected_members: Option<Vec<Value>>,
}

impl EngineActor {
    pub(super) fn enrollment_ready(&self, name: &str) -> bool {
        if !self.config.is_managed_network() {
            return true;
        }
        self.membership.confirmed.get(name).is_some_and(|session| {
            self.peers
                .get(name)
                .and_then(|p| p.crypto.session_ids())
                .as_ref()
                == Some(session)
        })
    }

    fn pending_members(&self) -> usize {
        self.peers
            .iter()
            .filter(|(n, p)| {
                self.config
                    .membership
                    .as_ref()
                    .and_then(|r| r.by_name(n))
                    .is_some()
                    && self
                        .membership
                        .confirmed
                        .get(*n)
                        .is_none_or(|s| Some(*s) != p.crypto.session_ids())
            })
            .count()
    }

    fn roster_view(&self, r: &Roster) -> Value {
        let key = self.identity.public_key_string();
        let active = self.config.membership.as_ref() == Some(r);
        let members: Vec<_> = r
            .members
            .iter()
            .map(|member| {
                let mut view = member.view();
                if active {
                    view["confirmed"] =
                        json!(member.public_key == key || self.enrollment_ready(&member.name));
                }
                view
            })
            .collect();
        json!({"mode":if r.closed {"personal"} else {"managed"},
          "network_id":r.network_id,"owner_key":r.owner_key,"revision":r.revision,
          "role":r.by_key(&key).filter(|_|!r.closed).map(|m|m.role),
          "members":members,
          "pending":if active {self.pending_members()}else{0}})
    }
    fn membership_view(&self) -> Value {
        if let Some(r) = self.config.membership.as_ref().filter(|r| !r.closed) {
            return self.roster_view(r);
        }
        let mut members = vec![
            json!({"name":self.config.node,"ip":self.config.overlay.ip,"public_key":self.identity.public_key_string(),"role":"member"}),
        ];
        for (name, p) in &self.config.peers {
            members.push(json!({"name":name,"ip":p.ip,"public_key":format_public_key(&p.pubkey),"role":"member"}));
        }
        let closed = self.config.membership.as_ref();
        json!({"mode":"personal","network_id":null,"owner_key":null,"role":null,"revision":closed.map_or(0,|r|r.revision),"members":members,"pending":if closed.is_some(){self.pending_members()}else{0}})
    }

    pub(super) async fn manage_membership(&mut self, params: Value) -> Result<Value> {
        let req: Request =
            serde_json::from_value(params).map_err(|_| anyhow::anyhow!("成员请求格式错误"))?;
        if req.action == "status" {
            return Ok(self.membership_view());
        }
        let current = self.config.membership.as_ref();
        let revision = current.map_or(0, |r| r.revision);
        ensure!(
            req.revision == Some(revision),
            "成员清单已更新，请刷新后重试"
        );
        let next = match req.action.as_str() {
            "create" => {
                ensure!(!self.config.is_managed_network(), "网络已受管");
                if let Some(expected) = req.expected_members {
                    ensure!(
                        self.membership_view()["members"] == Value::Array(expected),
                        "个人网络的设备已变化，请重新核对名单"
                    );
                }
                let mut endpoints = crate::ticket::local_ticket_endpoints(&self.config);
                if let Some(addr) = self
                    .channels
                    .get(&DriverKind::Direct)
                    .and_then(|c| c.component(vec![]).direct_addr)
                {
                    if !addr.ip().is_unspecified() {
                        endpoints = vec![addr];
                    }
                    for ep in &mut endpoints {
                        ep.set_port(addr.port());
                    }
                } else {
                    endpoints.clear()
                }
                Roster::create(&self.config, &self.identity, endpoints)?
            }
            "export" => {
                let r = current.filter(|r| !r.closed).context("尚未创建受管网络")?;
                let mut view = self.membership_view();
                view["code"] = json!(r.code()?);
                return Ok(view);
            }
            "inspect" | "import" => {
                let r = Roster::decode(req.code.as_deref().context("缺少成员清单")?)?;
                if req.action == "inspect" {
                    return Ok(self.roster_view(&r));
                }
                r.check_import(
                    &self.config,
                    &self.identity,
                    req.owner_key.as_deref().context("请核对所有者公钥")?,
                )?;
                r
            }
            action => {
                let r = current.filter(|r| !r.closed).context("请先创建受管网络")?;
                let key = self.identity.public_key_string();
                let role = r.by_key(&key).context("本机未加入")?.role;
                let change = match action {
                    "add" => {
                        let t = Ticket::decode(req.ticket.as_deref().context("缺少设备邀请码")?)
                            .context("请提供新设备的本机邀请码")?;
                        Change::Add {
                            member: Member::from_ticket(t)?,
                        }
                    }
                    "role" => Change::Role {
                        name: req.name.context("缺少设备名")?,
                        role: req.role.context("缺少角色")?,
                    },
                    "revoke" => Change::Revoke {
                        name: req.name.context("缺少设备名")?,
                    },
                    "personal" => Change::Personal,
                    _ => bail!("未知成员操作"),
                };
                r.authorize(role, &change)?;
                if role == Role::Admin {
                    let owner = r.by_key(&r.owner_key).context("所有者不存在")?.name.clone();
                    // Confirmation can precede the router's first successful probe.
                    // Avoid queueing an approval on an arbitrary cached address.
                    let path = self
                        .router
                        .primary(&owner)
                        .and_then(|link| self.peers.get(&owner)?.paths.get(link).copied())
                        .or_else(|| {
                            self.membership
                                .owner_path
                                .filter(|(_, at)| at.elapsed() < Duration::from_secs(10))
                                .map(|(path, _)| path)
                        })
                        .context("请等待所有者上线")?;
                    ensure!(self.enrollment_ready(&owner), "请等待所有者同步");
                    let msg = ControlMessage::MembershipProposal {
                        network_id: r.network_id.clone(),
                        revision,
                        change,
                    };
                    ensure!(
                        self.send_control_on(&owner, path, &msg).await,
                        "提交失败，请确认所有者在线"
                    );
                    let mut view = self.membership_view();
                    view["submitted"] = json!(true);
                    return Ok(view);
                }
                r.change(&self.identity, &key, change)?
            }
        };
        self.install_roster(next).await?;
        Ok(self.membership_view())
    }

    async fn install_roster(&mut self, next: Roster) -> Result<()> {
        let path = self
            .config_path
            .as_deref()
            .context("受管网络需要持久化配置")?;
        let saved = crate::membership::persist(path, &self.config, &next)?;
        // Discard all per-identity state before a name or IP can be reused.
        let removed: Vec<_> = self
            .config
            .peers
            .iter()
            .filter(|(name, p)| !next.by_name(name).is_some_and(|m| m.matches(name, p)))
            .map(|(n, _)| n.clone())
            .collect();
        let mut exit_changed = false;
        for name in removed {
            if let Some(peer) = self.config.peers.remove(&name) {
                let key = peer.pubkey.to_bytes();
                self.public_peers.remove(&key);
                self.overlay_peers.remove(&peer.ip);
                self.meta_records.remove(&key);
                self.meta_signers.remove(&key);
                self.peer_announces.remove(&key);
            }
            if self
                .peers
                .get(&name)
                .is_some_and(|p| p.paths.values().any(|path| path.addr == bridge::ADDR))
            {
                self.bridge = None;
            }
            self.peers.remove(&name);
            self.router.remove_peer(&name);
            self.config.routing.prefer.remove(&name);
            self.backlog.forget(&name);
            self.wake_acks.retain(|(n, _), _| n != &name);
            self.pings.retain(|p| p.peer != name);
            self.detach_mailbox(&name);
            if self.config.exit_node.use_node.as_deref() == Some(&name) {
                self.config.exit_node.use_node = None;
                exit_changed = true;
            }
        }
        self.config.drivers.direct.derp = saved.drivers.direct.derp;
        self.config.drivers.direct.derp_peers = saved.drivers.direct.derp_peers;
        for (name, p) in saved.peers {
            if !self.config.peers.contains_key(&name) {
                self.config.peers.insert(name.clone(), p.clone());
                self.register_peer_runtime(name, &p, Instant::now());
            }
        }
        tracing::info!(
            revision = next.revision,
            members = next.members.len(),
            managed = !next.closed,
            "applied network membership"
        );
        self.config.membership = Some(next);
        self.membership = State::default();
        self.sync_generation += 1;
        self.next_sync_check = Instant::now();
        self.update_proxy_target();
        if exit_changed {
            self.reconcile_exit_node().await;
        }
        Ok(())
    }

    pub(super) fn have(&self, request_ack: bool) -> Option<ControlMessage> {
        let r = self.config.membership.as_ref()?;
        Some(ControlMessage::MembershipHave {
            network_id: r.network_id.clone(),
            revision: r.revision,
            signature: r.signature.clone(),
            request_ack,
        })
    }

    pub(super) async fn membership_tick(&mut self, now: Instant) {
        if self.config.membership.is_none() {
            return;
        }
        self.membership
            .transfers
            .retain(|_, t| now.saturating_duration_since(t.started) < Duration::from_secs(12));
        let peers: Vec<_> = self
            .peers
            .iter()
            .filter(|(n, p)| {
                self.config
                    .membership
                    .as_ref()
                    .and_then(|r| r.by_name(n))
                    .is_some()
                    && p.crypto
                        .session_ids()
                        .is_some_and(|s| self.membership.confirmed.get(*n) != Some(&s))
            })
            .map(|(n, _)| n.clone())
            .collect();
        if let Some(msg) = self.have(true) {
            for peer in peers {
                self.send_control(&peer, &msg).await;
            }
        }
    }
    pub(super) async fn membership_wire(
        &mut self,
        sender: &str,
        path: Path,
        msg: ControlMessage,
        now: Instant,
    ) -> Result<()> {
        let Some(r) = self.config.membership.as_ref() else {
            return Ok(());
        };
        match msg {
            ControlMessage::MembershipHave {
                network_id,
                revision,
                signature,
                request_ack,
            } => {
                ensure!(
                    network_id == r.network_id
                        && r.by_name(sender).is_some_and(|m| self
                            .config
                            .peers
                            .get(sender)
                            .is_some_and(|p| m.matches(sender, p))),
                    "network mismatch"
                );
                if revision == r.revision {
                    ensure!(signature == r.signature, "different roster");
                    if r.by_name(sender).is_some_and(|m| m.role == Role::Owner) {
                        self.membership.owner_path = Some((path, now));
                    }
                    let session = self.peers[sender]
                        .crypto
                        .session_ids()
                        .context("no session")?;
                    if self.membership.confirmed.insert(sender.to_owned(), session) != Some(session)
                    {
                        self.peers.get_mut(sender).unwrap().sync.generation = None;
                        self.update_proxy_target();
                    }
                    if request_ack {
                        if let Some(msg) = self.have(false) {
                            self.send_control_on(sender, path, &msg).await;
                        }
                    }
                    return Ok(());
                }
                if self.membership.sent.get(sender).is_some_and(|last| {
                    now.saturating_duration_since(*last) < Duration::from_millis(900)
                }) {
                    return Ok(());
                }
                self.membership.sent.insert(sender.into(), now);
                if revision > r.revision {
                    if let Some(msg) = self.have(true) {
                        self.send_control_on(sender, path, &msg).await;
                    }
                } else {
                    let raw = serde_json::to_vec(r)?;
                    let revision = r.revision;
                    let total = raw.len().div_ceil(CHUNK);
                    for (index, part) in raw.chunks(CHUNK).enumerate() {
                        let msg = ControlMessage::MembershipPart {
                            network_id: network_id.clone(),
                            revision,
                            index,
                            total,
                            data: B64.encode(part),
                        };
                        if !self.send_control_on(sender, path, &msg).await {
                            break;
                        }
                    }
                }
            }
            ControlMessage::MembershipPart {
                network_id,
                revision,
                index,
                total,
                data,
            } => {
                ensure!(
                    !r.closed
                        && r.network_id == network_id
                        && revision > r.revision
                        && index < total
                        && total <= MAX_CHUNKS,
                    "invalid roster part"
                );
                let bytes = B64.decode(data)?;
                ensure!(
                    !bytes.is_empty()
                        && bytes.len() <= CHUNK
                        && (index + 1 == total || bytes.len() == CHUNK),
                    "invalid part size"
                );
                let slots = &mut self.membership.transfers;
                let transfer = slots.entry(sender.into()).or_insert_with(|| Transfer {
                    revision,
                    parts: vec![None; total],
                    started: now,
                });
                if transfer.revision != revision || transfer.parts.len() != total {
                    *transfer = Transfer {
                        revision,
                        parts: vec![None; total],
                        started: now,
                    };
                }
                transfer.parts[index] = Some(bytes);
                if transfer.parts.iter().any(Option::is_none) {
                    return Ok(());
                }
                let raw: Vec<u8> = slots
                    .remove(sender)
                    .unwrap()
                    .parts
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect();
                ensure!(raw.len() <= MAX_BYTES, "roster too large");
                let next: Roster = serde_json::from_slice(&raw)?;
                ensure!(
                    next.network_id == network_id && next.revision == revision,
                    "roster mismatch"
                );
                next.verify()?;
                next.check_import(&self.config, &self.identity, &r.owner_key)?;
                self.install_roster(next).await?;
                if let Some(msg) = self.have(true) {
                    self.send_control_on(sender, path, &msg).await;
                }
            }
            ControlMessage::MembershipProposal {
                network_id,
                revision,
                change,
            } => {
                ensure!(
                    r.network_id == network_id
                        && r.revision == revision
                        && self.enrollment_ready(sender),
                    "stale proposal"
                );
                let actor = format_public_key(&self.config.peers[sender].pubkey);
                let next = r.change(&self.identity, &actor, change)?;
                self.install_roster(next).await?;
            }
            _ => bail!("unexpected membership message"),
        }
        Ok(())
    }
}
