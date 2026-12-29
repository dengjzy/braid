mod profile;
mod recovery;
use super::{
    store::{hash_and_copy, open_no_follow, read_json, write_json},
    valid_sha256, ComponentKind, ReleaseStore, SignedReleaseManifest,
};
use crate::crypto::unix_time_ms;
use anyhow::{ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
pub(crate) use profile::stage_profile_upgrade;
pub use profile::UpgradeBaseline;
use recovery::{complete, restore_core};
pub use recovery::{
    install_recovery_launcher, last_upgrade, prepare_service_boot, rollback_failed_boot,
    rollback_local, service_boot_pending, UpgradeResult, UpgradeSummary,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::{NamedTempFile, TempPath};
use tokio::{process::Command, time::timeout};

const PENDING: &str = "pending_core_upgrade.json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingCoreUpgrade {
    pub from_sha256: String,
    pub to_sha256: String,
    pub to_semver: String,
    pub to_rank: u64,
    pub backup_path: PathBuf,
    pub target_path: PathBuf,
    pub attempts: u32,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<UpgradeBaseline>,
    #[serde(default)]
    pub supervised: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RollbackOutcome {
    None,
    Pending(PendingCoreUpgrade),
    RolledBack(PathBuf),
}

/// Journaled replacement of the Braid executable.
#[derive(Debug)]
pub struct BinarySwap {
    pub old_sha256: Option<String>,
    target: PathBuf,
    new_sha256: String,
    state_dir: PathBuf,
    config_path: Option<PathBuf>,
}

impl BinarySwap {
    pub fn rollback(&self) -> Result<()> {
        let state = &self.state_dir;
        let _lock = state_lock(state)?;
        let pending: PendingCoreUpgrade = read_json(&state.join(PENDING))?;
        ensure!(
            pending.target_path == self.target && pending.to_sha256 == self.new_sha256,
            "pending release has changed"
        );
        restore_core(
            state,
            &pending,
            self.config_path.as_deref(),
            UpgradeResult::TransactionFailed,
        )
    }
}

pub async fn stage_and_swap_core(
    store: &ReleaseStore,
    manifest: &SignedReleaseManifest,
    trusted: &[VerifyingKey],
    target: &Path,
    state_dir: &Path,
) -> Result<BinarySwap> {
    ensure!(
        manifest.component == ComponentKind::Core,
        "expected core release"
    );
    let staged = stage(store, manifest, trusted, target, "--version").await?;
    let state_dir = state_dir.to_owned();
    tokio::task::spawn_blocking(move || staged.swap(&state_dir, None)).await?
}

struct Staged {
    target: PathBuf,
    staged: TempPath,
    manifest: SignedReleaseManifest,
    _lock: File,
}

/// A concurrent fork may briefly retain a writable descriptor until exec.
/// Retry only a failed spawn, never a probe which actually started.
async fn preflight(command: &mut Command) -> io::Result<std::process::ExitStatus> {
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut backoff = [10, 25, 50, 100].into_iter();
    loop {
        match command.spawn() {
            Ok(mut child) => return child.wait().await,
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy => {
                let Some(delay) = backoff.next() else {
                    return Err(err);
                };
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn stage(
    store: &ReleaseStore,
    manifest: &SignedReleaseManifest,
    trusted: &[VerifyingKey],
    target: &Path,
    probe: &'static str,
) -> Result<Staged> {
    manifest.check_installable(trusted)?;
    let source = store.artifact_path(&manifest.sha256)?;
    let target = target.to_owned();
    let manifest = manifest.clone();
    let staged = tokio::task::spawn_blocking(move || -> Result<Staged> {
        ensure_no_traversal(&target)?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let target = parent
            .canonicalize()?
            .join(target.file_name().context("missing binary filename")?);
        check_regular_if_present(&target)?;
        let lock = open_lock(&suffixed(&target, ".update.lock"))?;
        lock.try_lock()
            .context("another update is working on this binary")?;
        check_regular_if_present(&source)?;
        let source = open_regular_nofollow(&source)?;
        ensure!(
            source.metadata()?.len() == manifest.size,
            "cached artifact has incorrect size"
        );
        let mut temp = NamedTempFile::new_in(parent)?;
        let (hash, size) = hash_and_copy(source.take(manifest.size + 1), &mut temp)?;
        ensure!(
            size == manifest.size && hash == manifest.sha256,
            "cached artifact failed SHA-256 or size verification"
        );
        executable(temp.as_file())?;
        temp.as_file().sync_all()?;
        // Closing the writable descriptor before exec is necessary on Unix (ETXTBSY).
        let path = suffixed(&target, ".new");
        temp.into_temp_path().persist(&path)?;
        Ok(Staged {
            target,
            staged: TempPath::try_from_path(path)?,
            manifest,
            _lock: lock,
        })
    })
    .await??;
    let status = timeout(
        Duration::from_secs(5),
        preflight(Command::new(&*staged.staged).arg(probe)),
    )
    .await
    .with_context(|| format!("release {probe} timed out"))?
    .with_context(|| format!("could not run release {probe}"))?;
    ensure!(status.success(), "release {probe} failed ({status})");
    Ok(staged)
}

impl Staged {
    fn swap(self, state: &Path, profile: Option<profile::Snapshot>) -> Result<BinarySwap> {
        // Reopen the exact preflighted image. Reject a probe that modified/replaced it.
        check_regular_if_present(&self.staged)?;
        ensure!(
            hash_regular_nofollow(&self.staged)? == self.manifest.sha256,
            "staged binary changed during preflight"
        );
        let _state_lock = state_lock(state)?;
        {
            ensure!(
                !state.join(PENDING).try_exists()?,
                "a core upgrade is awaiting confirmation"
            );
        }
        let _guard = crate::config::config_edit_lock();
        let config_path = profile.as_ref().map(|snapshot| snapshot.path.clone());
        if let Some(policy) = &self.manifest.policy {
            ensure!(
                policy.expires_ms > unix_time_ms(),
                "release expired during preflight"
            );
        }
        if profile.is_some() {
            if let Some(last) = last_upgrade(state)? {
                ensure!(
                    last.result == UpgradeResult::Confirmed || last.sha256 != self.manifest.sha256,
                    "this release was rolled back, publish a corrected build"
                );
                if self.manifest.policy.is_some() {
                    ensure!(
                        self.manifest.rank > last.highest_rank,
                        "release rank already applied"
                    );
                }
            }
        }
        if let Some(snapshot) = &profile {
            snapshot.validate()?;
        }
        let previous = if check_regular_if_present(&self.target)? {
            Some(copy_executable(
                &self.target,
                &suffixed(&self.target, ".prev"),
                profile
                    .as_ref()
                    .and_then(|snapshot| snapshot.expected_image()),
            )?)
        } else {
            None
        };
        let baseline = profile.map(|p| p.persist(state)).transpose()?;
        {
            // Journal before publishing the executable. Startup can distinguish an interrupted
            // rename from a crashed new binary by checking the target's on-disk digest.
            write_json(
                &state.join(PENDING),
                &PendingCoreUpgrade {
                    from_sha256: previous.clone().context("core binary must already exist")?,
                    to_sha256: self.manifest.sha256.clone(),
                    to_semver: self.manifest.semver.clone(),
                    to_rank: self.manifest.rank,
                    backup_path: suffixed(&self.target, ".prev"),
                    target_path: self.target.clone(),
                    attempts: 0,
                    created_ms: unix_time_ms(),
                    baseline,
                    supervised: false,
                },
            )?;
        }
        if let Err(e) = self.staged.persist(&self.target) {
            {
                fs::remove_file(state.join(PENDING))
                    .context("failed to cancel core upgrade journal")?;
            }
            return Err(e.into());
        }
        super::store::sync_dir(self.target.parent().context("missing binary parent")?)?;
        Ok(BinarySwap {
            config_path,
            old_sha256: previous,
            target: self.target,
            new_sha256: self.manifest.sha256,
            state_dir: state.to_owned(),
        })
    }
}

fn executable(file: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

// Resolve the directory only. The entry itself may be missing during recovery.
fn canonical_entry_path(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent
        .canonicalize()?
        .join(path.file_name().context("missing filename")?))
}

fn ensure_no_traversal(path: &Path) -> Result<()> {
    ensure!(
        !path.components().any(|c| c == Component::ParentDir),
        "parent traversal in update path"
    );
    Ok(())
}

fn check_regular_if_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "expected regular file at {}",
                path.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn open_lock(path: &Path) -> Result<File> {
    check_regular_if_present(path)?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    let file = open_no_follow(path, &mut options)?;
    ensure!(
        file.metadata()?.is_file(),
        "expected regular file at {}",
        path.display()
    );
    Ok(file)
}

fn open_regular_nofollow(path: &Path) -> Result<File> {
    ensure!(
        check_regular_if_present(path)?,
        "missing binary {}",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    let file = open_no_follow(path, &mut options)?;
    ensure!(
        file.metadata()?.is_file(),
        "expected regular file at {}",
        path.display()
    );
    Ok(file)
}

fn hash_regular_nofollow(path: &Path) -> Result<String> {
    Ok(hash_and_copy(open_regular_nofollow(path)?, io::sink())?.0)
}

fn state_lock(state_dir: &Path) -> Result<File> {
    ensure_no_traversal(state_dir)?;
    fs::create_dir_all(state_dir)?;
    let lock = open_lock(&state_dir.join("core-upgrade.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn copy_executable(source: &Path, dest: &Path, expected: Option<&str>) -> Result<String> {
    let source = open_regular_nofollow(source)?;
    let parent = dest.parent().context("missing binary parent")?;
    let mut temp = NamedTempFile::new_in(parent)?;
    let (hash, _) = hash_and_copy(source, &mut temp)?;
    if let Some(expected) = expected {
        ensure!(expected == hash, "backup SHA-256 mismatch");
    }
    executable(temp.as_file())?;
    temp.as_file().sync_all()?;
    temp.persist(dest)?;
    super::store::sync_dir(parent)?;
    Ok(hash)
}

fn restore_backup(target: &Path, prior: &str) -> Result<()> {
    copy_executable(&suffixed(target, ".prev"), target, Some(prior))?;
    Ok(())
}

impl PendingCoreUpgrade {
    fn check_path_shape(&self) -> Result<()> {
        ensure_no_traversal(&self.target_path)?;
        ensure!(
            self.target_path.is_absolute()
                && self.backup_path == suffixed(&self.target_path, ".prev"),
            "invalid pending core upgrade paths"
        );
        ensure!(
            valid_sha256(&self.from_sha256) && valid_sha256(&self.to_sha256),
            "invalid pending core digests"
        );
        Ok(())
    }

    fn check_paths(&self) -> Result<()> {
        self.check_path_shape()?;
        ensure!(
            check_regular_if_present(&self.target_path)?,
            "core target is missing"
        );
        Ok(())
    }
}

pub fn check_pending_core_upgrade(state_dir: &Path) -> Result<RollbackOutcome> {
    check_pending(state_dir, None, None)
}

/// The daemon binds its boot journal to the executable it actually started.
pub fn check_pending_core_upgrade_for_executable(
    state_dir: &Path,
    executable: &Path,
) -> Result<RollbackOutcome> {
    check_pending(state_dir, Some(executable), None)
}

pub fn check_pending_for_profile(
    state_dir: &Path,
    executable: &Path,
    config: &Path,
) -> Result<RollbackOutcome> {
    check_pending(state_dir, Some(executable), Some(config))
}

/// Validate an interrupted core upgrade journal.
///
/// A pending journal is only meaningful while the binary at `target_path` is
/// either the staged release (`to_sha256`) or the backup it replaced
/// (`from_sha256`). If the operator manually moved or replaced the binary with
/// another build, the stale journal is discarded and startup continues instead
/// of failing every boot forever. Malformed journals and journals targeting a
/// different running executable still return an error.
fn check_pending(
    state_dir: &Path,
    executable: Option<&Path>,
    config: Option<&Path>,
) -> Result<RollbackOutcome> {
    let path = state_dir.join(PENDING);
    if !path.try_exists()? {
        return Ok(RollbackOutcome::None);
    }
    let _lock = state_lock(state_dir)?;
    if !path.try_exists()? {
        return Ok(RollbackOutcome::None);
    }
    let mut pending: PendingCoreUpgrade = read_json(&path)?;
    pending.check_path_shape()?;
    if !pending.target_path.try_exists()? {
        tracing::warn!(
            target = %pending.target_path.display(),
            "discarding stale pending core upgrade for missing binary"
        );
        fs::remove_file(path)?;
        return Ok(RollbackOutcome::None);
    }
    pending.check_paths()?;
    if let Some(executable) = executable {
        ensure!(
            pending.target_path == executable.canonicalize()?,
            "pending upgrade target differs from the running executable"
        );
    }
    let current = hash_regular_nofollow(&pending.target_path)?;
    if current != pending.to_sha256 {
        if current == pending.from_sha256 {
            fs::remove_file(path)?;
            return Ok(RollbackOutcome::None);
        }
        // The operator replaced the binary outside our transaction. The journal
        // no longer describes the live executable, so clear it rather than
        // bricking every subsequent launch.
        tracing::warn!(
            target = %pending.target_path.display(),
            "discarding stale pending core upgrade after manual binary replacement"
        );
        fs::remove_file(path)?;
        return Ok(RollbackOutcome::None);
    }
    pending.attempts = pending.attempts.saturating_add(1);
    if pending.attempts > 2 {
        restore_core(state_dir, &pending, config, UpgradeResult::BootLimit)?;
        return Ok(RollbackOutcome::RolledBack(pending.target_path));
    }
    write_json(&path, &pending)?;
    Ok(RollbackOutcome::Pending(pending))
}

pub fn confirm_pending_core_upgrade(state_dir: &Path) -> Result<bool> {
    confirm(state_dir, None)
}

pub fn confirm_core_upgrade_if_matches(
    state_dir: &Path,
    boot: &PendingCoreUpgrade,
) -> Result<bool> {
    confirm(state_dir, Some(boot))
}

fn confirm(state_dir: &Path, boot: Option<&PendingCoreUpgrade>) -> Result<bool> {
    let path = state_dir.join(PENDING);
    if !path.try_exists()? {
        return Ok(false);
    }
    let _lock = state_lock(state_dir)?;
    if !path.try_exists()? {
        return Ok(false);
    }
    let current: PendingCoreUpgrade = read_json(&path)?;
    if boot.is_some_and(|boot| current != *boot) {
        return Ok(false);
    }
    current.check_paths()?;
    ensure!(
        hash_regular_nofollow(&current.target_path)? == current.to_sha256,
        "installed image changed before confirmation"
    );
    ensure!(
        hash_regular_nofollow(&current.backup_path)? == current.from_sha256,
        "backup image changed before confirmation"
    );
    complete(state_dir, &current, UpgradeResult::Confirmed)?;
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        identity::Identity,
        update::{current_target, ReleaseSpec},
    };
    use tempfile::{tempdir, TempDir};

    struct Fixture {
        home: TempDir,
        target: PathBuf,
        state: PathBuf,
        store: ReleaseStore,
        manifest: SignedReleaseManifest,
        trusted: [VerifyingKey; 1],
    }
    impl Fixture {
        fn new(kind: ComponentKind) -> Self {
            let home = tempdir().unwrap();
            let source = home.path().join("signed");
            let probe = if kind == ComponentKind::Core {
                "--version"
            } else {
                "--self-test"
            };
            fs::write(&source, format!("#!/bin/sh\ntest \"$1\" = {probe}\n")).unwrap();
            let store = ReleaseStore::new(home.path().join("releases"));
            let signer = Identity::generate();
            let spec = ReleaseSpec {
                component: kind,
                target: current_target().into(),
                semver: "1.2.3".into(),
                rank: 3,
                proto_abi: 1,
                notes: None,
            };
            let manifest = store.pack(&signer, &spec, &source).unwrap();
            let target = home.path().join(kind.binary_name());
            let state = home.path().join("state");
            Self {
                home,
                target,
                state,
                store,
                manifest,
                trusted: [signer.public_key()],
            }
        }
        async fn apply_core(&self) -> Result<BinarySwap> {
            stage_and_swap_core(
                &self.store,
                &self.manifest,
                &self.trusted,
                &self.target,
                &self.state,
            )
            .await
        }
    }

    #[tokio::test]
    async fn unsafe_target_or_failed_state_journal_leaves_core_intact() {
        let f = Fixture::new(ComponentKind::Core);
        fs::write(&f.target, b"existing core").unwrap();
        let symlink = f.home.path().join("linked");
        std::os::unix::fs::symlink(&f.target, &symlink).unwrap();
        for target in [symlink, f.home.path().join("bin/../braid")] {
            assert!(
                stage_and_swap_core(&f.store, &f.manifest, &f.trusted, &target, &f.state)
                    .await
                    .is_err()
            );
        }
        fs::write(&f.state, b"a file blocks directory creation").unwrap();
        assert!(f.apply_core().await.is_err());
        assert!(!suffixed(&f.target, ".new").exists());
        assert!(!suffixed(&f.target, ".prev").exists());
        assert_eq!(fs::read(&f.target).unwrap(), b"existing core");
    }

    #[tokio::test]
    async fn pending_upgrade_preserves_backup_and_only_current_boot_confirms() {
        let f = Fixture::new(ComponentKind::Core);
        fs::write(&f.target, b"previous").unwrap();
        f.apply_core().await.unwrap();
        assert!(f.apply_core().await.is_err());
        assert_eq!(fs::read(suffixed(&f.target, ".prev")).unwrap(), b"previous");
        let unrelated = f.home.path().join("other");
        fs::write(&unrelated, b"unrelated executable").unwrap();
        assert!(check_pending_core_upgrade_for_executable(&f.state, &unrelated).is_err());
        let boot = || match check_pending_core_upgrade(&f.state).unwrap() {
            RollbackOutcome::Pending(boot) => boot,
            other => panic!("expected pending, got {other:?}"),
        };
        let first = boot();
        let second = boot();
        assert!(!confirm_core_upgrade_if_matches(&f.state, &first).unwrap());
        assert!(confirm_core_upgrade_if_matches(&f.state, &second).unwrap());
        assert!(!confirm_pending_core_upgrade(&f.state).unwrap());
    }

    #[tokio::test]
    async fn manual_binary_replacement_discards_stale_pending_upgrade() {
        let f = Fixture::new(ComponentKind::Core);
        fs::write(&f.target, b"previous").unwrap();
        f.apply_core().await.unwrap();
        fs::write(&f.target, b"manually replaced binary").unwrap();
        assert_eq!(
            check_pending_core_upgrade(&f.state).unwrap(),
            RollbackOutcome::None
        );
        assert!(!f.state.join(PENDING).exists());
        assert_eq!(fs::read(&f.target).unwrap(), b"manually replaced binary");

        fs::write(&f.target, b"previous").unwrap();
        f.apply_core().await.unwrap();
        fs::remove_file(&f.target).unwrap();
        assert_eq!(
            check_pending_core_upgrade(&f.state).unwrap(),
            RollbackOutcome::None
        );
        assert!(!f.state.join(PENDING).exists());
    }
}
