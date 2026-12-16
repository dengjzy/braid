//! End-to-end release discovery, explicit installation, cache seeding and recovery.
use braid_core::identity::Identity;
use braid_core::update::{
    is_higher_version, parse_semver, ComponentKind, ReleaseSpec, SignedReleaseManifest,
};

#[cfg(not(feature = "single-process"))]
#[path = "component_update/sidecar.rs"]
mod sidecar;
#[path = "component_update/web_api.rs"]
mod web_api;

fn spec(component: ComponentKind, target: &str) -> ReleaseSpec {
    ReleaseSpec {
        component,
        target: target.into(),
        semver: "1.2.3".into(),
        rank: 7,
        proto_abi: component.supported_proto_abi(),
        notes: Some("release candidate".into()),
    }
}

#[test]
fn dedicated_signer_and_version_precedence() {
    let signer = Identity::generate();
    let release = SignedReleaseManifest::sign(
        &signer,
        &spec(ComponentKind::Core, "darwin-arm64"),
        "ab".repeat(32),
        512,
        100,
    )
    .unwrap();
    assert_eq!(
        release.verify_signature_only().unwrap(),
        signer.public_key()
    );
    release.verify(&[signer.public_key()]).unwrap();
    assert!(release
        .verify(&[Identity::generate().public_key()])
        .is_err());
    let mut tampered = release;
    tampered.notes = None;
    assert!(tampered.verify(&[signer.public_key()]).is_err());
    assert!(is_higher_version("1.10.0", 0, "1.9.99", u64::MAX).unwrap());
    assert!(is_higher_version("1.2.3", 8, "1.2.3", 7).unwrap());
    assert!(!is_higher_version("1.2.3", 7, "1.2.3", 7).unwrap());
    for invalid in [
        "01.0.0",
        "0.0",
        "0.0.0.1",
        "1.0.0-alpha",
        " 1.0.0",
        "1.0.+1",
    ] {
        assert!(parse_semver(invalid).is_err(), "{invalid}");
    }
}

#[cfg(unix)]
mod mesh {
    use super::*;
    use braid_core::config::BraidConfig;
    use braid_core::engine::{BraidEngine, EngineOptions};
    use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
    use braid_core::update::{current_target, ReleaseStore};
    use braid_core::update_server::fetch_artifact;
    use std::{fs, net::SocketAddr, path::Path, sync::Arc, time::Duration};
    use tokio::time::{sleep, timeout};

    async fn node(
        base: &Path,
        name: &str,
        identity: Identity,
        peer: &Identity,
        signer: &Identity,
        endpoint: Option<SocketAddr>,
    ) -> (BraidEngine, ChannelPacketPort) {
        let (ip, peer_ip, peer_name) = if name == "dell" {
            ("127.0.0.1", "127.0.0.2", "ubuntu")
        } else {
            ("127.0.0.2", "127.0.0.1", "dell")
        };
        let direct = endpoint.map_or(String::new(), |a| format!("    static_direct: ['{a}']\n"));
        fs::create_dir_all(base).unwrap();
        let path = base.join("braid.yaml");
        fs::write(&path, format!("node: {name}\noverlay: {{cidr: 127.0.0.0/8, ip: {ip}}}\ndrivers: {{direct: {{listen: '127.0.0.1:0', enabled: true}}}}\nupdate: {{trusted_signers: ['{}']}}\npeers:\n  {peer_name}:\n    ip: {peer_ip}\n    pubkey: '{}'\n{direct}", signer.public_key_string(), peer.public_key_string())).unwrap();
        let config = BraidConfig::load(&path).unwrap();
        let (dev, port) = ChannelPacketDevice::new(config.overlay.mtu, 32);
        let options = EngineOptions {
            config_path: Some(path),
            update_bind_addr: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        };
        (
            BraidEngine::start(config, identity, Arc::new(dev), options)
                .await
                .unwrap(),
            port,
        )
    }

