//! Reproduce the documented two-profile setup using only temporary identities.

use braid_core::config::BraidConfig;
use std::path::Path;
use std::process::{Command, Output};

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_braid"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn success(dir: &Path, args: &[&str]) -> String {
    let output = cli(dir, args);
    // Neither arguments nor output may be copied into a failed test report.
    assert!(output.status.success(), "{} failed", args[0]);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn custom_subnet_requires_initialization_and_preserves_both_addresses() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let subnet = "172.29.73.0/24";
    let init = |dir, name, ip| {
        success(dir, &["init", "--name", name, "--cidr", subnet, "--ip", ip]);
    };
    init(a.path(), "desk", "172.29.73.10");
    let offer = success(
        a.path(),
        &[
            "invite",
            "--config",
            "braid.yaml",
            "--endpoint",
            "192.0.2.1:7733",
        ],
    );
    let join =
        |ticket: &str, dir: &Path| success(dir, &["join", ticket.trim(), "--config", "braid.yaml"]);

    // Legacy tickets do not carry a prefix. Never guess it or leave a partial profile.
    let failed = cli(
        b.path(),
        &[
            "join",
            offer.trim(),
            "--config",
            "braid.yaml",
            "--name",
            "laptop",
            "--ip",
            "172.29.73.20",
        ],
    );
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("--cidr"));
    assert!(!b.path().join("braid.yaml").exists());
    assert!(!b.path().join("identity.key").exists());

    init(b.path(), "laptop", "172.29.73.20");
    let reply = join(&offer, b.path());
    join(&reply, a.path());
    let desk = BraidConfig::load(&a.path().join("braid.yaml")).unwrap();
    let laptop = BraidConfig::load(&b.path().join("braid.yaml")).unwrap();
    assert_eq!(desk.overlay.cidr.to_string(), subnet);
    assert_eq!(desk.overlay.cidr, laptop.overlay.cidr);
    assert_eq!(desk.overlay.ip.to_string(), "172.29.73.10");
    assert_eq!(laptop.overlay.ip.to_string(), "172.29.73.20");
    assert_eq!(desk.peers["laptop"].ip, laptop.overlay.ip);
    assert_eq!(laptop.peers["desk"].ip, desk.overlay.ip);
}
