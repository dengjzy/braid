//! Confirm a real boot through the local admin transport. When the previous
//! node had a working path, require an authenticated reply from a known peer.
use anyhow::{ensure, Context, Result};
use braid_core::admin;
use braid_core::config::BraidConfig;
use braid_core::diagnostics::Event;
use braid_core::engine::{EngineHandle, EngineStatus};
use braid_core::identity::Identity;
use braid_core::update::{
    confirm_core_upgrade_if_matches, rollback_failed_boot, PendingCoreUpgrade,
};
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tokio::time::{sleep, timeout};

async fn healthy(
    engine: &EngineHandle,
    path: &Path,
    socket: &Path,
    boot: &PendingCoreUpgrade,
    no_tun: bool,
) -> Result<bool> {
    let status: EngineStatus = admin::call(socket, "status", json!({})).await?;
    let local = engine.status().await?;
    if status.pid != Some(std::process::id())
        || status.overlay_ip != local.overlay_ip
        || status.node != local.node
        || (!no_tun && status.exit_node.tun_name.is_none())
        || status.exit_node.os_route_error.is_some()
        || status.exit_node.proxy_error.is_some()
    {
        return Ok(false);
    }
    let config = BraidConfig::load(path)?;
    if config.overlay.ip != status.overlay_ip || config.node != status.node {
        return Ok(false);
    }
    let identity = Identity::load(
        config.private_key_path(path.parent().context("missing profile directory")?),
    )?;
    if let Some(baseline) = &boot.baseline {
        if !baseline.matches_node(&identity, &status) {
            return Ok(false);
        }
        if baseline.needs_probe() {
            let mut probes = tokio::task::JoinSet::new();
            for name in baseline.probe_candidates(&config) {
                if status.peers.get(&name).is_some_and(|p| {
                    p.session_ids.is_some() && p.links.iter().any(|l| l.state.is_up())
                }) {
                    let handle = engine.clone();
                    probes.spawn(async move {
                        handle.ping(&name).await.is_ok_and(|r| r.fused_ms.is_some())
                    });
                }
            }
            while let Some(probe) = probes.join_next().await {
                if probe.unwrap_or(false) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) async fn confirm_boot(
    engine: &EngineHandle,
    path: &Path,
    state: &Path,
    socket: &Path,
    boot: &PendingCoreUpgrade,
    no_tun: bool,
) -> Result<()> {
    let executable = std::env::current_exe()?;
    ensure!(
        executable.canonicalize()? == boot.target_path,
        "core executable changed while starting"
    );
    let health = timeout(Duration::from_secs(90), async {
        if !no_tun {
            sleep(Duration::from_secs(10)).await;
        }
        while !healthy(engine, path, socket, boot, no_tun)
            .await
            .unwrap_or(false)
        {
            sleep(Duration::from_secs(2)).await;
        }
    })
    .await;
    if health.is_ok() {
        let state = state.to_owned();
        let boot = boot.clone();
        let confirmed =
            tokio::task::spawn_blocking(move || confirm_core_upgrade_if_matches(&state, &boot))
                .await??;
        ensure!(confirmed, "upgrade journal changed before confirmation");
        engine.log_event(Event::UpdateConfirmed);
        tracing::info!("core upgrade confirmed");
        return Ok(());
    }
    if rollback_failed_boot(state, path, &executable, boot)? {
        engine.log_event(Event::UpdateRolledBack);
        anyhow::bail!(
            "upgrade health checks timed out, restored the previous version. Restart Braid"
        );
    }
    anyhow::bail!("upgrade health checks timed out, transaction already changed")
}
