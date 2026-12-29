use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use braid_core::identity::parse_public_key;
use braid_core::update::SignedReleaseManifest;
use serde_json::Value;

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("braid-release-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn release(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_braid"))
        .arg("release")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn keygen_pack_and_inspect_a_configured_store() {
    let dir = TestDirectory::new();
    let base = &dir.0;
    let keygen = ["keygen", "--out", "release.key"];
    let key = success(release(base, &keygen)).trim().to_owned();
    let verifier = parse_public_key(&key).unwrap();
    assert!(!release(base, &keygen).status.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(base.join("release.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let yaml = format!("node: build\noverlay: {{ip: 10.172.0.1, cidr: 10.172.0.0/16}}\nupdate:\n  store_dir: packages\n  trusted_signers: ['{key}']\n");
    fs::write(base.join("braid.yaml"), yaml).unwrap();
    let binary = b"cross-compiled release fixture";
    fs::write(base.join("fixture"), binary).unwrap();
    let component = "core";
    let packed = success(release(
        base,
        &[
            "pack",
            "--config",
            "braid.yaml",
            "--key",
            "release.key",
            "--component",
            component,
            "--binary",
            "fixture",
            "--target",
            "darwin-arm64",
            "--rank",
            "32",
            "--semver",
            "1.3.4",
            "--notes",
            "CLI test",
        ],
    ));
    let manifest: SignedReleaseManifest = serde_json::from_str(&packed).unwrap();
    manifest.verify(&[verifier]).unwrap();
    assert_eq!(manifest.target, "darwin-arm64");
    assert_eq!(manifest.rank, 32);
    assert_eq!(manifest.size, binary.len() as u64);
    assert_eq!(
        fs::read(base.join(format!("packages/{}.bin", manifest.sha256))).unwrap(),
        binary
    );
    let detailed = success(release(base, &["list", "--config", "braid.yaml", "--json"]));
    let list: Value = serde_json::from_str(&detailed).unwrap();
    assert_eq!(list["releases"].as_array().unwrap().len(), 1);
    assert_eq!(list["releases"][0]["trusted"], true);
    assert_eq!(
        list["installed"]["core"]["semver"],
        env!("CARGO_PKG_VERSION")
    );
    assert!(list["installed"]["core"]["rank"].is_number());
    let human = success(release(base, &["list", "--store", "packages"]));
    assert!(human.contains(&format!("{component} darwin-arm64 1.3.4 rank 32")));
    assert_eq!(list["installed"].as_object().unwrap().len(), 1);
    let blocked = release(
        base,
        &[
            "pack",
            "--key",
            "release.key",
            "--component",
            "netbird",
            "--binary",
            "fixture",
        ],
    );
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("built into Braid"));
    assert!(human.contains("untrusted"));
    assert!(human.contains("core:"));
    assert!(!release(
        base,
        &[
            "pack",
            "--key",
            "release.key",
            "--component",
            "core",
            "--binary",
            "fixture",
            "--semver",
            "1.1"
        ]
    )
    .status
    .success());
}

#[test]
fn publishing_index_pins_selected_package_and_rejects_older_sequence() {
    use braid_core::crypto::unix_time_ms;
    use braid_core::update::{ReleaseChannel, SignedIndex};
    let dir = TestDirectory::new();
    let base = &dir.0;
    let key = success(release(base, &["keygen", "--out", "release.key"]));
    let verifier = parse_public_key(key.trim()).unwrap();
    fs::write(base.join("fixture"), b"build fixture").unwrap();
    let packed = success(release(
        base,
        &[
            "pack",
            "--store",
            "publish",
            "--key",
            "release.key",
            "--component",
            "core",
            "--binary",
            "fixture",
            "--drivers",
            "direct,tailscale,netbird,zerotier,easytier,vnt",
            "--channel",
            "preview",
            "--minimum-version",
            "0.1.0",
            "--semver",
            "0.2.0",
            "--rank",
            "501",
            "--commit",
            "123abcd",
            "--valid-days",
            "60",
        ],
    ));
    let manifest: SignedReleaseManifest = serde_json::from_str(&packed).unwrap();
    let publish = |sequence, digest| {
        release(
            base,
            &[
                "index",
                "--store",
                "publish",
                "--key",
                "release.key",
                "--sequence",
                sequence,
                "--sha256",
                digest,
                "--valid-days",
                "14",
            ],
        )
    };
    let index: SignedIndex =
        serde_json::from_str(&success(publish("12", &manifest.sha256))).unwrap();
    index.verify(&[verifier], unix_time_ms()).unwrap();
    assert_eq!(index.sequence, 12);
    assert_eq!(index.releases, [manifest.clone()]);
    let policy = manifest.policy.as_ref().unwrap();
    assert_eq!(policy.drivers.len(), 6);
    assert_eq!(policy.channel, ReleaseChannel::Preview);
    assert!(!publish("11", &manifest.sha256).status.success());
    assert!(!publish("13", &"0".repeat(64)).status.success());
    let saved: SignedIndex =
        serde_json::from_slice(&fs::read(base.join("publish/index.json")).unwrap()).unwrap();
    assert_eq!(index, saved);
}

#[cfg(unix)]
#[tokio::test]
async fn supervised_core_apply_and_no_tun_boot_confirmation() {
    use braid_core::identity::Identity;
    use braid_core::update::{
        current_target, stage_and_swap_core, ComponentKind, PendingCoreUpgrade, ReleaseSpec,
        ReleaseStore,
    };
    use std::{net::SocketAddr, process::Stdio, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::time::{sleep, timeout};

    let dir = TestDirectory::new();
    let base = &dir.0;
    let target = base.join("braid");
    fs::write(&target, b"previous core").unwrap();
    let state = base.join("state");
    let store = ReleaseStore::new(base.join("releases"));
    let signer = Identity::generate();
    let keys = [signer.public_key()];
    let mut spec = ReleaseSpec {
        component: ComponentKind::Core,
        target: current_target().into(),
        semver: "1.0.0".into(),
        rank: 2,
        proto_abi: 1,
        notes: None,
    };
    // Run a private copy of the CLI inside a real pending upgrade.
    let current = store
        .pack(&signer, &spec, Path::new(env!("CARGO_BIN_EXE_braid")))
        .unwrap();
    stage_and_swap_core(&store, &current, &keys, &target, &state)
        .await
        .unwrap();
    let pending_path = state.join("pending_core_upgrade.json");
    assert!(pending_path.is_file());
    // The candidate must accept both binary and configuration preflight.
    let next_bytes = b"#!/bin/sh\ntest \"$1\" = --version || test \"$1\" = check-config\n";
    let next_source = base.join("next");
    fs::write(&next_source, next_bytes).unwrap();
    spec.rank += 1;
    let next = store.pack(&signer, &spec, &next_source).unwrap();
    Identity::generate()
        .write(base.join("identity.key"))
        .unwrap();
    fs::write(base.join("braid.yaml"), format!(
        "node: fixture\noverlay: {{ip: 10.177.0.1, cidr: 10.177.0.0/24}}\ndrivers: {{direct: {{listen: '127.0.0.1:0'}}}}\nupdate: {{trusted_signers: ['{}']}}\n",
        signer.public_key_string()
    )).unwrap();
    let mut child = tokio::process::Command::new(&target)
        .args([
            "up",
            "--config",
            "braid.yaml",
            "--no-tun",
            "--no-open",
            "--ui",
            "127.0.0.1:0",
            "--admin-sock",
            "admin.sock",
        ])
        .env("INVOCATION_ID", "test-service")
        .current_dir(base)
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let deadline = Duration::from_secs(60);
    let addr: SocketAddr = timeout(deadline, async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(url) = line.strip_prefix("Braid panel: http://") {
                return url.trim_end_matches('/').parse().unwrap();
            }
        }
        panic!("upgraded CLI exited before opening the panel");
    })
    .await
    .unwrap();
    timeout(deadline, async {
        while pending_path.exists() {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("healthy no-TUN boot confirms the first upgrade");

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let payload = serde_json::json!({"component": "core", "sha256": next.sha256}).to_string();
    let request = format!("POST /api/updates/apply HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    timeout(deadline, stream.read_to_string(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{raw}");
    let result: Value = serde_json::from_str(body).unwrap();
    assert_eq!(result["restart_triggered"], true);
    assert_eq!(result["restart_required"], false);
    assert!(timeout(deadline, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(fs::read(target).unwrap(), next_bytes);
    let pending: PendingCoreUpgrade =
        serde_json::from_slice(&fs::read(pending_path).unwrap()).unwrap();
    assert_eq!(pending.attempts, 0);
    assert_eq!(pending.from_sha256, current.sha256);
    assert_eq!(pending.to_sha256, next.sha256);
}
