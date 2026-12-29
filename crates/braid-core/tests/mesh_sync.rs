//! Multi-node integration tests for decentralized end-to-end encrypted sync:
//! 1. Multi-hop metadata (note & tags) LWW gossip & YAML persistence without restarts.
//! 2. Server-less peer membership discovery: joining a new node C to A automatically
//!    introduces B <-> C so they hot-add each other and establish a direct encrypted tunnel.
//! 3. Renumbering, local removal, and the limits of peer discovery.

use braid_core::config::{BraidConfig, OverlayEdit, PeerConfig};
use braid_core::engine::{BraidEngine, EngineOptions};
use braid_core::identity::Identity;
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use std::collections::BTreeMap;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct NodeHarness {
    _dir: tempfile::TempDir,
    config_path: PathBuf,
    identity: Identity,
    engine: BraidEngine,
    addr: SocketAddr,
    _port: ChannelPacketPort,
}

impl NodeHarness {
    async fn start(
        name: &str,
        ip: &str,
        seed: u8,
        peers_yaml: &str,
        extra_root_yaml: &str,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::from_seed([seed; 32]);
        identity.write(dir.path().join("identity.key")).unwrap();
        let config_path = dir.path().join("braid.yaml");
        let yaml = format!(
            "node: {name}\n{extra_root_yaml}\
             overlay:\n  cidr: 10.173.0.0/16\n  ip: {ip}\n\
             drivers:\n  direct:\n    enabled: true\n    listen: \"127.0.0.1:0\"\n\
             {peers_yaml}"
        );
        let mut file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        file.write_all(yaml.as_bytes()).unwrap();
        file.as_file().sync_all().unwrap();
        file.persist_noclobber(config_path).unwrap();
        Self::boot(dir, identity).await
    }

    async fn boot(dir: tempfile::TempDir, identity: Identity) -> Self {
        let config_path = dir.path().join("braid.yaml");
        let config = BraidConfig::load(&config_path).unwrap();
        let (device, port) = ChannelPacketDevice::new(config.overlay.mtu, 32);
        let options = EngineOptions {
            libraries: BTreeMap::new(),
            config_path: Some(config_path.clone()),
            ..EngineOptions::default()
        };
        let engine = BraidEngine::start(config, identity.clone(), Arc::new(device), options)
            .await
            .unwrap();
        let addr = engine.direct_addr().expect("direct UDP addr");
        Self {
            _dir: dir,
            config_path,
            identity,
            engine,
            addr,
            _port: port,
        }
    }

    fn config(&self) -> BraidConfig {
        BraidConfig::load(&self.config_path).unwrap()
    }

    async fn restart(self) -> Self {
        self.engine.shutdown().await.unwrap();
        Self::boot(self._dir, self.identity).await
    }
}

async fn wait_until<F, Fut>(timeout: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("condition not met within {timeout:?}");
}

