//! Upgrade continuity is measured against the running profile. A candidate never
//! receives node credentials on its command line or writes to the live config.
use super::*;
use crate::config::{config_edit_lock, BraidConfig};
use crate::engine::EngineStatus;
use crate::identity::Identity;
use crate::update::{InstalledLedger, InstalledRecord};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::net::Ipv4Addr;

const CONFIG_BACKUP: &str = "upgrade.previous.yaml";
const MAX_CONFIG: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpgradeBaseline {
    config_id: String,
    config_sha256: String,
    identity_fingerprint: String,
    overlay_ip: Ipv4Addr,
    tun: bool,
    exit_route: bool,
    exit_proxy: bool,
    reachable: Vec<String>,
    previous_components: std::collections::BTreeMap<ComponentKind, InstalledRecord>,
}

fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn config_id(path: &Path) -> Result<String> {
    let path = canonical_entry_path(path)?;
    Ok(fingerprint(path.as_os_str().as_encoded_bytes()))
}

fn read_config(path: &Path) -> Result<Vec<u8>> {
    let source = open_regular_nofollow(path)?;
    let mut copy = Vec::new();
    source.take(MAX_CONFIG + 1).read_to_end(&mut copy)?;
    ensure!(
        copy.len() as u64 <= MAX_CONFIG,
        "upgrade configuration exceeds 4 MiB"
    );
    Ok(copy)
}

pub(super) struct Snapshot {
    pub path: PathBuf,
    pub baseline: UpgradeBaseline,
    copy: NamedTempFile,
}

impl Snapshot {
    fn capture(
        path: &Path,
        state: &Path,
        status: &EngineStatus,
        public_key: [u8; 32],
        manifest: &SignedReleaseManifest,
    ) -> Result<Self> {
        let _guard = config_edit_lock();
        ensure!(check_regular_if_present(path)?, "profile missing");
        let path = path.canonicalize()?;
        let root = path.parent().context("missing profile directory")?;
        ensure!(
            root.join("state").canonicalize()? == state.canonicalize()?,
            "profile and upgrade directory differ"
        );
        let bytes = read_config(&path)?;
        let cfg = BraidConfig::from_yaml(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("profile is invalid"))?;
        let identity = Identity::load(cfg.private_key_path(root))?;
        ensure!(
            identity.public_key().to_bytes() == public_key
                && cfg.overlay.ip == status.overlay_ip
                && cfg.node == status.node,
            "profile or identity changed, restart before updating"
        );
        ensure!(cfg.update.enabled, "updates disabled");
        manifest.verify(&cfg.update.trusted_keys()?)?;
        ensure!(
            status.exit_node.proxy_error.is_none() && status.exit_node.os_route_error.is_none(),
            "resolve exit node errors before updating"
        );
        if let Some(policy) = &manifest.policy {
            ensure!(
                policy.channel == cfg.update.channel
                    && cfg
                        .drivers
                        .enabled_libraries()
                        .all(|(d, _)| policy.drivers.contains(&d)),
                "release no longer matches the configured channel or drivers"
            );
        }
        let reachable = status
            .peers
            .iter()
            .filter(|(_, p)| p.session_ids.is_some() && p.links.iter().any(|l| l.state.is_up()))
            .filter_map(|(name, _)| cfg.peers.get(name))
            .take(32)
            .map(|peer| fingerprint(peer.pubkey.as_bytes()))
            .collect();
        let mut copy = NamedTempFile::new_in(root)?;
        copy.write_all(&bytes)?;
        copy.as_file().sync_all()?;
        let baseline = UpgradeBaseline {
            config_id: config_id(&path)?,
            config_sha256: fingerprint(&bytes),
            identity_fingerprint: fingerprint(&public_key),
            overlay_ip: status.overlay_ip,
            tun: status.exit_node.tun_name.is_some(),
            exit_route: status.exit_node.os_route_active,
            exit_proxy: status.exit_node.proxy_active,
            reachable,
            previous_components: InstalledLedger::load(state)?.components,
        };
        Ok(Self {
            path,
            baseline,
            copy,
        })
    }

