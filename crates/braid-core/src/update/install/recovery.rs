//! The service entry point is a copy of the last explicitly installed launcher.
//! It runs before the candidate and therefore also handles a failed exec.
use super::*;

const LAST: &str = "last_core_upgrade.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeResult {
    Confirmed,
    BootLimit,
    LaunchFailed,
    ImageChanged,
    HealthFailed,
    TransactionFailed,
    ManualRollback,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LastUpgrade {
    result: UpgradeResult,
    timestamp_ms: u64,
    highest_rank: u64,
    upgrade: PendingCoreUpgrade,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpgradeSummary {
    pub result: UpgradeResult,
    pub timestamp_ms: u64,
    pub highest_rank: u64,
    pub semver: String,
    pub sha256: String,
    pub rank: u64,
}

pub fn last_upgrade(state: &Path) -> Result<Option<UpgradeSummary>> {
    let path = state.join(LAST);
    if !path.try_exists()? {
        return Ok(None);
    }
    let record: LastUpgrade = read_json(&path)?;
    record.upgrade.check_path_shape()?;
    Ok(Some(UpgradeSummary {
        result: record.result,
        timestamp_ms: record.timestamp_ms,
        highest_rank: record.highest_rank,
        semver: record.upgrade.to_semver,
        sha256: record.upgrade.to_sha256,
        rank: record.upgrade.to_rank,
    }))
}

pub(super) fn complete(
    state: &Path,
    boot: &PendingCoreUpgrade,
    result: UpgradeResult,
) -> Result<()> {
    let highest_rank = last_upgrade(state)?
        .map_or(0, |s| s.highest_rank)
        .max(boot.to_rank);
    write_json(
        &state.join(LAST),
        &LastUpgrade {
            result,
            timestamp_ms: unix_time_ms(),
            highest_rank,
            upgrade: boot.clone(),
        },
    )?;
    fs::remove_file(state.join(PENDING))?;
    super::super::store::sync_dir(state)
}

pub(super) fn restore_core(
    state: &Path,
    boot: &PendingCoreUpgrade,
    config: Option<&Path>,
    result: UpgradeResult,
) -> Result<()> {
    boot.check_path_shape()?;
    let exists = check_regular_if_present(&boot.target_path)?;
    let mut replace = !exists;
    if exists {
        let current = hash_regular_nofollow(&boot.target_path)?;
        ensure!(
            current == boot.to_sha256
                || current == boot.from_sha256
                || result == UpgradeResult::ImageChanged,
            "live core binary differs from both upgrade and backup"
        );
        replace = current != boot.from_sha256;
    }
    ensure!(
        hash_regular_nofollow(&boot.backup_path)? == boot.from_sha256,
        "backup SHA-256 mismatch"
    );
    if let Some(baseline) = &boot.baseline {
        baseline.restore(
            state,
            config.context("profile required to restore this upgrade")?,
            &boot.from_sha256,
        )?;
    }
    if exists && replace && result == UpgradeResult::ImageChanged {
        // Under supervision an unexpected image is never executed or destroyed.
        // Move it aside on the same filesystem before restoring the verified image.
        let rejected = suffixed(&boot.target_path, &format!(".rejected.{}", boot.created_ms));
        ensure!(!rejected.try_exists()?, "rejected image already present");
        fs::rename(&boot.target_path, &rejected)?;
    }
    if replace {
        restore_backup(&boot.target_path, &boot.from_sha256)?;
    }
    complete(state, boot, result)
}

fn bind_target(boot: &PendingCoreUpgrade, executable: &Path) -> Result<()> {
    boot.check_path_shape()?;
    ensure!(
        boot.target_path == canonical_entry_path(executable)?,
        "pending upgrade targets a different executable"
    );
    Ok(())
}

/// Roll back only the same boot. A late failure from an earlier process must
/// never undo a subsequent successful launch.
pub fn rollback_failed_boot(
    state: &Path,
    config: &Path,
    executable: &Path,
    boot: &PendingCoreUpgrade,
) -> Result<bool> {
    let _lock = state_lock(state)?;
    let path = state.join(PENDING);
    if !path.try_exists()? {
        return Ok(false);
    }
    let current: PendingCoreUpgrade = read_json(&path)?;
    if current != *boot {
        return Ok(false);
    }
    bind_target(&current, executable)?;
    restore_core(state, &current, Some(config), UpgradeResult::HealthFailed)?;
    Ok(true)
}

/// Used only by the local CLI with an explicit target. Preserve a rollback
/// journal until every part of the previous, verified profile has been restored.
pub fn rollback_local(config: &Path, executable: &Path) -> Result<()> {
    let state = config
        .parent()
        .context("missing profile directory")?
        .join("state");
    let _lock = state_lock(&state)?;
    let path = state.join(PENDING);
    let boot = if path.try_exists()? {
        read_json::<PendingCoreUpgrade>(&path)?
    } else {
        let last: LastUpgrade = read_json(&state.join(LAST))?;
        ensure!(
            last.result == UpgradeResult::Confirmed,
            "no confirmed upgrade to roll back"
        );
        bind_target(&last.upgrade, executable)?;
        ensure!(
            hash_regular_nofollow(executable)? == last.upgrade.to_sha256,
            "installed executable changed"
        );
        ensure!(
            hash_regular_nofollow(&last.upgrade.backup_path)? == last.upgrade.from_sha256,
            "backup SHA-256 mismatch"
        );
        if let Some(baseline) = &last.upgrade.baseline {
            baseline.validate_backup(&state, config)?;
            ensure!(hash_regular_nofollow(config)? == baseline.config_digest(),
                "the profile changed since upgrade, preserve edits and review the backup before manual rollback");
        }
        let mut boot = last.upgrade;
        boot.attempts = 2;
        boot.supervised = true;
        write_json(&path, &boot)?;
        boot
    };
    bind_target(&boot, executable)?;
    restore_core(&state, &boot, Some(config), UpgradeResult::ManualRollback)
}

/// Returns the pending transaction timestamp, used to bound one watchdog's
/// lifetime. No steady-state process or background updater is necessary.
pub fn prepare_service_boot(config: &Path, executable: &Path) -> Result<Option<u64>> {
    let state = config
        .parent()
        .context("missing profile directory")?
        .join("state");
    let path = state.join(PENDING);
    if !path.try_exists()? {
        return Ok(None);
    }
    let _lock = state_lock(&state)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut boot: PendingCoreUpgrade = read_json(&path)?;
    bind_target(&boot, executable)?;
    let exists = check_regular_if_present(executable)?;
    if exists {
        let hash = hash_regular_nofollow(executable)?;
        if hash == boot.from_sha256 {
            // Power was lost before publication, or after restoring the backup.
            fs::remove_file(path)?;
            return Ok(None);
        }
        if hash != boot.to_sha256 {
            restore_core(&state, &boot, Some(config), UpgradeResult::ImageChanged)?;
            return Ok(None);
        }
    }
    if boot.supervised || !exists {
        restore_core(&state, &boot, Some(config), UpgradeResult::LaunchFailed)?;
        return Ok(None);
    }
    if let Some(baseline) = &boot.baseline {
        baseline.validate_backup(&state, config)?;
    }
    ensure!(
        hash_regular_nofollow(&boot.backup_path)? == boot.from_sha256,
        "invalid recovery executable"
    );
    boot.supervised = true;
    write_json(&path, &boot)?;
    Ok(Some(boot.created_ms))
}

pub fn service_boot_pending(config: &Path, started: u64) -> Result<bool> {
    let path = config
        .parent()
        .context("missing profile directory")?
        .join("state")
        .join(PENDING);
    if !path.try_exists()? {
        return Ok(false);
    }
    let boot: PendingCoreUpgrade = read_json(&path)?;
    Ok(boot.supervised && boot.created_ms == started)
}

pub fn install_recovery_launcher(executable: &Path) -> Result<PathBuf> {
    let path = suffixed(executable, ".recovery");
    check_regular_if_present(&path)?;
    let expected = hash_regular_nofollow(executable)?;
    copy_executable(executable, &path, Some(&expected))?;
    ensure!(
        hash_regular_nofollow(&path)? == expected,
        "recovery launcher verification failed"
    );
    Ok(path)
}