#[tokio::test]
async fn multi_hop_encrypted_metadata_syncs_and_persists_across_all_nodes() {
    let id_a = Identity::from_seed([10; 32]);
    let id_b = Identity::from_seed([11; 32]);
    let id_c = Identity::from_seed([12; 32]);

    // Start B first so A and C know B's address (line topology: A <-> B <-> C, A has NO direct link to C initially).
    let node_b = NodeHarness::start(
        "hub",
        "10.173.0.1",
        11,
        &format!(
            "peers:\n  alpha:\n    ip: 10.173.0.2\n    pubkey: \"{}\"\n  gamma:\n    ip: 10.173.0.3\n    pubkey: \"{}\"\n",
            id_a.public_key_string(),
            id_c.public_key_string()
        ),
        "mesh:\n  sync_peers: false\n  sync_metadata: true\n",
    )
    .await;

    let node_a = NodeHarness::start(
        "alpha",
        "10.173.0.2",
        10,
        &format!(
            "peers:\n  hub:\n    ip: 10.173.0.1\n    pubkey: \"{}\"\n    static_direct: [\"{}\"]\n  gamma:\n    ip: 10.173.0.3\n    pubkey: \"{}\"\n",
            id_b.public_key_string(),
            node_b.addr,
            id_c.public_key_string()
        ),
        "mesh:\n  sync_peers: false\n  sync_metadata: true\n",
    )
    .await;

    let node_c = NodeHarness::start(
        "gamma",
        "10.173.0.3",
        12,
        &format!(
            "peers:\n  hub:\n    ip: 10.173.0.1\n    pubkey: \"{}\"\n    static_direct: [\"{}\"]\n  alpha:\n    ip: 10.173.0.2\n    pubkey: \"{}\"\n",
            id_b.public_key_string(),
            node_b.addr,
            id_a.public_key_string()
        ),
        "mesh:\n  sync_peers: false\n  sync_metadata: true\n",
    )
    .await;

    // Wait for A <-> B and C <-> B sessions to establish.
    let ha = node_a.engine.handle();
    let hb = node_b.engine.handle();
    let hc = node_c.engine.handle();
    wait_until(Duration::from_secs(6), || async {
        let sa = ha.status().await.unwrap();
        let sc = hc.status().await.unwrap();
        sa.peers["hub"].session_ids.is_some() && sc.peers["hub"].session_ids.is_some()
    })
    .await;

    // Edit alpha's own note & tags on alpha -> must gossip alpha -> hub -> gamma!
    ha.update_node_meta(
        "alpha".into(),
        Some("办公室主力机".into()),
        vec!["工作".into(), "主力".into()],
    )
    .await
    .unwrap();

    // Edit gamma's note & tags from alpha -> must propagate alpha -> hub -> gamma (updating gamma's own local note!)
    ha.update_node_meta(
        "gamma".into(),
        Some("客厅小主机".into()),
        vec!["家用".into(), "NAS".into()],
    )
    .await
    .unwrap();

    wait_until(Duration::from_secs(6), || async {
        let sb = hb.status().await.unwrap();
        let sc = hc.status().await.unwrap();
        sb.peers["alpha"].note.as_deref() == Some("办公室主力机")
            && sb.peers["gamma"].note.as_deref() == Some("客厅小主机")
            && sc.peers["alpha"].note.as_deref() == Some("办公室主力机")
            && sc.note.as_deref() == Some("客厅小主机")
            && sc.tags == vec!["家用", "NAS"]
    })
    .await;

    // Verify persistence on disk in all three braid.yaml files.
    assert_eq!(node_a.config().note.as_deref(), Some("办公室主力机"));
    assert_eq!(
        node_b.config().peers["alpha"].note.as_deref(),
        Some("办公室主力机")
    );
    assert_eq!(node_c.config().peers["alpha"].tags, vec!["工作", "主力"]);
    assert_eq!(node_c.config().note.as_deref(), Some("客厅小主机"));

    node_a.engine.shutdown().await.unwrap();
    node_b.engine.shutdown().await.unwrap();
    node_c.engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn joining_new_node_propagates_to_existing_mesh_and_establishes_direct_tunnel() {
    let id_a = Identity::from_seed([20; 32]);
    let id_b = Identity::from_seed([21; 32]);

    // Step 1: Start existing 2-node mesh: A <-> B
    let node_b = NodeHarness::start(
        "mac",
        "10.173.0.10",
        21,
        &format!(
            "peers:\n  dell:\n    ip: 10.173.0.20\n    pubkey: \"{}\"\n",
            id_a.public_key_string()
        ),
        "note: \"随身 MacBook\"\ntags: [\"工作\"]\n",
    )
    .await;

    let node_a = NodeHarness::start(
        "dell",
        "10.173.0.20",
        20,
        &format!(
            "peers:\n  mac:\n    ip: 10.173.0.10\n    pubkey: \"{}\"\n    static_direct: [\"{}\"]\n",
            id_b.public_key_string(),
            node_b.addr
        ),
        "note: \"主力工作站\"\ntags: [\"主力\"]\n",
    )
    .await;

    let ha = node_a.engine.handle();
    let hb = node_b.engine.handle();
    wait_until(Duration::from_secs(6), || async {
        let sa = ha.status().await.unwrap();
        let sb = hb.status().await.unwrap();
        sa.peers["mac"].session_ids.is_some() && sb.peers["dell"].session_ids.is_some()
    })
    .await;

    // Step 2: Boot brand-new node C ("nas") knowing ONLY dell (A) — NOT mac (B)!
    let node_c = NodeHarness::start(
        "nas",
        "10.173.0.40",
        22,
        &format!(
            "peers:\n  dell:\n    ip: 10.173.0.20\n    pubkey: \"{}\"\n    static_direct: [\"{}\"]\n",
            id_a.public_key_string(),
            node_a.addr
        ),
        "note: \"群晖 NAS\"\ntags: [\"家用\", \"存储\"]\n",
    )
    .await;

    // Step 3: Add "nas" ONLY on dell (A) via hot_add_peer (zero restart on dell, mac, or nas!).
    ha.hot_add_peer(
        "nas".into(),
        PeerConfig {
            ip: "10.173.0.40".parse::<Ipv4Addr>().unwrap(),
            pubkey: node_c.identity.public_key(),
            static_direct: vec![node_c.addr],
            underlay: BTreeMap::new(),
            note: None,
            tags: Vec::new(),
            meta_updated_ms: 0,
        },
    )
    .await
    .unwrap();

    // Step 4: Verify mac (B) AND nas (C) automatically discover each other via dell,
    // hot-add each other, establish a direct encrypted tunnel, and sync notes/tags!
    let hc = node_c.engine.handle();
    wait_until(Duration::from_secs(8), || async {
        let sb = hb.status().await.unwrap();
        let sc = hc.status().await.unwrap();
        let b_sees_c = sb
            .peers
            .get("nas")
            .is_some_and(|p| p.session_ids.is_some() && p.note.as_deref() == Some("群晖 NAS"));
        let c_sees_b = sc
            .peers
            .get("mac")
            .is_some_and(|p| p.session_ids.is_some() && p.note.as_deref() == Some("随身 MacBook"));
        b_sees_c && c_sees_b
    })
    .await;

    // Verify persisted to both mac's and nas's braid.yaml!
    let cfg_b = node_b.config();
    assert!(cfg_b.peers.contains_key("nas"));
    assert_eq!(
        cfg_b.peers["nas"].ip,
        "10.173.0.40".parse::<Ipv4Addr>().unwrap()
    );
    assert_eq!(cfg_b.peers["nas"].note.as_deref(), Some("群晖 NAS"));

    let cfg_c = node_c.config();
    assert!(cfg_c.peers.contains_key("mac"));
    assert_eq!(
        cfg_c.peers["mac"].ip,
        "10.173.0.10".parse::<Ipv4Addr>().unwrap()
    );
    assert_eq!(cfg_c.peers["mac"].note.as_deref(), Some("随身 MacBook"));

    node_a.engine.shutdown().await.unwrap();
    node_b.engine.shutdown().await.unwrap();
    node_c.engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn peer_sync_keeps_known_ips_and_can_reintroduce_a_locally_removed_peer() {
    // A device changes its own IP and restarts. The hub has been updated
    // manually, while the laptop still has the old IP for the same public key.
    let nas = NodeHarness::start("nas", "10.173.0.3", 43, "", "").await;
    let new_ip = Ipv4Addr::new(10, 173, 0, 4);
    BraidConfig::apply_overlay_edit(
        &nas.config_path,
        &OverlayEdit {
            ip: Some(new_ip),
            ..OverlayEdit::default()
        },
    )
    .unwrap();
    let nas = nas.restart().await;
    assert_eq!(
        nas.engine.handle().status().await.unwrap().overlay_ip,
        new_ip
    );

    let hub = NodeHarness::start(
        "hub", "10.173.0.1", 41,
        &format!(
            "peers:\n  laptop:\n    ip: 10.173.0.2\n    pubkey: '{}'\n  nas:\n    ip: {new_ip}\n    pubkey: '{}'\n    static_direct: ['{}']\n",
            Identity::from_seed([42; 32]).public_key_string(),
            nas.identity.public_key_string(), nas.addr,
        ), "",
    ).await;
    let laptop = NodeHarness::start(
        "laptop", "10.173.0.2", 42,
        &format!(
            "peers:\n  hub:\n    ip: 10.173.0.1\n    pubkey: '{}'\n    static_direct: ['{}']\n  nas:\n    ip: 10.173.0.3\n    pubkey: '{}'\n",
            hub.identity.public_key_string(), hub.addr, nas.identity.public_key_string(),
        ), "",
    ).await;

    // A new endpoint proves that a signed introduction reached the laptop.
    // Check the IP in memory and on disk after processing the record.
    wait_until(Duration::from_secs(8), || async {
        laptop.config().peers["nas"]
            .static_direct
            .contains(&nas.addr)
    })
    .await;
    let old_ip = Ipv4Addr::new(10, 173, 0, 3);
    assert_eq!(laptop.config().peers["nas"].ip, old_ip);
    let live = laptop.engine.handle().status().await.unwrap();
    assert_eq!(live.peers["nas"].ip, old_ip);

    // Removing a local entry does not revoke membership on other devices.
    assert!(BraidConfig::remove_peer(&laptop.config_path, "nas").unwrap());
    assert!(!laptop.config().peers.contains_key("nas"));
    assert_eq!(hub.config().peers["nas"].ip, new_ip);
    let laptop = laptop.restart().await;
    wait_until(Duration::from_secs(8), || async {
        laptop.config().peers.contains_key("nas")
    })
    .await;
    let reintroduced = &laptop.config().peers["nas"];
    assert_eq!(reintroduced.pubkey, nas.identity.public_key());
    assert_eq!(reintroduced.ip, new_ip);
    assert_eq!(
        laptop.engine.handle().status().await.unwrap().peers["nas"].ip,
        new_ip
    );
    laptop.engine.shutdown().await.unwrap();
    hub.engine.shutdown().await.unwrap();
    nas.engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn disabling_peer_sync_prevents_reintroduction_from_a_stale_hub() {
    let hub_key = Identity::from_seed([51; 32]).public_key_string();
    let nas_key = Identity::from_seed([53; 32]).public_key_string();
    let laptop = NodeHarness::start(
        "laptop",
        "10.173.0.2",
        52,
        &format!(
            "peers:\n  hub:\n    ip: 10.173.0.1\n    pubkey: '{hub_key}'\n  nas:\n    ip: 10.173.0.3\n    pubkey: '{nas_key}'\n"
        ),
        "",
    )
    .await;

    BraidConfig::apply_overlay_edit(
        &laptop.config_path,
        &OverlayEdit {
            sync_peers: Some(false),
            ..OverlayEdit::default()
        },
    )
    .unwrap();
    let laptop = laptop.restart().await;
    assert!(BraidConfig::remove_peer(&laptop.config_path, "nas").unwrap());
    let laptop = laptop.restart().await;

    // A previously offline hub still advertises the removed device. Full
    // sync sends peer introductions before metadata. Wait for a fresh note
    // from that hub, so a disconnected test cannot pass by accident.
    let hub = NodeHarness::start(
        "hub",
        "10.173.0.1",
        51,
        &format!(
            "peers:\n  laptop:\n    ip: 10.173.0.2\n    pubkey: '{}'\n    static_direct: ['{}']\n  nas:\n    ip: 10.173.0.3\n    pubkey: '{nas_key}'\n",
            laptop.identity.public_key_string(),
            laptop.addr,
        ),
        "note: back-online\n",
    )
    .await;
    let handle = laptop.engine.handle();
    wait_until(Duration::from_secs(8), || async {
        let status = handle.status().await.unwrap();
        let peer = &status.peers["hub"];
        peer.session_ids.is_some() && peer.note.as_deref() == Some("back-online")
    })
    .await;
    let config = laptop.config();
    assert!(!config.mesh.sync_peers && config.mesh.sync_metadata);
    assert!(!config.peers.contains_key("nas"));
    assert!(!handle.status().await.unwrap().peers.contains_key("nas"));
    assert!(hub.config().peers.contains_key("nas"));
    laptop.engine.shutdown().await.unwrap();
    hub.engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn peer_discovery_respects_metadata_opt_out() {
    // Keep the advertised node offline so only the hub's membership and
    // metadata messages can introduce it. Exercise each end independently.
    let off = "mesh: {sync_peers: true, sync_metadata: false}\n";
    for (hub_mesh, laptop_mesh) in [(off, ""), ("", off), (off, off)] {
        let hub = NodeHarness::start(
            "hub", "10.173.0.1", 31,
            &format!(
                "peers:\n  laptop:\n    ip: 10.173.0.2\n    pubkey: \"{}\"\n  nas:\n    ip: 10.173.0.3\n    pubkey: \"{}\"\n    note: local-only\n    tags: [test-label]\n    meta_updated_ms: 42\n",
                Identity::from_seed([32; 32]).public_key_string(),
                Identity::from_seed([33; 32]).public_key_string()
            ), hub_mesh
        ).await;
        let laptop = NodeHarness::start(
            "laptop", "10.173.0.2", 32,
            &format!(
                "peers:\n  hub:\n    ip: 10.173.0.1\n    pubkey: \"{}\"\n    static_direct: [\"{}\"]\n",
                hub.identity.public_key_string(), hub.addr
            ), laptop_mesh
        ).await;
        let handle = laptop.engine.handle();
        wait_until(Duration::from_secs(8), || async {
            handle.status().await.unwrap().peers.contains_key("nas")
        })
        .await;
        let status = handle.status().await.unwrap();
        let live = &status.peers["nas"];
        let config = laptop.config();
        let saved = &config.peers["nas"];
        assert_eq!(live.ip, "10.173.0.3".parse::<Ipv4Addr>().unwrap());
        assert_eq!(saved.ip, live.ip);
        assert!(live.note.is_none() && live.tags.is_empty());
        assert!(saved.note.is_none() && saved.tags.is_empty());
        assert_eq!((live.meta_updated_ms, saved.meta_updated_ms), (0, 0));
        assert_eq!(
            hub.config().peers["nas"].note.as_deref(),
            Some("local-only")
        );
        laptop.engine.shutdown().await.unwrap();
        hub.engine.shutdown().await.unwrap();
    }
}
