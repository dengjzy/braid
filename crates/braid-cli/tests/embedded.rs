#![cfg(all(feature = "embedded", target_os = "linux"))]

use braid_core::{admin, identity::Identity};
use serde_json::{json, Value};
use std::fs;
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

const BIN: &str = env!("CARGO_BIN_EXE_braid");
const DRIVERS: [&str; 5] = ["tailscale", "netbird", "easytier", "vnt", "zerotier"];
const DEADLINE: Duration = Duration::from_secs(15);

fn no_children(pid: u32) {
    // Linux accounts for a child's creating thread, which need not be main.
    for task in fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let file = task.unwrap().path().join("children");
        match fs::read_to_string(file) {
            Ok(children) => assert!(children.trim().is_empty(), "channel spawned {children}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => panic!("{e}"),
        }
    }
}

async fn wait_for_node(socket: &Path, pid: u32, sleeping: Option<&str>) -> Vec<Value> {
    timeout(DEADLINE, async {
        loop {
            no_children(pid);
            if let Ok(channels) = admin::call::<Vec<Value>>(socket, "components", json!({})).await {
                if channels.len() == 6
                    && channels.iter().all(|c| {
                        if sleeping == c["driver"].as_str() {
                            c["state"] == "sleeping" && c["online"] == false
                        } else {
                            c["state"] == "running" && c["online"] == true
                        }
                    })
                {
                    return channels;
                }
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("channels did not converge")
}

fn endpoint(c: &Value) -> SocketAddr {
    if c["driver"] == "direct" {
        return c["direct_addr"].as_str().unwrap().parse().unwrap();
    }
    assert_eq!(c["mock_loopback"], true);
    assert_eq!(c["detail"], "mock_loopback");
    let start = &c["sidecar"]["start"];
    assert_eq!(start["self_underlay_ip"], "127.0.0.1");
    let port = u16::try_from(start["listen_port"].as_u64().unwrap()).unwrap();
    assert_ne!(port, 0);
    ([127, 0, 0, 1], port).into()
}

#[tokio::test]
async fn foreground_node_owns_all_six_sockets_and_never_runs_legacy_binaries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let socket = root.join("admin.sock");
    let config = root.join("braid.yaml");
    Identity::generate()
        .write(root.join("identity.key"))
        .unwrap();
    let trap = root.join("legacy-worker");
    fs::write(&trap, "#!/bin/sh\n: > \"$HOME/worker-was-run\"\nexit 1\n").unwrap();
    fs::set_permissions(&trap, fs::Permissions::from_mode(0o700)).unwrap();
    let mut drivers = json!({"direct":{"listen":"127.0.0.1:0"}});
    for name in DRIVERS {
        drivers[name] = json!({"enabled":true,
            "binary":if name == "netbird" { "legacy-worker" } else { "not-installed" },
            "driver_config":{"mock_loopback":true,"mock_bind_addr":"127.0.0.1:0"}});
    }
    let yaml = json!({"node":"test","overlay":{"cidr":"10.173.0.0/16","ip":"10.173.0.1"},
        "drivers":drivers, "update":{"enabled":false}});
    fs::write(&config, yaml.to_string()).unwrap();
    let mut child = Command::new(BIN)
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_RUNTIME_DIR", root)
        .env("TOKIO_WORKER_THREADS", "2")
        .args(["up", "--no-tun", "--no-ui", "--config"])
        .arg(&config)
        .arg("--admin-sock")
        .arg(&socket)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let initial = wait_for_node(&socket, pid, None).await;
    let status: Value = admin::call(&socket, "status", json!({})).await.unwrap();
    assert_eq!(status["embedded"], true);
    assert_eq!(status["pid"], pid);
    assert!(status["rss_bytes"].as_u64().unwrap() > 0);
    for c in &initial {
        assert_eq!(c["embedded"], true);
        assert!(c["sidecar"]["pid"].is_null() && c["sidecar"]["sha256"].is_null());
        assert!(c["binary"].is_null() && c["rss_bytes"].is_null());
        assert!(UdpSocket::bind(endpoint(c)).is_err());
    }
    let _: Value = admin::call(&socket, "sleep", json!({"driver":"netbird"}))
        .await
        .unwrap();
    let sleeping = wait_for_node(&socket, pid, Some("netbird")).await;
    assert!(sleeping.iter().find(|c| c["driver"] == "netbird").unwrap()["sidecar"].is_null());
    let _: Value = admin::call(&socket, "wake", json!({"driver":"netbird"}))
        .await
        .unwrap();
    let active = wait_for_node(&socket, pid, None).await;
    for c in &active {
        assert_eq!(
            c["generation"],
            if c["driver"] == "netbird" { 2 } else { 1 }
        );
    }
    no_children(pid);
    assert!(!root.join("worker-was-run").exists());
    assert!(!root.join("sock").exists());
    // SAFETY: This is the foreground process we own and have not reaped.
    assert_eq!(
        unsafe { libc::kill(pid.try_into().unwrap(), libc::SIGTERM) },
        0
    );
    assert!(timeout(DEADLINE, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!socket.exists());
    for c in &active {
        UdpSocket::bind(endpoint(c)).unwrap();
    }
}
