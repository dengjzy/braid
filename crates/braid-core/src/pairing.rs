//! One-use invitations over LAN or a user-selected DERP mailbox.
use crate::{
    config::BraidConfig,
    derp,
    identity::{parse_public_key, Identity},
    profile, ticket,
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use chacha20poly1305::{aead::Aead, KeyInit, XChaCha20Poly1305};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, watch, Semaphore},
    task::JoinSet,
    time::{timeout, Duration},
};

use std::net::{Ipv4Addr, SocketAddr};
const TTL: u64 = 180;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn local(path: &Path) -> Result<(String, Identity)> {
    let cfg = BraidConfig::load(path)?;
    ensure!(!cfg.is_managed_network(), "受管网络请通过成员管理批准设备");
    ensure!(cfg.drivers.direct.enabled, "请先启用 Direct");
    let id = Identity::load(cfg.private_key_path(path.parent().context("missing parent")?))?;
    Ok((cfg.node, id))
}
#[derive(Clone, Serialize, Deserialize)]
struct Invite {
    host: String,
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<Remote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offer: Option<Offer>,
    hosts: Vec<std::net::IpAddr>,
    port: u16,
    data: u16,
    secret: String,
    until: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Offer {
    free: Ipv4Addr,
    used: String,
}
impl Offer {
    fn new(cfg: &BraidConfig) -> Option<Self> {
        let used = std::iter::once(cfg.overlay.ip)
            .chain(cfg.peers.values().map(|p| p.ip))
            .collect::<std::collections::HashSet<_>>();
        let free = cfg.overlay.cidr.hosts().find(|ip| !used.contains(ip))?;
        // A false positive only moves a new phone to another free address.
        let mut bits = [0u8; 64];
        for ip in used {
            let i = u32::from(ip) as usize % 512;
            bits[i / 8] |= 1 << (i % 8);
        }
        Some(Self {
            free,
            used: B64.encode(bits),
        })
    }
}
struct Staged {
    file: tempfile::NamedTempFile,
    original: String,
    target: PathBuf,
}
impl Staged {
    fn prepare(path: &Path, inv: &Invite) -> Result<Option<Self>> {
        let Some(offer) = &inv.offer else {
            return Ok(None);
        };
        let original = std::fs::read_to_string(path)?;
        let cfg = BraidConfig::from_yaml(&original)?;
        let bits = B64.decode(&offer.used)?;
        ensure!(bits.len() == 64, "地址提示无效");
        let i = u32::from(cfg.overlay.ip) as usize % 512;
        if !cfg.peers.is_empty()
            || !cfg.node.starts_with("mobile-")
            || bits[i / 8] & (1 << (i % 8)) == 0
            || cfg.overlay.ip == offer.free
        {
            return Ok(None);
        }
        ensure!(
            cfg.peers.is_empty()
                && cfg.node.starts_with("mobile-")
                && cfg.overlay.cidr.contains(&offer.free)
                && offer.free != cfg.overlay.cidr.network()
                && offer.free != cfg.overlay.cidr.broadcast(),
            "地址可能冲突，请检查本机地址"
        );
        let mut doc: serde_yaml::Value = serde_yaml::from_str(&original)?;
        doc["overlay"]["ip"] = serde_yaml::to_value(offer.free)?;
        let file = tempfile::NamedTempFile::new_in(path.parent().context("missing directory")?)?;
        std::fs::write(file.path(), serde_yaml::to_string(&doc)?)?;
        Ok(Some(Self {
            file,
            original,
            target: path.into(),
        }))
    }
    fn commit(&self) -> Result<()> {
        let _guard = crate::config::config_edit_lock();
        ensure!(
            std::fs::read_to_string(&self.target)? == self.original,
            "配置已变化，请重新扫码"
        );
        crate::config::rewrite(&self.target, &std::fs::read_to_string(self.file.path())?)?;
        Ok(())
    }
}
impl Invite {
    fn parse(code: &str) -> Result<Self> {
        ensure!(code.len() < 1800, "无效配对码");
        let v: Self = serde_json::from_slice(
            &B64.decode(
                code.strip_prefix("braid4:")
                    .or_else(|| code.strip_prefix("braid5:"))
                    .context("需要一次性配对码")?,
            )?,
        )?;
        ensure!(
            v.until > now() && v.until <= now() + TTL + 60,
            "二维码过期或系统时间有误，请重新生成"
        );
        ensure!(
            v.host.len() <= 63
                && v.host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            "设备名称无效"
        );
        if let Some(remote) = &v.remote {
            remote.check()?;
            ensure!(
                code.starts_with("braid5:") || v.hosts.is_empty(),
                "混合邀请无效"
            );
        }
        if v.hosts.is_empty() {
            ensure!(v.remote.is_some() && v.port == 0 && v.data == 0, "缺少地址");
        } else {
            ensure!(
                !v.hosts.is_empty()
                    && v.hosts.len() <= 16
                    && v.hosts.iter().all(|ip| match ip {
                        std::net::IpAddr::V4(v) => v.is_private(),
                        std::net::IpAddr::V6(v) =>
                            code.starts_with("braid5:") && ticket::usable_v6(*v),
                    })
                    && v.port != 0
                    && v.data != 0,
                "请使用局域网配对码"
            );
        }
        parse_public_key(&v.key)?;
        ensure!(B64.decode(&v.secret)?.len() == 32, "配对码无效");
        Ok(v)
    }
    fn mobile(&self) -> Identity {
        Identity::from_seed(
            Sha256::digest([b"braid4-client".as_slice(), self.secret.as_bytes()].concat()).into(),
        )
    }
    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Sha256::digest(
            [b"braid4-box".as_slice(), self.secret.as_bytes()].concat(),
        ))
    }
    fn seal(&self, msg: &Message) -> Result<Vec<u8>> {
        let nonce = rand::random::<[u8; 24]>();
        let bytes = self
            .cipher()
            .encrypt((&nonce).into(), serde_json::to_vec(msg)?.as_slice())
            .map_err(|_| anyhow::anyhow!("encrypt"))?;
        Ok([nonce.as_slice(), &bytes].concat())
    }
    fn open(&self, bytes: &[u8]) -> Result<Message> {
        ensure!((41..=8192).contains(&bytes.len()), "invalid frame");
        let clear = self
            .cipher()
            .decrypt(bytes[..24].into(), &bytes[24..])
            .map_err(|_| anyhow::anyhow!("decrypt"))?;
        Ok(serde_json::from_slice(&clear)?)
    }
}
#[derive(Serialize, Deserialize)]
struct Message {
    kind: String,
    request: String,
    card: String,
    signature: String,
}
impl Message {
    fn signed(kind: &str, code: &str, request: &str, card: String, id: &Identity) -> Self {
        let mut msg = Self {
            kind: kind.into(),
            request: request.into(),
            card,
            signature: String::new(),
        };
        msg.signature = B64.encode(id.sign(&msg.bytes(code)).to_bytes());
        msg
    }
    fn bytes(&self, code: &str) -> Vec<u8> {
        serde_json::to_vec(&("braid4", code, &self.kind, &self.request, &self.card)).unwrap()
    }
    fn verify(&self, code: &str, pk: &str) -> Result<()> {
        parse_public_key(pk)?.verify_strict(
            &self.bytes(code),
            &ed25519_dalek::Signature::from_slice(&B64.decode(&self.signature)?)?,
        )?;
        Ok(())
    }
}
fn compare(code: &str, card: &str) -> String {
    let digest = Sha256::digest([code.as_bytes(), card.as_bytes()].concat());
    format!(
        "{:06}",
        u32::from_be_bytes(digest[..4].try_into().unwrap()) % 1_000_000
    )
}
async fn read_frame(stream: &mut TcpStream, inv: &Invite) -> Result<Message> {
    let n = stream.read_u16().await? as usize;
    ensure!((41..=8192).contains(&n), "invalid frame");
    let mut buf = vec![0; n];
    stream.read_exact(&mut buf).await?;
    inv.open(&buf)
}
async fn send_frame(stream: &mut TcpStream, inv: &Invite, msg: &Message) -> Result<()> {
    let bytes = inv.seal(msg)?;
    stream.write_u16(bytes.len().try_into()?).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}