    pub(super) fn expected_image(&self) -> Option<&str> {
        self.baseline
            .previous_components
            .get(&ComponentKind::Core)
            .map(|r| r.sha256.as_str())
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            hash_regular_nofollow(&self.path)? == self.baseline.config_sha256
                && hash_regular_nofollow(self.copy.path())? == self.baseline.config_sha256,
            "configuration changed during upgrade preflight"
        );
        Ok(())
    }

    pub(super) fn persist(self, state: &Path) -> Result<UpgradeBaseline> {
        self.copy.persist(state.join(CONFIG_BACKUP))?;
        Ok(self.baseline)
    }
}

impl UpgradeBaseline {
    pub fn matches_node(&self, identity: &Identity, status: &EngineStatus) -> bool {
        self.identity_fingerprint == fingerprint(identity.public_key().as_bytes())
            && self.overlay_ip == status.overlay_ip
            && (!self.tun
                || status.exit_node.tun_name.as_ref().is_some_and(|name| {
                    if_addrs::get_if_addrs().is_ok_and(|interfaces| {
                        interfaces.iter().any(|iface| {
                            &iface.name == name
                                && iface.ip() == std::net::IpAddr::V4(self.overlay_ip)
                        })
                    })
                }))
            && (!self.exit_route || status.exit_node.os_route_active)
            && (!self.exit_proxy || status.exit_node.proxy_active)
            && status.exit_node.os_route_error.is_none()
            && status.exit_node.proxy_error.is_none()
    }

    pub fn needs_probe(&self) -> bool {
        !self.reachable.is_empty()
    }

