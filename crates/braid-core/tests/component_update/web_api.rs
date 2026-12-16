#![cfg(unix)]

#[path = "../common/http.rs"]
mod http;

use braid_core::config::BraidConfig;
use braid_core::engine::{BraidEngine, EngineOptions};
use braid_core::identity::Identity;
use braid_core::tun::ChannelPacketDevice;
use braid_core::update::{current_target, ComponentKind, ReleaseSpec, ReleaseStore};
use braid_core::webui::WebUi;
use http::request;
use serde_json::{json, Value};
use std::fs;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn live_trust_scan_and_component_policy_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let path = base.join("braid.yaml");
    let yaml = "node: panel\noverlay: {cidr: '10.173.0.0/16', ip: '10.173.0.1'}\ndrivers: {direct: {listen: '127.0.0.1:0'}}\n";
    fs::write(&path, yaml).unwrap();
    let config = BraidConfig::load(&path).unwrap();
    let signer = Identity::generate();
    let binary = base.join("fixture.sh");
    let bytes = b"#!/bin/sh\ntest \"$1\" = --self-test\n";
    fs::write(&binary, bytes).unwrap();
    let release = ReleaseStore::new(config.update_store_dir(base))
        .pack(
            &signer,
            &ReleaseSpec {
                component: ComponentKind::Vnt,
                target: current_target().into(),
                semver: "1.0.2".into(),
                rank: 14,
                proto_abi: 1,
                notes: Some("Test release".into()),
            },
            &binary,
        )
        .unwrap();
    let (device, _port) = ChannelPacketDevice::new(config.overlay.mtu, 16);
    let mut options = EngineOptions::from_config(&config, base).unwrap();
    options.config_path = Some(path.clone());
    let engine = BraidEngine::start(
        config.clone(),
        Identity::generate(),
        Arc::new(device),
        options,
    )
    .await
    .unwrap();
    let panel = WebUi::start(
        "127.0.0.1:0".parse().unwrap(),
        engine.handle(),
        &config,
        base,
        &path,
    )
    .await
    .unwrap();
    let addr = panel.addr();
    let initial = request(addr, "GET", "/api/updates", None).await;
    assert_eq!(initial.status, 200, "{}", initial.body);
    let initial = initial.json();
    assert_eq!(initial["target"], current_target());
    assert_eq!(initial["enabled"], true);
    let embedded = cfg!(feature = "single-process");
    assert_eq!(initial["embedded"], embedded);
    assert_eq!(
        initial["components"].as_array().unwrap().len(),
        if embedded { 1 } else { 6 }
    );
    assert_eq!(initial["components"][0]["component"], "core");
    let vnt = |value: &Value| {
        value["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["component"] == "vnt")
            .unwrap()
            .clone()
    };
    if !embedded {
        assert!(vnt(&initial)["available"].is_null());
    }
    let method = request(addr, "GET", "/api/updates/config", None).await;
    assert_eq!(method.status, 405);
    assert_eq!(method.header("allow"), Some("POST"));
    for (host, origin) in [
        (addr.to_string(), "http://foreign.example".to_owned()),
        (
            "foreign.example".to_owned(),
            "http://foreign.example".to_owned(),
        ),
    ] {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = r#"{"enabled":false}"#;
        let raw = format!("POST /api/updates/config HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
    let invalid = request(
        addr,
        "POST",
        "/api/updates/config",
        Some(&json!({"serve_port": 0})),
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(fs::read_to_string(&path).unwrap(), yaml);

    let keys = vec![signer.public_key_string()];
    let set = request(
        addr,
        "POST",
        "/api/updates/config",
        Some(&json!({"trusted_signers": keys, "serve_port": 18844})),
    )
    .await;
    assert_eq!(set.status, 200, "{}", set.body);
    let set = set.json();
    assert_eq!(set["restart_required"], false);
    if embedded {
        assert_eq!(set["updates"]["staged_releases"], json!([]));
    } else {
        assert_eq!(vnt(&set["updates"])["available"]["sha256"], release.sha256);
    }
    let cfg = request(addr, "GET", "/api/config", None).await.json();
    assert_eq!(cfg["restart_required"], false);
    assert_eq!(cfg["update"]["serve_port"], 18844);
    assert_eq!(
        BraidConfig::load(&path).unwrap().update.trusted_signers,
        keys
    );
    let scan = request(addr, "POST", "/api/updates/scan", None).await;
    assert_eq!(scan.status, 200, "{}", scan.body);
    if !embedded {
        assert_eq!(
            vnt(&scan.json()["updates"])["available"]["local_cached"],
            true
        );
    }

    let apply = |sha: &str| json!({"component": "vnt", "sha256": sha});
    let malformed = request(addr, "POST", "/api/updates/apply", Some(&apply("../other"))).await;
    assert_eq!(malformed.status, 400);
    let rejected = request(
        addr,
        "POST",
        "/api/updates/apply",
        Some(&apply(&"0".repeat(64))),
    )
    .await;
    assert_eq!(rejected.status, 409);
    let applied = request(
        addr,
        "POST",
        "/api/updates/apply",
        Some(&apply(&release.sha256)),
    )
    .await;
    if embedded {
        // Even a cached artifact with a valid trusted signature cannot be
        // preflighted or installed separately from the linked executable.
        assert_eq!(applied.status, 409, "{}", applied.body);
        assert!(applied.json()["error"]
            .as_str()
            .unwrap()
            .contains("built into Braid"));
        assert!(!base.join("bin").exists());
        assert!(!base.join("state/pending_core_upgrade.json").exists());
        assert_eq!(engine.handle().components().await.unwrap().len(), 1);
        drop(panel);
        engine.shutdown().await.unwrap();
        return;
    }
    assert_eq!(applied.status, 200, "{}", applied.body);
    let applied = applied.json();
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["component"], "vnt");
    assert_eq!(applied["rank"], 14);
    assert_eq!(applied["semver"], "1.0.2");
    assert_eq!(applied["restart_triggered"], false);
    assert_eq!(applied["restart_required"], false);
    assert_eq!(fs::read(base.join("bin/braid-vnt")).unwrap(), bytes);
    let updates = request(addr, "GET", "/api/updates", None).await.json();
    assert_eq!(vnt(&updates)["installed"]["sha256"], release.sha256);
    let revoked = request(
        addr,
        "POST",
        "/api/updates/config",
        Some(&json!({"trusted_signers": []})),
    )
    .await;
    assert_eq!(revoked.status, 200);
    assert!(vnt(&revoked.json()["updates"])["available"].is_null());
    drop(panel);
    engine.shutdown().await.unwrap();
}