fn lan_peer(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => {
            let bits = ip.segments()[0];
            bits & 0xfe00 == 0xfc00 || bits & 0xffc0 == 0xfe80
        }
    }
}
pub fn preview(path: &Path, code: &str) -> Result<String> {
    let inv = Invite::parse(code)?;
    let staged = Staged::prepare(path, &inv)?;
    let path = staged.as_ref().map_or(path, |s| s.file.path());
    let (_, id) = local(path)?;
    ensure!(inv.key != id.public_key_string(), "不能添加自己");
    if let Some(remote) = &inv.remote {
        return Ok(format!(
            "{} · {}\n中继 {}\nSTUN {}",
            inv.host,
            compare(code, &profile::card(path)?),
            remote.origin,
            remote.stun.join(", ")
        ));
    }
    Ok(format!(
        "{} · {}",
        inv.host,
        compare(code, &profile::card(path)?)
    ))
}
pub async fn join(
    path: &Path,
    code: &str,
    engine: Option<crate::engine::EngineHandle>,
) -> Result<String> {
    let inv = Invite::parse(code)?;
    let staged = Staged::prepare(path, &inv)?;
    let path = staged.as_ref().map_or(path, |s| s.file.path());
    let (_, id) = local(path)?;
    ensure!(
        engine.is_none() || staged.is_none(),
        "请先断开连接再自动分配地址"
    );
    let request = B64.encode(rand::random::<[u8; 32]>());
    let msg = Message::signed("request", code, &request, profile::card(path)?, &id);
    let wait = Duration::from_secs(inv.until.saturating_sub(now()).min(TTL));
    timeout(wait, async {
        if let Some(remote) = inv.remote.as_ref().filter(|_| inv.hosts.is_empty()) {
            return remote_join(path, staged.as_ref(), code, &inv, remote, &id, msg, engine).await;
        }
        let mut attempts = tokio::task::JoinSet::new();
        for &ip in &inv.hosts {
            let addr = SocketAddr::from((ip, inv.port));
            attempts.spawn(async move { TcpStream::connect(addr).await });
        }
        let stream = timeout(
            Duration::from_secs(if inv.remote.is_some() { 2 } else { 6 }),
            async {
                while let Some(result) = attempts.join_next().await {
                    if let Ok(Ok(s)) = result {
                        return Some(s);
                    }
                }
                None
            },
        )
        .await
        .ok()
        .flatten();
        if stream.is_none() {
            if let Some(remote) = &inv.remote {
                return remote_join(path, staged.as_ref(), code, &inv, remote, &id, msg, engine)
                    .await;
            }
        }
        let mut stream =
            stream.context("无法连接电脑，请检查是否在同一局域网、二维码是否有效及防火墙设置")?;
        attempts.abort_all();
        send_frame(&mut stream, &inv, &msg).await?;
        let reply = read_frame(&mut stream, &inv)
            .await
            .context("配对中断，请重新扫码")?;
        reply.verify(code, &inv.key)?;
        ensure!(
            reply.request == request && reply.kind == "approved",
            "电脑已拒绝本次加入"
        );
        let (mut peer, _) = profile::verify_card(path, &reply.card)?;
        ensure!(
            peer.public_key == inv.key && peer.node == inv.host,
            "电脑身份不匹配"
        );
        peer.direct = vec![SocketAddr::new(stream.peer_addr()?.ip(), inv.data)];
        let mut hot_added = false;
        if let Some(remote) = &inv.remote {
            if let Some(handle) = &engine {
                // Persist the LAN endpoint first; accept_mobile then adds the
                // relay route and hot-adds the peer in one engine update.
                let original = std::fs::read_to_string(path)?;
                ticket::merge_peer(path, &peer)?;
                if let Err(error) = handle
                    .accept_mobile(path.into(), reply.card.clone(), Some(remote.clone()))
                    .await
                {
                    let _lock = crate::config::config_edit_lock();
                    if BraidConfig::load(path).is_ok_and(|c| !c.is_managed_network()) {
                        let _ = crate::config::rewrite(path, &original);
                    }
                    return Err(error);
                }
                hot_added = true;
            } else {
                profile::accept_remote(path, &reply.card, remote)?;
                ticket::merge_peer(path, &peer)?;
            }
        } else {
            ticket::merge_peer(path, &peer)?;
        }
        if let Some(handle) = engine {
            if !hot_added {
                let cfg = BraidConfig::load(path)?;
                let saved = cfg.peers.get(&peer.node).context("设备配置已变化")?;
                handle
                    .hot_add_peer(peer.node.clone(), saved.clone())
                    .await?;
            }
        }
        if let Some(stage) = &staged {
            stage.commit()?;
        }
        let ack = Message::signed("saved", code, &request, String::new(), &id);
        let _ = send_frame(&mut stream, &inv, &ack).await;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("确认超时，请重新扫码")??;
    Ok(inv.host)
}

#[derive(Clone, Serialize)]
pub(crate) struct Pending {
    pub name: String,
    pub ip: String,
    pub check: String,
    pub id: String,
    #[serde(skip)]
    pub card: String,
    #[serde(skip)]
    pub remote: Option<Remote>,
}
#[derive(Clone, Default)]
pub(crate) struct Progress {
    pub pending: Option<Pending>,
    pub state: &'static str,
}
pub(crate) struct Session {
    pub code: String,
    pub control: String,
    pub until: u64,
    pub progress: watch::Receiver<Progress>,
    pub decision: Option<oneshot::Sender<bool>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Session {
    pub fn expired(&self) -> bool {
        self.until <= now() || self.task.is_finished()
    }
    pub fn new(path: PathBuf, listen: SocketAddr, mut remote: Option<Remote>) -> Result<Self> {
        let key = Identity::generate();
        if let Some(r) = &mut remote {
            r.check()?;
            r.mailbox = derp::public(&key);
        }
        let (host, id) = local(&path)?;
        let cfg = BraidConfig::load(&path)?;
        let mut hosts = Vec::new();
        for address in ticket::local_direct_endpoints(listen, cfg.overlay.cidr) {
            if let std::net::IpAddr::V4(ip) = address.ip() {
                if ip.is_private() && (listen.ip().is_unspecified() || listen.ip() == address.ip())
                {
                    hosts.push(ip.into());
                }
            } else {
                hosts.push(address.ip());
            }
        }
        hosts.truncate(16);
        ensure!(
            remote.is_some() || !hosts.is_empty() && listen.port() != 0,
            "请先连接局域网"
        );
        let has6 = hosts.iter().any(std::net::IpAddr::is_ipv6);
        let socket = if has6 {
            let sock = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, None)?;
            sock.set_only_v6(false)?;
            sock.bind(&SocketAddr::from(([0u16; 8], 0)).into())?;
            sock.listen(16)?;
            std::net::TcpListener::from(sock)
        } else {
            std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?
        };
        socket.set_nonblocking(true)?;
        let listener = TcpListener::from_std(socket)?;
        let until = now() + TTL;
        let inv = Invite {
            offer: Offer::new(&cfg),
            host,
            key: id.public_key_string(),
            remote: remote.clone(),
            port: if hosts.is_empty() {
                0
            } else {
                listener.local_addr()?.port()
            },
            data: if hosts.is_empty() { 0 } else { listen.port() },
            hosts,
            secret: B64.encode(rand::random::<[u8; 32]>()),
            until,
        };
        let code = format!(
            "{}:{}",
            if remote.is_some() || has6 {
                "braid5"
            } else {
                "braid4"
            },
            B64.encode(serde_json::to_vec(&inv)?)
        );
        Invite::parse(&code)?;

        let (decision, answer) = oneshot::channel::<bool>();
        let (tx, progress) = watch::channel(Progress {
            state: "connecting",
            pending: None,
        });
        let worker_code = code.clone();
        let task = tokio::spawn(async move {
            let code = worker_code;
            let answer = std::sync::Mutex::new(Some(answer));
            let lan_claimed = AtomicBool::new(false);
            let relay_claimed = AtomicBool::new(false);
            let lan = async {
                if inv.hosts.is_empty() {
                    return std::future::pending().await;
                }
                tx.send_replace(Progress {
                    state: "waiting",
                    pending: None,
                });
                let (found_tx, mut found_rx) =
                    mpsc::channel::<(Pending, TcpStream, String)>(4);
                let permits = Arc::new(Semaphore::new(16));
                let mut handshakes = JoinSet::new();
                let (pending, mut stream, phone_key) = loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            match accepted {
                                Ok((mut stream, addr)) => {
                                    if !lan_peer(addr.ip()) {
                                        continue;
                                    }
                                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                                        continue;
                                    };
                                    let tx = found_tx.clone();
                                    let path = path.clone();
                                    let inv = inv.clone();
                                    let code = code.clone();
                                    handshakes.spawn(async move {
                                        let _permit = permit;
                                        let verified = timeout(Duration::from_secs(2), async {
                                            let msg = read_frame(&mut stream, &inv).await?;
                                            if msg.kind != "request" || msg.request.len() != 43 {
                                                anyhow::bail!("invalid pairing request");
                                            }
                                            let (peer, _) = profile::verify_card(&path, &msg.card)?;
                                            if msg.verify(&code, &peer.public_key).is_err() {
                                                anyhow::bail!("bad pairing signature");
                                            }
                                            Ok::<_, anyhow::Error>((msg, peer))
                                        })
                                        .await;
                                        if let Ok(Ok((msg, peer))) = verified {
                                            let pending = Pending {
                                                name: peer.node,
                                                ip: peer.overlay_ip.to_string(),
                                                check: compare(&code, &msg.card),
                                                id: msg.request,
                                                card: msg.card,
                                                remote: inv.remote.clone(),
                                            };
                                            let _ = tx.send((pending, stream, peer.public_key)).await;
                                        }
                                    });
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "LAN pairing accept failed");
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                            }
                        }
                        Some(_) = handshakes.join_next(), if !handshakes.is_empty() => {}
                        Some(found) = found_rx.recv() => break found,
                    }
                };
                handshakes.abort_all();
                let request = pending.id.clone();
                let Some(answer) = answer.lock().unwrap().take() else {
                    return std::future::pending().await;
                };
                lan_claimed.store(true, Ordering::SeqCst);
                tx.send_replace(Progress {
                    state: "pending",
                    pending: Some(pending.clone()),
                });
                drop(listener);
                let mut byte = [0; 1];
                let approved = tokio::select! {
                    result=answer=>result?,
                    _=stream.read(&mut byte)=>anyhow::bail!("手机已取消"),
                };
                let kind = if approved { "approved" } else { "denied" };
                let card = if approved {
                    profile::card(&path)?
                } else {
                    String::new()
                };
                send_frame(
                    &mut stream,
                    &inv,
                    &Message::signed(kind, &code, &request, card, &id),
                )
                .await?;
                if approved {
                    let ack =
                        timeout(Duration::from_secs(8), read_frame(&mut stream, &inv)).await??;
                    ack.verify(&code, &phone_key)?;
                    ensure!(
                        ack.kind == "saved" && ack.request == request,
                        "missing receipt"
                    );
                }
                tx.send_replace(Progress {
                    state: kind,
                    pending: Some(pending),
                });
                Ok::<(), anyhow::Error>(())
            };
            let relay = async {
                let Some(remote) = remote else {
                    return std::future::pending().await;
                };
                if inv.hosts.is_empty() {
                    tx.send_replace(Progress {
                        state: "waiting",
                        pending: None,
                    });
                }
                let link = remote.link(&key, derp::public(&inv.mobile()))?;
                let client = timeout(Duration::from_secs(15), link.connect()).await??;
                let (pending, pk) = loop {
                    let (from, b) = client.recv_one().await?;
                    if from != link.remote {
                        continue;
                    }
                    let Ok(msg) = inv.open(b.as_ref()) else {
                        continue;
                    };
                    if msg.kind != "request" || msg.request.len() != 43 {
                        continue;
                    }
                    let Ok((peer, _)) = profile::verify_card(&path, &msg.card) else {
                        continue;
                    };
                    if msg.verify(&code, &peer.public_key).is_err() {
                        continue;
                    }
                    break (
                        Pending {
                            name: peer.node,
                            ip: peer.overlay_ip.to_string(),
                            check: compare(&code, &msg.card),
                            id: msg.request,
                            card: msg.card,
                            remote: Some(remote),
                        },
                        peer.public_key,
                    );
                };
                let Some(answer) = answer.lock().unwrap().take() else {
                    return std::future::pending().await;
                };
                relay_claimed.store(true, Ordering::SeqCst);
                tx.send_replace(Progress {
                    state: "pending",
                    pending: Some(pending.clone()),
                });
                let approved = answer.await?;
                let kind = if approved { "approved" } else { "denied" };
                let card = if approved {
                    profile::card(&path)?
                } else {
                    String::new()
                };
                let frame = inv.seal(&Message::signed(kind, &code, &pending.id, card, &id))?;
                let mut retry = tokio::time::interval(Duration::from_millis(700));
                timeout(Duration::from_secs(13),async{
                    loop{
                        tokio::select!{
                            _=retry.tick()=>{
                                client.send_one(link.remote.clone(),&frame).await?;
                                if !approved{break}
                            }
                            item=client.recv_one()=>{
                                let(from,b)=item?;
                                if from!=link.remote{continue}
                                let Ok(ack)=inv.open(b.as_ref()) else{continue};
                                if ack.kind=="saved" && ack.request==pending.id && ack.verify(&code,&pk).is_ok(){break}
                            }
                        }
                    }
                    Ok::<(),anyhow::Error>(())
                }).await??;
                tx.send_replace(Progress {
                    state: kind,
                    pending: Some(pending),
                });
                Ok::<(), anyhow::Error>(())
            };

            let state = match timeout(
                Duration::from_secs(TTL),
                race_transports(
                    lan,
                    relay,
                    &lan_claimed,
                    &relay_claimed,
                    !inv.hosts.is_empty(),
                ),
            )
            .await
            {
                Ok(Ok(())) => return,
                Ok(Err(_)) => "failed",
                Err(_) => "expired",
            };
            tx.send_replace(Progress {
                state,
                pending: None,
            });
        });
        Ok(Self {
            code,
            control: B64.encode(rand::random::<[u8; 24]>()),
            until,
            progress,
            decision: Some(decision),
            task,
        })
    }
}

