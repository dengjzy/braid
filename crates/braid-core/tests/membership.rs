//! End-to-end membership over encrypted loopback Direct sessions. No system TUN.
use braid_core::config::BraidConfig;
use braid_core::engine::{BraidEngine, EngineOptions};
use braid_core::identity::Identity;
use braid_core::ticket::Ticket;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

struct Node {
    dir: TempDir,
    engine: BraidEngine,
    key: String,
    port: ChannelPacketPort,
}

impl Node {
    async fn new(name: &str, index: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Identity::from_seed([index; 32])
            .write(dir.path().join("identity.key"))
            .unwrap();
        let mut file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        writeln!(
            file,
            "node: {name}
overlay: {{cidr: 10.173.0.0/16, ip: 10.173.0.{index}}}
exit_node: {{local_proxy_listen: null}}
drivers:
  direct: {{enabled: true, listen: '127.0.0.1:0', stun_enabled: false}}
peers: {{}}"
        )
        .unwrap();
        file.persist_noclobber(dir.path().join("braid.yaml"))
            .unwrap();
        Self::boot(dir).await
    }

    async fn boot(dir: TempDir) -> Self {
        let path = dir.path().join("braid.yaml");
        let identity = Identity::load(dir.path().join("identity.key")).unwrap();
        let key = identity.public_key_string();
        let config = BraidConfig::load(&path).unwrap();
        let (device, port) = ChannelPacketDevice::new(config.overlay.mtu, 32);
        let options = EngineOptions {
            config_path: Some(path),
            libraries: Default::default(),
            ..Default::default()
        };
        let engine = BraidEngine::start(config, identity, Arc::new(device), options)
            .await
            .unwrap();
        Self {
            dir,
            engine,
            key,
            port,
        }
    }

    fn config(&self) -> BraidConfig {
        BraidConfig::load(self.dir.path().join("braid.yaml")).unwrap()
    }

    fn ticket(&self) -> String {
        Ticket::of(
            &self.config(),
            self.key.clone(),
            vec![self.engine.direct_addr().unwrap()],
        )
        .encode()
    }

    async fn apply(&self, request: Value) -> Value {
        self.engine.handle().membership(request).await.unwrap()
    }

    async fn reject(&self, request: Value) {
        assert!(self.engine.handle().membership(request).await.is_err());
    }

    async fn status(&self) -> Value {
        self.apply(json!({"action":"status"})).await
    }

    async fn synced(&self, revision: u64) -> Value {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let status = self.status().await;
                if status["revision"] == revision && status["pending"] == 0 {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{} did not converge at revision {revision}",
                self.config().node
            )
        })
    }

    // Membership confirmation and route selection progress independently.
    async fn wait_routed(&self, name: &str) {
        let handle = self.engine.handle();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let status = handle.status().await.unwrap();
                let peer = &status.peers[name];
                if peer.session_ids.is_some() && peer.links.iter().any(|l| l.primary) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no route to {name}"));
    }

    async fn restart(self) -> Self {
        self.engine.shutdown().await.unwrap();
        Self::boot(self.dir).await
    }
}