    #[tokio::test]
    async fn encrypted_peers_discover_cross_platform_releases_and_seed_verified_downloads() {
        let tmp = tempfile::tempdir().unwrap();
        let dell = tmp.path().join("dell");
        let ubuntu = tmp.path().join("ubuntu");
        let signer = Identity::generate();
        let (a, b) = (Identity::generate(), Identity::generate());
        let script = tmp.path().join("artifact");
        let (kind, probe) = if cfg!(feature = "single-process") {
            (ComponentKind::Core, "--version")
        } else {
            (ComponentKind::Vnt, "--self-test")
        };
        let bytes = format!("#!/bin/sh\ntest \"$1\" = {probe}\n").into_bytes();
        fs::write(&script, &bytes).unwrap();
        let store = ReleaseStore::new(dell.join("releases"));
        let local = store
            .pack(&signer, &spec(kind, current_target()), &script)
            .unwrap();
        let other = store
            .pack(&signer, &spec(ComponentKind::Core, "darwin-arm64"), &script)
            .unwrap();
        let (first, _pa) = node(&dell, "dell", a.clone(), &b, &signer, None).await;
        let (second, _pb) = node(&ubuntu, "ubuntu", b, &a, &signer, first.direct_addr()).await;
        let receiver = second.handle();
        timeout(Duration::from_secs(20), async {
            loop {
                let status = receiver.updates_status().await.unwrap();
                let remote = &status.staged_releases;
                if remote.len() == 2
                    && remote
                        .iter()
                        .all(|r| !r.local_cached && r.sources == ["dell"])
                    && remote.iter().any(|r| r.manifest == other)
                    && receiver.status().await.unwrap().peers["dell"]
                        .links
                        .iter()
                        .any(|l| l.state.is_up())
                {
                    break;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("signed releases arrived over the encrypted control session");
        assert!(!ubuntu.join("bin/braid-vnt").exists());
        let target = ubuntu.join("bin").join(kind.binary_name());
        let core_target = if kind == ComponentKind::Core {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, b"previous test image").unwrap();
            Some(target.clone())
        } else {
            None
        };
        let result = receiver
            .apply_update(kind, Some(local.sha256.clone()), None, core_target)
            .await
            .unwrap();
        assert!(result.ok && !result.hot_reloaded);
        assert_eq!(result.restart_required, kind == ComponentKind::Core);
        assert_eq!(fs::read(target).unwrap(), bytes);
        let snapshot = receiver.updates_status().await.unwrap();
        assert!(snapshot.serve_active);
        let staged = snapshot
            .staged_releases
            .iter()
            .find(|r| r.manifest == local)
            .unwrap();
        assert!(staged.local_cached);
        assert!(!staged.is_upgrade);
        timeout(Duration::from_secs(5), async {
            loop {
                let status = first.handle().updates_status().await.unwrap();
                if status
                    .staged_releases
                    .iter()
                    .any(|r| r.manifest == local && r.sources == ["dell", "ubuntu"])
                {
                    break;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("verified downloader announced itself as a seed");
        let mut copy = ReleaseStore::new(tmp.path().join("third-store"));
        let seed = SocketAddr::from(([127, 0, 0, 1], snapshot.serve_port));
        fetch_artifact(&copy, &local, &[signer.public_key()], &[seed])
            .await
            .unwrap();
        assert_eq!(
            copy.scan(&[signer.public_key()]).unwrap()[0].manifest,
            local
        );
        let cfg = BraidConfig::load(ubuntu.join("braid.yaml")).unwrap().update;
        let mut failed_cfg = cfg.clone();
        failed_cfg.store_dir = Some(ubuntu.join("braid.yaml")); // a file cannot be scanned as a directory
        failed_cfg.trusted_signers.clear();
        assert!(receiver.update_config(failed_cfg).await.is_err());
        let restored = receiver.updates_status().await.unwrap();
        assert!(restored.serve_active);
        assert_eq!(restored.store_dir, ubuntu.join("releases"));
        assert_eq!(restored.trusted_signers, cfg.trusted_signers);
        assert_eq!(restored.staged_releases.len(), 2);

        let mut revoked = cfg.clone();
        revoked.trusted_signers.clear();
        let after_revocation = receiver.update_config(revoked).await.unwrap();
        assert!(after_revocation.staged_releases.is_empty());
        let revoked_seed = SocketAddr::from(([127, 0, 0, 1], after_revocation.serve_port));
        assert!(
            fetch_artifact(&copy, &local, &[signer.public_key()], &[revoked_seed])
                .await
                .is_err()
        );
        let disabled = receiver
            .update_config(braid_core::config::UpdateConfig {
                enabled: false,
                ..cfg.clone()
            })
            .await
            .unwrap();
        assert!(!disabled.serve_active);
        assert!(tokio::net::TcpStream::connect(revoked_seed).await.is_err());
        let enabled = receiver.update_config(cfg).await.unwrap();
        assert!(
            enabled.serve_active && enabled.staged_releases.iter().any(|r| r.manifest == local)
        );
        // No scan command on the publisher: the five-second periodic scan must
        // discover this new manifest and announce its ABI to the remote node.
        let mut future = spec(
            if cfg!(feature = "single-process") {
                ComponentKind::Core
            } else {
                ComponentKind::Netbird
            },
            current_target(),
        );
        future.proto_abi += 1;
        fs::write(&script, b"incompatible future release").unwrap();
        let future = store.pack(&signer, &future, &script).unwrap();
        timeout(Duration::from_secs(12), async {
            loop {
                let status = receiver.updates_status().await.unwrap();
                if status
                    .staged_releases
                    .iter()
                    .any(|r| r.manifest == future && !r.compatible)
                {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("periodic release discovery");
        assert!(receiver
            .apply_update(
                future.component,
                Some(future.sha256),
                None,
                Some(ubuntu.join("bin/future"))
            )
            .await
            .is_err());
        assert!(!ubuntu.join("bin/braid-nb").exists());
        first.shutdown().await.unwrap();
        second.shutdown().await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn core_upgrade_restores_previous_executable_after_two_unconfirmed_boots() {
    use braid_core::update::{
        check_pending_core_upgrade, confirm_pending_core_upgrade, current_target,
        stage_and_swap_core, ReleaseStore, RollbackOutcome,
    };
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("braid");
    let artifact = tmp.path().join("release");
    let state = tmp.path().join("state");
    let old = b"#!/bin/sh\necho old\n";
    let new = b"#!/bin/sh\ntest \"$1\" = --version\n";
    fs::write(&target, old).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&artifact, new).unwrap();
    let signer = Identity::generate();
    let store = ReleaseStore::new(tmp.path().join("releases"));
    let m = store
        .pack(
            &signer,
            &spec(ComponentKind::Core, current_target()),
            &artifact,
        )
        .unwrap();
    let keys = [signer.public_key()];
    stage_and_swap_core(&store, &m, &keys, &target, &state)
        .await
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), new);
    assert_eq!(fs::read(tmp.path().join("braid.prev")).unwrap(), old);
    for _ in 0..2 {
        assert!(matches!(
            check_pending_core_upgrade(&state).unwrap(),
            RollbackOutcome::Pending(_)
        ));
    }
    assert!(matches!(
        check_pending_core_upgrade(&state).unwrap(),
        RollbackOutcome::RolledBack(_)
    ));
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!state.join("pending_core_upgrade.json").exists());

    stage_and_swap_core(&store, &m, &keys, &target, &state)
        .await
        .unwrap();
    assert!(confirm_pending_core_upgrade(&state).unwrap());
    assert!(matches!(
        check_pending_core_upgrade(&state).unwrap(),
        RollbackOutcome::None
    ));
}