async fn race_transports<L, R>(
    lan: L,
    relay: R,
    lan_claimed: &AtomicBool,
    relay_claimed: &AtomicBool,
    has_lan: bool,
) -> Result<()>
where
    L: std::future::Future<Output = Result<()>>,
    R: std::future::Future<Output = Result<()>>,
{
    tokio::pin!(lan, relay);
    tokio::select! {
        result=&mut lan=>{
            if result.is_err() && relay_claimed.load(Ordering::SeqCst) {
                relay.await
            } else {
                result
            }
        },
        result=&mut relay=>{
            if result.is_err()
                && (lan_claimed.load(Ordering::SeqCst)
                    || (!relay_claimed.load(Ordering::SeqCst) && has_lan))
            {
                lan.await
            } else {
                result
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Remote {
    pub origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<String>,
    pub stun: Vec<String>,
    #[serde(default)]
    mailbox: String,
}
impl Remote {
    fn check(&self) -> Result<()> {
        let (url, _) = derp::validate_origin(&self.origin)?;
        ensure!(
            self.origin.len() < 256
                && url
                    .domain()
                    .is_some_and(|d| d.contains('.') && !d.ends_with(".local")),
            "请输入 HTTPS 中继域名"
        );
        derp::origins(&self.origin, &self.backups)?;
        for backup in &self.backups {
            let url = derp::validate_origin(backup)?.0;
            ensure!(backup.len() < 256 && url.domain().is_some_and(|d| d.contains('.') && !d.ends_with(".local")), "无效的备用中继域名");
        }
        ensure!(self.stun.len() <= 5, "最多五个 STUN 地址");
        for addr in &self.stun {
            let (host, port) = addr.rsplit_once(':').context("请输入 STUN 域名:端口")?;
            ensure!(
                host.contains('.')
                    && host.len() < 128
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                    && port.parse::<u16>()? > 0,
                "无效的 STUN 地址"
            );
        }
        Ok(())
    }
    fn link(&self, local: &Identity, remote: String) -> Result<derp::Link> {
        derp::Link::new(
            &derp::Route {
                server: self.origin.clone(),
                backups: vec![],
                peer: "pair".into(),
                key: remote,
            },
            local,
        )
    }
}
async fn remote_join(
    path: &Path,
    staged: Option<&Staged>,
    code: &str,
    inv: &Invite,
    remote: &Remote,
    id: &Identity,
    msg: Message,
    engine: Option<crate::engine::EngineHandle>,
) -> Result<()> {
    let link = remote.link(&inv.mobile(), remote.mailbox.clone())?;
    let client = timeout(Duration::from_secs(15), link.connect())
        .await
        .context("中继连接超时")?
        .context("无法连接中继，请检查手机网络")?;
    let frame = inv.seal(&msg)?;
    let mut retry = tokio::time::interval(Duration::from_secs(2));
    let reply = loop {
        tokio::select! {
            _=retry.tick()=>client.send_one(link.remote.clone(),&frame).await?,
            item=client.recv_one()=>{
                let (from,b)=item?;
                if from!=link.remote{continue}
                let Ok(r)=inv.open(b.as_ref()) else {continue};
                if r.request==msg.request && r.verify(code,&inv.key).is_ok(){break r}
            }
        }
    };
    ensure!(reply.kind == "approved", "电脑已拒绝本次加入");
    let (peer, _) = profile::verify_card(path, &reply.card)?;
    ensure!(
        peer.public_key == inv.key && peer.node == inv.host,
        "电脑身份不匹配"
    );
    if let Some(handle) = engine {
        handle
            .accept_mobile(path.into(), reply.card, Some(remote.clone()))
            .await?;
    } else {
        profile::accept_remote(path, &reply.card, remote)?;
    }
    if let Some(stage) = staged {
        stage.commit()?;
    }
    let ack = inv.seal(&Message::signed(
        "saved",
        code,
        &msg.request,
        String::new(),
        id,
    ))?;
    for _ in 0..3 {
        let _ = client.send_one(link.remote.clone(), &ack).await;
        tokio::time::sleep(Duration::from_millis(90)).await;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_expired_or_corrupted_invites_and_rebound_decisions() {
        let id = Identity::generate();
        let inv = Invite {
            host: "desktop".into(),
            key: id.public_key_string(),
            remote: None,
            offer: None,
            hosts: vec![Ipv4Addr::new(192, 168, 1, 1).into()],
            port: 10001,
            data: 10002,
            secret: B64.encode([1u8; 32]),
            until: now() - 1,
        };
        let code = format!("braid4:{}", B64.encode(serde_json::to_vec(&inv).unwrap()));
        assert!(Invite::parse(&code).is_err());
        let msg = Message::signed("approved", &code, "req", "card".into(), &id);
        let mut frame = inv.seal(&msg).unwrap();
        let mut decoded = inv.open(&frame).unwrap();
        decoded.verify(&code, &inv.key).unwrap();
        assert!(decoded.verify("different", &inv.key).is_err());
        decoded.request.push('x');
        assert!(decoded.verify(&code, &inv.key).is_err());
        frame[30] ^= 1;
        assert!(inv.open(&frame).is_err());
    }

    #[test]
    fn conflict_is_staged_until_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let path = profile::init(dir.path()).unwrap();
        let cfg = BraidConfig::load(&path).unwrap();
        let inv = Invite {
            host: "test".into(),
            hosts: vec![],
            key: String::new(),
            port: 0,
            data: 0,
            remote: None,
            offer: Offer::new(&cfg),
            secret: String::new(),
            until: now(),
        };
        let stage = Staged::prepare(&path, &inv).unwrap().unwrap();
        assert_eq!(BraidConfig::load(&path).unwrap().overlay.ip, cfg.overlay.ip);
        assert_ne!(
            profile::card(&path).unwrap(),
            profile::card(stage.file.path()).unwrap()
        );
        stage.commit().unwrap();
        assert_ne!(BraidConfig::load(&path).unwrap().overlay.ip, cfg.overlay.ip);
    }
    #[test]
    fn lan_peer_accepts_private_ipv4_and_local_ipv6_only() {
        for addr in ["192.168.1.2", "10.0.0.2", "172.16.0.2", "fc00::1", "fd12::1", "fe80::1"] {
            assert!(lan_peer(addr.parse().unwrap()), "{addr}");
        }
        for addr in ["8.8.8.8", "2001:db8::1", "::1", "::ffff:127.0.0.1"] {
            assert!(!lan_peer(addr.parse().unwrap()), "{addr}");
        }
    }

    #[tokio::test]
    async fn lan_claimed_session_survives_derp_failure_or_timeout() {
        let lan_claimed = AtomicBool::new(false);
        let relay_claimed = AtomicBool::new(false);
        let (failed_tx, failed_rx) = oneshot::channel();
        let result = race_transports(
            async {
                lan_claimed.store(true, Ordering::SeqCst);
                // LAN stays pending on user confirmation; only returns after
                // the relay already failed.
                failed_rx.await.unwrap();
                Ok(())
            },
            async {
                while !lan_claimed.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
                let _ = failed_tx.send(());
                Err(anyhow::anyhow!("DERP connect timed out"))
            },
            &lan_claimed,
            &relay_claimed,
            true,
        )
        .await;
        assert!(result.is_ok(), "DERP failure aborted claimed LAN session");

        let lan_claimed = AtomicBool::new(false);
        let relay_claimed = AtomicBool::new(false);
        let (failed_tx, failed_rx) = oneshot::channel();
        let result = race_transports(
            async {
                while !relay_claimed.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
                let _ = failed_tx.send(());
                Err(anyhow::anyhow!("LAN phone disconnected"))
            },
            async {
                relay_claimed.store(true, Ordering::SeqCst);
                failed_rx.await.unwrap();
                Ok(())
            },
            &lan_claimed,
            &relay_claimed,
            true,
        )
        .await;
        assert!(result.is_ok(), "LAN failure aborted claimed DERP session");
    }

    #[tokio::test]
    async fn lan_pairing_confirmation_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = profile::init(&dir.path().join("desktop")).unwrap();
        let phone = profile::init(&dir.path().join("phone")).unwrap();
        let mut session = Session::new(
            desktop.clone(),
            SocketAddr::from(([0, 0, 0, 0], 7733)),
            None,
        )
        .unwrap();
        let mut progress = session.progress.clone();
        let join = tokio::spawn({
            let code = session.code.clone();
            let phone = phone.clone();
            async move { join(&phone, &code, None).await }
        });
        timeout(Duration::from_secs(5), async {
            loop {
                if progress.borrow().state == "pending" {
                    break;
                }
                progress.changed().await.unwrap();
            }
        })
        .await
        .expect("LAN request should become pending");
        session
            .decision
            .take()
            .unwrap()
            .send(true)
            .expect("decision delivered");
        let host = timeout(Duration::from_secs(5), join)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(host, BraidConfig::load(&desktop).unwrap().node);
        timeout(Duration::from_secs(5), async {
            loop {
                if progress.borrow().state == "approved" {
                    break;
                }
                progress.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let cfg = BraidConfig::load(&phone).unwrap();
        assert_eq!(cfg.peers.len(), 1);
        assert_eq!(cfg.peers.values().next().unwrap().ip, BraidConfig::load(&desktop).unwrap().overlay.ip);
    }

    #[test]
    fn ipv6_candidates_exclude_scoped_and_mapped_addresses() {
        for addr in ["::", "::1", "fe80::1", "ff02::1", "::ffff:127.0.0.1"] {
            assert!(!ticket::usable_v6(addr.parse().unwrap()));
        }
        for addr in ["fd01::1", "2001:db8::1"] {
            assert!(ticket::usable_v6(addr.parse().unwrap()));
        }
    }
    #[test]
    fn lan_invites_require_private_hosts_and_both_ports() {
        let mut inv = Invite {
            host: "desk".into(),
            key: Identity::generate().public_key_string(),
            remote: None,
            offer: None,
            hosts: vec![Ipv4Addr::new(192, 168, 1, 2).into()],
            port: 10444,
            data: 7733,
            secret: B64.encode([7u8; 32]),
            until: now() + TTL,
        };
        let valid = |v: &Invite| {
            Invite::parse(&format!(
                "braid4:{}",
                B64.encode(serde_json::to_vec(v).unwrap())
            ))
            .is_ok()
        };
        assert!(valid(&inv));
        inv.hosts.push(Ipv4Addr::new(203, 0, 113, 1).into());
        assert!(!valid(&inv));
        inv.hosts.clear();
        assert!(!valid(&inv));
        inv.hosts.push(Ipv4Addr::LOCALHOST.into());
        assert!(!valid(&inv));
        inv.hosts[0] = Ipv4Addr::new(10, 0, 0, 1).into();
        inv.port = 0;
        assert!(!valid(&inv));
        inv.port = 10001;
        inv.data = 0;
        assert!(!valid(&inv));
    }

    #[test]
    fn phone_defaults_do_not_configure_external_services() {
        let dir = tempfile::tempdir().unwrap();
        let path = profile::init(dir.path()).unwrap();
        let cfg = BraidConfig::load(path).unwrap();
        let direct = cfg.drivers.direct;
        assert!(direct.enabled);
        assert!(direct.stun.is_none() && direct.derp.is_none() && direct.relay_server.is_none());
    }

    #[test]
    fn online_route_is_explicit_signed_and_cannot_replace_an_existing_peer() {
        let dir = tempfile::tempdir().unwrap();
        let a = profile::init(&dir.path().join("a")).unwrap();
        let b = profile::init(&dir.path().join("b")).unwrap();
        let c = profile::init(&dir.path().join("c")).unwrap();
        let mut remote = Remote {
            origin: "http://relay.example.org".into(),
            backups: vec![],
            stun: vec![],
            mailbox: String::new(),
        };
        assert!(remote.check().is_err());
        remote.origin = "https://relay.example.org".into();
        remote.backups = vec!["https://RELAY.example.org:443/".into()];
        assert!(remote.check().is_err());
        remote.backups = vec!["https://b.example.org".into(), "https://c.example.org".into(), "https://d.example.org".into()];
        assert!(remote.check().is_err());
        remote.backups.pop();
        remote.stun = vec!["stun.example.org:0".into()];
        assert!(remote.check().is_err());
        remote.stun = vec!["a.example.org:3478".into(), "b.example.org:3478".into()];
        remote.check().unwrap();
        let card = profile::card(&b).unwrap();
        assert!(profile::accept_remote(&a, &format!("{card}x"), &remote).is_err());
        let route = profile::accept_remote(&a, &card, &remote).unwrap();
        assert_eq!(route.server, remote.origin);
        assert_eq!(route.backups, remote.backups);
        assert_eq!(BraidConfig::load(&a).unwrap().drivers.direct.derp.unwrap().backups, remote.backups);
        let cfg = BraidConfig::load(&a).unwrap();
        assert_eq!(cfg.drivers.direct.stun_servers, remote.stun);
        let before = std::fs::read(&a).unwrap();
        assert!(profile::accept_remote(&a, &card, &remote).is_err());
        assert_eq!(before, std::fs::read(&a).unwrap());
        let saved = cfg.drivers.direct.stun_servers;
        remote.stun = vec!["other.example.org:3478".into()];
        let second = profile::accept_remote(&a, &profile::card(&c).unwrap(), &remote).unwrap();
        assert_eq!(BraidConfig::load(&a).unwrap().drivers.direct.stun_servers, saved);

        BraidConfig::apply_driver_edit(
            &b,
            &crate::config::DriverEdit {
                stun_enabled: Some(false),
                ..Default::default()
            },
        ).unwrap();
        profile::accept_remote(&b, &profile::card(&c).unwrap(), &remote).unwrap();
        let disabled = BraidConfig::load(&b).unwrap().drivers.direct;
        assert!(!disabled.uses_stun());
        assert!(disabled.stun_servers.is_empty());
        assert_eq!(
            BraidConfig::load(&a)
                .unwrap()
                .drivers
                .direct
                .relays()
                .count(),
            2
        );
        assert!(BraidConfig::remove_peer(&a, &route.peer).unwrap());
        let direct = BraidConfig::load(&a).unwrap().drivers.direct;
        assert_eq!(direct.relays().next().unwrap().peer, second.peer);
        assert_eq!(direct.relays().count(), 1);
    }
}
