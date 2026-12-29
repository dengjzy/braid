//! Only pending upgrades need a short-lived watchdog. On ordinary service
//! starts, exec replaces this launcher in place without changing the main PID.
use anyhow::{ensure, Context, Result};
use braid_core::update::{prepare_service_boot, service_boot_pending};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const WATCH_PID: &str = "BRAID_RECOVERY_WATCH_PID";

#[derive(clap::Args)]
pub(crate) struct Launch {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    admin_sock: PathBuf,
    #[arg(long)]
    no_ui: bool,
    #[arg(long)]
    no_open: bool,
    #[arg(long)]
    no_tun: bool,
}

fn target(launcher: &Path) -> Result<PathBuf> {
    let stem = launcher
        .file_name()
        .context("missing launcher name")?
        .as_bytes()
        .strip_suffix(b".recovery")
        .context("expected a .recovery launcher")?;
    ensure!(
        !stem.is_empty() && stem != b".." && stem != b".",
        "invalid launcher name"
    );
    Ok(launcher.with_file_name(OsStr::from_bytes(stem)))
}

impl Launch {
    pub(crate) fn run(self) -> Result<()> {
        let launcher = std::env::current_exe()?;
        let executable = target(&launcher)?;
        let mut command = Command::new(&executable);
        command
            .arg("up")
            .arg("--config")
            .arg(&self.config)
            .arg("--admin-sock")
            .arg(&self.admin_sock)
            .env("BRAID_RECOVERY_LAUNCHER", "1")
            .env_remove(WATCH_PID);
        if self.no_ui {
            command.arg("--no-ui");
        }
        if self.no_open {
            command.arg("--no-open");
        }
        if self.no_tun {
            command.arg("--no-tun");
        }
        if let Some(started) = prepare_service_boot(&self.config, &executable)? {
            let mut watcher = Command::new(&launcher)
                .arg("service-watch")
                .arg("--config")
                .arg(&self.config)
                .arg("--started")
                .arg(started.to_string())
                .arg("--parent")
                .arg(std::process::id().to_string())
                .stdin(Stdio::null())
                .spawn()
                .context("start upgrade watchdog")?;
            let error = command.env(WATCH_PID, watcher.id().to_string()).exec();
            let _ = watcher.kill();
            let _ = watcher.wait();
            eprintln!("Cannot start upgraded executable ({error}), recovering previous version");
            // The durable attempt marker precedes exec. A second entry restores
            // the verified backup even if the new executable never reached main.
            ensure!(
                prepare_service_boot(&self.config, &executable)?.is_none(),
                "recovery journal changed"
            );
            command.env_remove(WATCH_PID);
        }
        Err(command.exec()).context("start Braid service")
    }
}

fn own_parent(pid: libc::pid_t) -> bool {
    // SAFETY: getppid has no preconditions. Never signal init or a process
    // after reparenting, even if the original PID has since been reused.
    pid > 1 && unsafe { libc::getppid() } == pid
}

pub(crate) async fn watch(config: &Path, started: u64, parent: u32) -> Result<()> {
    target(&std::env::current_exe()?)?;
    let parent = libc::pid_t::try_from(parent)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while own_parent(parent) && service_boot_pending(config, started)? {
        if tokio::time::Instant::now() >= deadline {
            for signal in [libc::SIGTERM, libc::SIGKILL] {
                if !service_boot_pending(config, started)? || !own_parent(parent) {
                    break;
                }
                // SAFETY: the checked positive PID is the parent launched for this transaction.
                unsafe { libc::kill(parent, signal) };
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

pub(crate) fn reap_watchdog() {
    let Some(pid) = std::env::var(WATCH_PID)
        .ok()
        .and_then(|s| s.parse::<libc::pid_t>().ok())
        .filter(|p| *p > 1)
    else {
        return;
    };
    tokio::spawn(async move {
        loop {
            // SAFETY: a specific child only. No pointer is dereferenced with a null status.
            if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}
