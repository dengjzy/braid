//! Launch one program using the running daemon's application proxy.
use anyhow::{ensure, Context, Result};
use braid_core::{admin, config::ExitMode, engine::EngineStatus};
use std::{ffi::OsString, net::SocketAddr, path::Path, process::Command};

fn active_proxy(status: &EngineStatus) -> Result<SocketAddr> {
    let exit = &status.exit_node;
    ensure!(
        exit.config.mode == ExitMode::Proxy && !exit.config.advertise,
        "select an exit node in application proxy mode first"
    );
    let name = exit
        .config
        .use_node
        .as_deref()
        .context("no exit node selected")?;
    ensure!(name != status.node, "cannot use the local node as an exit");
    let peer = status
        .peers
        .get(name)
        .context("selected exit node is unknown")?;
    ensure!(
        peer.can_exit && peer.exit_proxy_port != 0,
        "selected node is not advertising an exit proxy"
    );
    ensure!(
        peer.session_ids.is_some()
            && peer
                .links
                .iter()
                .any(|link| link.primary && link.state.is_up()),
        "selected exit has no active session or usable path"
    );
    ensure!(
        exit.proxy_active && exit.proxy_error.is_none() && exit.config.local_proxy_listen.is_some(),
        "local exit proxy is inactive or unavailable"
    );
    // The requested port may already be occupied by another application.
    let bound = exit
        .local_proxy_bound
        .context("no bound exit proxy address reported by the daemon")?;
    ensure!(
        bound.ip().to_canonical().is_loopback() && bound.port() != 0,
        "expected an actual loopback proxy address"
    );
    Ok(bound)
}

pub(crate) async fn run(socket: &Path, argv: &[OsString]) -> Result<()> {
    let (program, args) = argv
        .split_first()
        .context("use braid via -- PROGRAM [ARGS...]")?;
    let status: EngineStatus = admin::call(socket, "status", serde_json::json!({})).await?;
    let bound = active_proxy(&status)?;
    let http = format!("http://{bound}");
    let socks = format!("socks5h://{bound}");
    let mut command = Command::new(program);
    command.args(args);
    for key in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
        command.env(key, &http);
    }
    command
        .env("ALL_PROXY", &socks)
        .env("all_proxy", &socks)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");

    // Preserve terminal handling, signals and the exact exit status on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("could not execute requested program")
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .context("could not execute requested program")?;
        std::process::exit(status.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_only_a_bound_loopback_proxy_on_a_live_exit() {
        let status: EngineStatus = serde_json::from_value(json!({
            "node": "client", "overlay_ip": "10.173.0.2",
            "exit_node": {
                "mode": "proxy", "use_node": "gateway", "proxy_active": true,
                "os_route_active": false, "local_proxy_listen": "[::1]:7736",
                "local_proxy_bound": "[::1]:54321"
            },
            "peers": {"gateway": {
                "ip": "10.173.0.3", "session_ids": [1,2], "can_exit": true,
                "links": [{"id": "direct", "state": "up", "mode": "active_probe",
                    "primary": true, "backup": false, "loss_rate": 0.0, "jitter_ms": 0.0,
                    "relay": false, "tcp": false}]
            }}
        }))
        .unwrap();
        assert_eq!(active_proxy(&status).unwrap().to_string(), "[::1]:54321");

        let reject = |edit: fn(&mut EngineStatus)| {
            let mut changed = status.clone();
            edit(&mut changed);
            assert!(active_proxy(&changed).is_err());
        };
        reject(|s| s.exit_node.config.mode = ExitMode::Tun);
        reject(|s| s.exit_node.config.use_node = None);
        reject(|s| s.exit_node.proxy_active = false);
        reject(|s| s.exit_node.proxy_error = Some("unavailable".into()));
        reject(|s| s.exit_node.local_proxy_bound = None);
        reject(|s| s.exit_node.local_proxy_bound = Some("127.0.0.1:0".parse().unwrap()));
        reject(|s| s.exit_node.local_proxy_bound = Some("10.173.0.2:7736".parse().unwrap()));
        reject(|s| s.peers.clear());
        reject(|s| s.peers.get_mut("gateway").unwrap().can_exit = false);
        reject(|s| s.peers.get_mut("gateway").unwrap().session_ids = None);
        reject(|s| s.peers.get_mut("gateway").unwrap().links.clear());
    }
}
