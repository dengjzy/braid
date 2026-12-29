//! Read-only live checks and an explicitly typed support export.
use anyhow::{Context, Result};
use braid_core::admin::{self, PingResult};
use braid_core::config::BraidConfig;
use braid_core::diagnostics::{read_history, Check, Level, LogPage, Probe, Report};
use braid_core::engine::EngineStatus;
use clap::Args;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::timeout;

async fn request<T: DeserializeOwned>(socket: &Path, method: &str, params: Value) -> Result<T> {
    timeout(Duration::from_secs(20), admin::call(socket, method, params))
        .await
        .context("admin request timed out")?
}

#[derive(Args)]
pub(crate) struct Logs {
    #[arg(long)]
    admin_sock: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["admin_sock", "debug_minutes"])]
    config: Option<PathBuf>,
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=512))]
    limit: u16,
    /// Minimum severity.
    #[arg(long, default_value = "debug", value_parser = ["debug", "info", "warn", "error"])]
    level: String,
    /// Record channel counters every ten seconds for 1..30 minutes. Zero stops sampling.
    #[arg(long, value_parser = clap::value_parser!(u64).range(0..=30))]
    debug_minutes: Option<u64>,
    #[arg(long)]
    json: bool,
}

impl Logs {
    pub async fn run(self) -> Result<()> {
        let page: LogPage = if let Some(path) = self.config {
            let cfg = BraidConfig::load(&path)
                .map_err(|_| anyhow::anyhow!("cannot read log configuration"))?;
            let level = serde_json::from_value(Value::String(self.level))?;
            let base = path.parent().unwrap_or(Path::new("."));
            let entries = read_history(base, &cfg.logging, self.limit.into(), level)?;
            LogPage {
                persistent: cfg.logging.persist,
                write_error: false,
                dropped: 0,
                debug_remaining_secs: 0,
                entries,
            }
        } else {
            let socket = self.admin_sock.unwrap_or_else(admin::default_socket_path);
            let params = json!({
                "limit": self.limit,
                "level": self.level,
                "debug_minutes": self.debug_minutes,
            });
            request(&socket, "logs", params).await?
        };
        if self.json {
            println!("{}", serde_json::to_string(&page)?);
            return Ok(());
        }
        if page.write_error || page.dropped > 0 {
            eprintln!(
                "Log incomplete. Write error {}, dropped {}",
                page.write_error, page.dropped
            );
        }
        if page.debug_remaining_secs > 0 || self.debug_minutes.is_some() {
            eprintln!("Channel sampling remaining {}s", page.debug_remaining_secs);
        }
        for event in &page.entries {
            let mut fields = serde_json::to_value(event)?;
            let fields = fields.as_object_mut().unwrap();
            for name in ["timestamp_ms", "level", "event", "run"] {
                fields.remove(name);
            }
            let fields = fields
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            let run = event
                .run
                .map(|run| {
                    let (a, b, c) = run.version;
                    format!("v{a}.{b}.{c} #{} run={:08x} ", run.rank, run.id)
                })
                .unwrap_or_default();
            println!(
                "{} {run}{:5?} {:?} {fields}",
                event.timestamp_ms, event.level, event.event
            );
        }
        Ok(())
    }
}

pub async fn diagnose(
    socket: Option<PathBuf>,
    peer: Option<&str>,
    port: Option<u16>,
    export: Option<PathBuf>,
) -> Result<()> {
    let socket = socket.unwrap_or_else(admin::default_socket_path);
    let report = checked_report(&socket, peer, port).await?;
    let output = serde_json::to_vec_pretty(&report)?;
    match export {
        Some(path) => {
            save_report(&path, &output)?;
            println!("Saved redacted diagnostics to {}", path.display());
        }
        None => println!("{}", std::str::from_utf8(&output)?),
    }
    Ok(())
}

fn save_report(path: &Path, data: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    temp.write_all(data)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)
        .context("cannot save report, choose a new filename")?;
    Ok(())
}