#[tokio::test]
async fn import_requires_independent_owner_trust_and_persists_across_restart() {
    let owner = Node::new("hub", 11).await;
    let peer = Node::new("desk", 12).await;
    assert_eq!(owner.status().await["mode"], "personal");
    owner.reject(json!({"action":"create"})).await;
    let created = owner.apply(json!({"action":"create","revision":0})).await;
    assert_eq!(created["role"], "owner");
    assert_eq!(created["revision"], 1);
    owner
        .reject(json!({"action":"add","revision":0,"ticket":peer.ticket()}))
        .await;
    owner
        .apply(json!({"action":"add","revision":1,"ticket":peer.ticket()}))
        .await;
    let export = owner.apply(json!({"action":"export","revision":2})).await;
    let code = &export["code"];
    let preview = peer
        .apply(json!({"action":"inspect","revision":0,"code":code}))
        .await;
    assert_eq!(preview["owner_key"], owner.key);
    assert_eq!(preview["role"], "member");
    for key in [Value::Null, json!(peer.key)] {
        peer.reject(json!({"action":"import","revision":0,"owner_key":key,"code":code}))
            .await;
    }
    assert_eq!(peer.status().await["mode"], "personal");
    assert!(peer.config().peers.is_empty());
    peer.apply(json!({"action":"import","revision":0,"owner_key":owner.key,"code":code}))
        .await;
    owner.synced(2).await;
    peer.synced(2).await;
    let peer = peer.restart().await;
    let restored = peer.synced(2).await;
    assert_eq!(restored["network_id"], created["network_id"]);
    assert_eq!(restored["role"], "member");
    assert_eq!(restored["owner_key"], owner.key);
    assert!(peer.engine.handle().status().await.unwrap().peers["hub"]
        .session_ids
        .is_some());
    peer.engine.shutdown().await.unwrap();
    owner.engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn admin_proposal_revokes_live_member_and_owner_closure_propagates() {
    let owner = Node::new("hub", 21).await;
    let admin = Node::new("desk", 22).await;
    let guest = Node::new("guest", 23).await;
    owner.apply(json!({"action":"create","revision":0})).await;
    owner
        .apply(json!({"action":"add","revision":1,"ticket":admin.ticket()}))
        .await;
    owner
        .apply(json!({"action":"add","revision":2,"ticket":guest.ticket()}))
        .await;
    let export = owner.apply(json!({"action":"export","revision":3})).await;
    for node in [&admin, &guest] {
        node.apply(
            json!({"action":"import","revision":0,"code":export["code"],"owner_key":owner.key}),
        )
        .await;
    }
    for node in [&owner, &admin, &guest] {
        node.synced(3).await;
    }
    let promote = json!({"action":"role","revision":3,"name":"desk","role":"admin"});
    admin.reject(promote.clone()).await;
    admin
        .reject(json!({"action":"revoke","revision":3,"name":"guest"}))
        .await;
    owner.apply(promote).await;
    owner.synced(4).await;
    assert_eq!(admin.synced(4).await["role"], "admin");
    assert_eq!(guest.synced(4).await["role"], "member");
    admin
        .reject(json!({"action":"personal","revision":4}))
        .await;
    admin
        .reject(json!({"action":"role","revision":4,"name":"guest","role":"admin"}))
        .await;
    admin
        .reject(json!({"action":"revoke","revision":4,"name":"hub"}))
        .await;
    admin.wait_routed("guest").await;
    assert!(admin
        .engine
        .handle()
        .ping("guest")
        .await
        .unwrap()
        .fused_ms
        .is_some());
    // The owner session is confirmed. Proposals should work without requiring
    // the operator to prime route selection with a manual ping first.
    assert!(admin.engine.handle().status().await.unwrap().peers["hub"]
        .session_ids
        .is_some());
    let proposal = admin
        .apply(json!({"action":"revoke","revision":4,"name":"guest"}))
        .await;
    assert_eq!(proposal["submitted"], true);
    for node in [&owner, &admin] {
        let current = node.synced(5).await;
        assert_eq!(current["members"].as_array().unwrap().len(), 2);
        assert!(!node.config().peers.contains_key("guest"));
        let handle = node.engine.handle();
        assert!(!handle.status().await.unwrap().peers.contains_key("guest"));
        assert!(handle.ping("guest").await.is_err());
        node.reject(
            json!({"action":"import","revision":5,"code":export["code"],"owner_key":owner.key}),
        )
        .await;
    }
    admin.wait_routed("hub").await;
    assert!(admin
        .engine
        .handle()
        .ping("hub")
        .await
        .unwrap()
        .fused_ms
        .is_some());
    guest.engine.shutdown().await.unwrap();
    owner.apply(json!({"action":"personal","revision":5})).await;
    for node in [&owner, &admin] {
        let status = node.synced(6).await;
        assert_eq!(status["mode"], "personal");
        assert!(status["role"].is_null());
    }
    let admin = admin.restart().await;
    let restored = admin.status().await;
    assert_eq!(restored["mode"], "personal");
    assert_eq!(restored["revision"], 6);
    assert!(!admin.config().peers.contains_key("guest"));
    admin
        .reject(json!({"action":"import","revision":6,"code":export["code"],"owner_key":owner.key}))
        .await;
    admin.engine.shutdown().await.unwrap();
    owner.engine.shutdown().await.unwrap();
}

#[path = "common/packets.rs"]
#[allow(dead_code)]
mod packets;

async fn pair_local(node: &Node, remote: &Node) {
    let ticket = Ticket::decode(&remote.ticket()).unwrap();
    braid_core::ticket::merge_peer(&node.dir.path().join("braid.yaml"), &ticket).unwrap();
    let peer = node.config().peers[&ticket.node].clone();
    node.engine
        .handle()
        .hot_add_peer(ticket.node, peer)
        .await
        .unwrap();
}

async fn check_traffic(owner: &mut Node, peer: &mut Node, id: u16, allowed: bool) {
    use packets::{icmp, LAPTOP, NAS};
    use tokio::time::timeout;
    let outbound = icmp(NAS, LAPTOP, id, 8);
    let inbound = icmp(LAPTOP, NAS, id, 8);
    owner.port.send(outbound.clone()).await.unwrap();
    peer.port.send(inbound.clone()).await.unwrap();
    if allowed {
        let timeout_at = Duration::from_secs(3);
        assert_eq!(
            timeout(timeout_at, peer.port.recv()).await.unwrap(),
            Some(outbound)
        );
        assert_eq!(
            timeout(timeout_at, owner.port.recv()).await.unwrap(),
            Some(inbound)
        );
    } else {
        // Either direction delivering a packet (including a queued older packet) is a failure.
        tokio::select! {
            _ = owner.port.recv() => panic!("owner received data at stage {id}"),
            _ = peer.port.recv() => panic!("peer received data at stage {id}"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

#[tokio::test]
async fn existing_personal_sessions_only_carry_data_after_matching_enrollment() {
    let mut owner = Node::new("nas", 10).await;
    let mut peer = Node::new("laptop", 20).await;
    pair_local(&owner, &peer).await;
    pair_local(&peer, &owner).await;
    let hub = owner.engine.handle();
    owner.wait_routed("laptop").await;
    peer.wait_routed("nas").await;
    check_traffic(&mut owner, &mut peer, 1, true).await;

    let created = owner.apply(json!({"action":"create","revision":0})).await;
    assert_eq!(created["pending"], 1);
    assert!(hub.status().await.unwrap().peers["laptop"]
        .session_ids
        .is_none());
    assert!(hub.ping("laptop").await.is_err());
    check_traffic(&mut owner, &mut peer, 2, false).await;

    let manifest = owner.apply(json!({"action":"export","revision":1})).await;
    let mut import =
        json!({"action":"import","revision":0,"owner_key":owner.key,"code":manifest["code"]});
    peer.apply(import.clone()).await;
    owner.synced(1).await;
    peer.synced(1).await;
    owner.wait_routed("laptop").await;
    peer.wait_routed("nas").await;
    check_traffic(&mut owner, &mut peer, 3, true).await;

    owner
        .apply(json!({"action":"revoke","revision":1,"name":"laptop"}))
        .await;
    assert!(!hub.status().await.unwrap().peers.contains_key("laptop"));
    check_traffic(&mut owner, &mut peer, 4, false).await;
    // A revoked device still owns its old, signed roster. Retrying it on both
    // sides and booting the old profile must not re-establish a session.
    import["revision"] = json!(2);
    owner.reject(import.clone()).await;
    peer = peer.restart().await;
    import["revision"] = json!(1);
    peer.reject(import).await;
    for stage in 5..=7 {
        check_traffic(&mut owner, &mut peer, stage, false).await;
        assert!(peer.engine.handle().status().await.unwrap().peers["nas"]
            .session_ids
            .is_none());
        assert!(!hub.status().await.unwrap().peers.contains_key("laptop"));
    }
    assert!(owner.config().peers.is_empty());
    peer.engine.shutdown().await.unwrap();
    owner.engine.shutdown().await.unwrap();
}