    pub fn probe_candidates(&self, cfg: &BraidConfig) -> Vec<String> {
        cfg.peers
            .iter()
            .filter(|(_, peer)| {
                self.reachable
                    .contains(&fingerprint(peer.pubkey.as_bytes()))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub(super) fn config_digest(&self) -> &str {
        &self.config_sha256
    }

    pub(super) fn validate_backup(&self, state: &Path, path: &Path) -> Result<()> {
        ensure!(
            config_id(path)? == self.config_id,
            "upgrade belongs to a different profile"
        );
        ensure!(
            hash_regular_nofollow(&state.join(CONFIG_BACKUP))? == self.config_sha256,
            "backup configuration changed"
        );
        Ok(())
    }

    pub(super) fn restore(&self, state: &Path, path: &Path, from_sha: &str) -> Result<()> {
        ensure!(
            config_id(path)? == self.config_id,
            "upgrade belongs to a different profile"
        );
        let previous = read_config(&state.join(CONFIG_BACKUP))?;
        ensure!(
            fingerprint(&previous) == self.config_sha256,
            "backup configuration changed"
        );
        let text = std::str::from_utf8(&previous)?;
        let cfg = BraidConfig::from_yaml(text)
            .map_err(|_| anyhow::anyhow!("invalid backup configuration"))?;
        ensure!(cfg.overlay.ip == self.overlay_ip, "backup profile mismatch");
        let _guard = config_edit_lock();
        // Restore from the preflight snapshot even when the candidate changed
        // the ledger schema or died in the middle of a state migration.
        let mut ledger = InstalledLedger::default();
        ledger.components.clone_from(&self.previous_components);
        if let Some(record) = ledger.components.get(&ComponentKind::Core) {
            ensure!(
                record.sha256 == from_sha,
                "previous ledger differs from backup"
            );
        }
        let current_ledger = state.join("components.json");
        if check_regular_if_present(&current_ledger)? && InstalledLedger::load(state).is_err() {
            preserve_rejected(
                &current_ledger,
                &state.join("upgrade.rejected.components.json"),
            )?;
        }
        if check_regular_if_present(path)? {
            if hash_regular_nofollow(path)? != self.config_sha256 {
                preserve_rejected(path, &state.join("upgrade.rejected.yaml"))?;
            }
        }
        crate::config::rewrite(path, text)?;
        ledger.save(state)?;
        Ok(())
    }
}

fn preserve_rejected(source: &Path, dest: &Path) -> Result<()> {
    let mut failed = NamedTempFile::new_in(dest.parent().context("missing backup directory")?)?;
    io::copy(&mut open_regular_nofollow(source)?, &mut failed)?;
    failed.as_file().sync_all()?;
    failed.persist(dest)?;
    Ok(())
}

pub(crate) async fn stage_profile_upgrade(
    store: &ReleaseStore,
    manifest: &SignedReleaseManifest,
    trusted: &[VerifyingKey],
    target: &Path,
    state: &Path,
    config: &Path,
    status: &EngineStatus,
    public_key: [u8; 32],
) -> Result<BinarySwap> {
    ensure!(
        !cfg!(windows),
        "in-use Windows executables require a manual upgrade after stopping Braid"
    );
    ensure!(
        !state.join(PENDING).try_exists()?,
        "a core upgrade is awaiting confirmation"
    );
    let staged = stage(store, manifest, trusted, target, "--version").await?;
    let snapshot = Snapshot::capture(config, state, status, public_key, manifest)?;
    let mut command = Command::new(&*staged.staged);
    command
        .arg("check-config")
        .arg("--config")
        .arg(snapshot.copy.path());
    if manifest.policy.is_some() {
        command.arg("--runtime");
    }
    let checked = timeout(Duration::from_secs(10), preflight(&mut command))
        .await
        .context("candidate profile check timed out")??;
    ensure!(
        checked.success(),
        "new program cannot load this profile and enabled channels"
    );
    let state = state.to_owned();
    tokio::task::spawn_blocking(move || staged.swap(&state, Some(snapshot))).await?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::update::{current_target, ReleaseSpec};
    use std::os::unix::fs::PermissionsExt;

    struct Profile {
        root: tempfile::TempDir,
        state: PathBuf,
        target: PathBuf,
        config: PathBuf,
        original: String,
        keys: [VerifyingKey; 1],
        identity: Identity,
        store: ReleaseStore,
        manifest: SignedReleaseManifest,
        status: EngineStatus,
    }
    impl Profile {
        fn new(script: &[u8]) -> Self {
            let root = tempfile::tempdir().unwrap();
            let signer = Identity::generate();
            let keys = [signer.public_key()];
            let identity = Identity::generate();
            identity.write(root.path().join("identity.key")).unwrap();
            let config = root.path().join("braid.yaml");
            let original = format!("node: sample\noverlay: {{ip: 10.173.0.2, cidr: 10.173.0.0/16}}\nupdate: {{trusted_signers: ['{}']}}\n", signer.public_key_string());
            fs::write(&config, &original).unwrap();
            let status = serde_json::from_value(serde_json::json!({
                "node":"sample", "overlay_ip":"10.173.0.2", "peers":{}
            }))
            .unwrap();
            let target = root.path().join("braid");
            fs::write(&target, b"previous").unwrap();
            let state = root.path().join("state");
            let mut ledger = InstalledLedger::default();
            ledger
                .reconcile(ComponentKind::Core, &target, None, &[])
                .unwrap();
            ledger.save(&state).unwrap();
            let store = ReleaseStore::new(root.path().join("releases"));
            let source = root.path().join("signed");
            fs::write(&source, script).unwrap();
            let spec = ReleaseSpec {
                component: ComponentKind::Core,
                target: current_target().into(),
                semver: "1.2.3".into(),
                rank: 77,
                proto_abi: 1,
                notes: None,
            };
            let manifest = store.pack(&signer, &spec, &source).unwrap();
            Self {
                root,
                state,
                target,
                config,
                original,
                keys,
                identity,
                store,
                manifest,
                status,
            }
        }
        async fn swap(&self) -> Result<BinarySwap> {
            stage_profile_upgrade(
                &self.store,
                &self.manifest,
                &self.keys,
                &self.target,
                &self.state,
                &self.config,
                &self.status,
                self.identity.public_key().to_bytes(),
            )
            .await
        }
        fn assert_restored(&self, reason: UpgradeResult) {
            assert_eq!(fs::read(&self.target).unwrap(), b"previous");
            assert_eq!(fs::read_to_string(&self.config).unwrap(), self.original);
            assert_eq!(
                fs::metadata(&self.config).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                Identity::load(self.root.path().join("identity.key"))
                    .unwrap()
                    .public_key(),
                self.identity.public_key()
            );
            assert_eq!(
                InstalledLedger::load(&self.state).unwrap().components[&ComponentKind::Core].sha256,
                fingerprint(b"previous")
            );
            assert!(!self.state.join(PENDING).exists());
            let last = last_upgrade(&self.state).unwrap().unwrap();
            assert_eq!(last.result, reason);
            assert_eq!(last.highest_rank, 77);
        }
    }

    #[tokio::test]
    async fn service_recovers_if_candidate_dies_before_main_and_migration_damaged_both_files() {
        let f = Profile::new(b"#!/bin/sh\nexit 0\n");
        f.swap().await.unwrap();
        assert_eq!(
            fs::metadata(f.state.join(CONFIG_BACKUP))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let first = prepare_service_boot(&f.config, &f.target).unwrap().unwrap();
        assert!(service_boot_pending(&f.config, first).unwrap());
        fs::write(&f.config, b"broken: [").unwrap();
        fs::write(f.state.join("components.json"), b"invalid ledger").unwrap();
        assert!(prepare_service_boot(&f.config, &f.target)
            .unwrap()
            .is_none());
        assert!(!service_boot_pending(&f.config, first).unwrap());
        assert_eq!(
            fs::read(f.state.join("upgrade.rejected.yaml")).unwrap(),
            b"broken: ["
        );
        assert_eq!(
            fs::read(f.state.join("upgrade.rejected.components.json")).unwrap(),
            b"invalid ledger"
        );
        f.assert_restored(UpgradeResult::LaunchFailed);
        assert!(
            f.swap().await.is_err(),
            "failed package must not be reapplied"
        );
    }

    #[tokio::test]
    async fn damaged_or_missing_candidate_recovers_but_a_changed_backup_never_runs() {
        for (missing, reason) in [
            (true, UpgradeResult::LaunchFailed),
            (false, UpgradeResult::ImageChanged),
        ] {
            let f = Profile::new(b"#!/bin/sh\nexit 0\n");
            f.swap().await.unwrap();
            let pending: PendingCoreUpgrade = read_json(&f.state.join(PENDING)).unwrap();
            if missing {
                fs::remove_file(&f.target).unwrap();
            } else {
                fs::write(&f.target, b"corrupt").unwrap();
            }
            prepare_service_boot(&f.config, &f.target).unwrap();
            f.assert_restored(reason);
            if !missing {
                assert_eq!(
                    fs::read(suffixed(
                        &f.target,
                        &format!(".rejected.{}", pending.created_ms)
                    ))
                    .unwrap(),
                    b"corrupt"
                );
            }
        }
        let f = Profile::new(b"#!/bin/sh\nexit 0\n");
        f.swap().await.unwrap();
        fs::write(suffixed(&f.target, ".prev"), b"invalid").unwrap();
        assert!(prepare_service_boot(&f.config, &f.target).is_err());
        assert!(rollback_local(&f.config, &f.target).is_err());
        assert!(confirm_pending_core_upgrade(&f.state).is_err());
        assert_eq!(hash_regular_nofollow(&f.target).unwrap(), f.manifest.sha256);
    }

    #[tokio::test]
    async fn preflight_rejection_preserves_live_files_and_stale_boot_cannot_undo_confirmation() {
        let invalid = Profile::new(b"#!/bin/sh\ntest \"$1\" = --version\n");
        assert!(invalid.swap().await.is_err());
        assert_eq!(fs::read(&invalid.target).unwrap(), b"previous");
        assert!(!invalid.state.join(PENDING).exists());
        let f = Profile::new(b"#!/bin/sh\nexit 0\n");
        f.swap().await.unwrap();
        let boot = match check_pending_for_profile(&f.state, &f.target, &f.config).unwrap() {
            RollbackOutcome::Pending(p) => p,
            _ => panic!("expected pending"),
        };
        let baseline = boot.baseline.as_ref().unwrap();
        assert!(baseline.matches_node(&f.identity, &f.status));
        assert!(!baseline.matches_node(&Identity::generate(), &f.status));
        assert!(confirm_core_upgrade_if_matches(&f.state, &boot).unwrap());
        assert!(!rollback_failed_boot(&f.state, &f.config, &f.target, &boot).unwrap());
        fs::write(&f.config, b"edited").unwrap();
        assert!(rollback_local(&f.config, &f.target).is_err());
        fs::write(&f.config, &f.original).unwrap();
        rollback_local(&f.config, &f.target).unwrap();
        f.assert_restored(UpgradeResult::ManualRollback);
    }
}