/// Only publish timings and fixed check codes. The address, name, port and
/// transport errors stay local to this request.
async fn checked_report(socket: &Path, peer: Option<&str>, port: Option<u16>) -> Result<Report> {
    let mut report: Report = request(socket, "diagnostics", json!({})).await?;
    let Some(name) = peer else { return Ok(report) };
    let fused_ms = request::<PingResult>(socket, "ping", json!({"peer":name, "count":1}))
        .await
        .ok()
        .and_then(|result| result.rounds.first().and_then(|round| round.fused_ms));
    let mut probe = Probe {
        fused_ms,
        tcp_connected: None,
        tcp_connect_ms: None,
    };
    if fused_ms.is_none() {
        report.checks.push(Check {
            level: Level::Error,
            code: "peer_probe_failed".into(),
            hint: "Verify the peer name, pairing and available channels.".into(),
        });
    } else if let Some(port) = port {
        if report.tun {
            probe.tcp_connect_ms = tcp_probe(socket, name, port).await.ok();
            probe.tcp_connected = Some(probe.tcp_connect_ms.is_some());
        }
        if probe.tcp_connected == Some(true) {
            report.checks.push(Check {
                level: Level::Info,
                code: "application_connected".into(),
                hint: "TCP connection established through the overlay.".into(),
            });
        } else {
            report.checks.push(Check {
                level: Level::Error,
                code: "application_unreachable".into(),
                hint: "Check the tunnel, the remote TCP listener and its firewall.".into(),
            });
        }
    }
    report.probe = Some(probe);
    Ok(report)
}

pub async fn live(
    socket: Option<PathBuf>,
    peer: Option<String>,
    port: Option<u16>,
    as_json: bool,
) -> bool {
    let socket = socket.unwrap_or_else(admin::default_socket_path);
    let mut checks = Vec::new();
    let mut reachable = 0;
    let mut peer_count = 0;
    let mut fused_ms = None;
    let mut tcp_connect_ms = None;
    match checked_report(&socket, peer.as_deref(), port).await {
        Ok(report) => {
            checks = report.checks;
            reachable = report.reachable;
            peer_count = report.peer_count;
            if let Some(probe) = report.probe {
                fused_ms = probe.fused_ms;
                tcp_connect_ms = probe.tcp_connect_ms;
            }
        }
        Err(_) => checks.push(Check {
            level: Level::Error,
            code: "admin_unavailable".into(),
            hint: "Check whether Braid is running, the socket path, permissions and node version."
                .into(),
        }),
    }
    let errors = checks.iter().filter(|c| c.level == Level::Error).count();
    let warnings = checks.iter().filter(|c| c.level == Level::Warn).count();
    if as_json {
        println!(
            "{}",
            json!({"ok":errors == 0, "offline":false, "checks":checks,
            "errors":errors, "warnings":warnings, "fused_ms":fused_ms, "tcp_connect_ms":tcp_connect_ms, "reachable":reachable, "peer_count":peer_count})
        );
    } else {
        println!("Authenticated peers {reachable}/{peer_count}");
        if let Some(ms) = fused_ms {
            println!("Peer probe {ms:.1} ms");
        }
        if let Some(ms) = tcp_connect_ms {
            println!("TCP connect {ms:.1} ms");
        }
        for check in checks {
            println!("[{:?}] {}  {}", check.level, check.code, check.hint);
        }
        println!("{errors} errors, {warnings} warnings");
    }
    errors == 0
}

async fn tcp_probe(socket: &Path, name: &str, port: u16) -> Result<f64> {
    let status: EngineStatus = request(socket, "status", json!({})).await?;
    let peer = status.peers.get(name).context("unknown peer")?;
    let stream = tokio::net::TcpSocket::new_v4()?;
    stream.bind((status.overlay_ip, 0).into())?;
    let start = std::time::Instant::now();
    timeout(
        Duration::from_secs(3),
        stream.connect((peer.ip, port).into()),
    )
    .await??;
    Ok(start.elapsed().as_secs_f64() * 1000.0)
}

pub async fn updates(socket: Option<PathBuf>, check: bool, as_json: bool) -> Result<()> {
    let socket = socket.unwrap_or_else(admin::default_socket_path);
    let method = if check { "check_updates" } else { "updates" };
    let status: Value = request(&socket, method, json!({})).await?;
    if as_json {
        println!("{status}");
        return Ok(());
    }
    println!(
        "Target {}  Enabled {}  Pending restart {}",
        status["target"], status["enabled"], status["pending_core_upgrade"]
    );
    if let Some(feed) = status.get("feed") {
        println!("Index {feed}");
    }
    for row in status["components"].as_array().into_iter().flatten() {
        let installed = &row["installed"];
        println!(
            "{}  {} #{}",
            row["component"], installed["semver"], installed["rank"]
        );
        let offer = &row["available"];
        if !offer.is_null() {
            println!(
                "  {} #{}  upgrade={}  {}",
                offer["semver"], offer["rank"], offer["is_upgrade"], offer["sha256"]
            );
            if let Some(reason) = offer["incompatible_reason"].as_str() {
                println!("  {reason}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn export_does_not_overwrite_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let dst = root.path().join("report.json");
        super::save_report(&dst, b"{}").unwrap();
        assert!(super::save_report(&dst, b"bad").is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"{}\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dst).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
