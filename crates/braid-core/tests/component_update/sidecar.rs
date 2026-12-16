#![cfg(unix)]

use braid_core::config::{BraidConfig, DriverKind};
use braid_core::engine::{BraidEngine, EngineHandle, EngineOptions};
use braid_core::identity::Identity;
use braid_core::transport::SidecarSnapshot;
use braid_core::tun::ChannelPacketDevice;
use braid_core::update::{current_target, ComponentKind, ReleaseSpec, ReleaseStore};
use braid_proto::rpc::{decode_ndjson, encode_ndjson, Request, RequestMethod, Response};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::UdpSocket;
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const CONTROL_SOCKET: &str = "BRAID_UPDATE_TEST_CONTROL_SOCKET";

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

fn binary(base: &Path, version: &str, test_status: u8, crash: bool) -> String {
    let start = if crash {
        "exit 37".into()
    } else {
        format!(
            "{CONTROL_SOCKET}=\"$2\" BRAID_UPDATE_TEST_VERSION={version} exec {} --exact sidecar::mock_process",
            shell_path(&std::env::current_exe().unwrap())
        )
    };
    format!(
        "#!/bin/sh\ncase \"$1\" in\n--self-test) echo {version} >> {}; exit {test_status};;\n--control-sock) {start};;\n*) exit 2;;\nesac\n",
        shell_path(&base.join("self-tests"))
    )
}

// Re-executed by each shell fixture when the supervisor starts that binary.
#[test]
fn mock_process() {
    let Some(socket) = std::env::var_os(CONTROL_SOCKET) else {
        return;
    };
    let version = std::env::var("BRAID_UPDATE_TEST_VERSION").unwrap();
    let mut control = UnixStream::connect(socket).unwrap();
    let mut reader = BufReader::new(control.try_clone().unwrap());
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = udp.local_addr().unwrap();
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line).unwrap() == 0 {
            return;
        }
        let request: Request = decode_ndjson(&line).unwrap();
        let stop = matches!(request.method, RequestMethod::Stop(_));
        let result = match request.method {
            RequestMethod::Start(params) => json!({
                "driver":"vnt", "version":version, "sidecar_data_addr":addr,
                "self_underlay_ip":"127.0.0.1", "listen_port":params.listen_port,
                "capabilities":{"udp":true, "tcp_fallback":false, "userspace_no_tun":true}
            }),
            RequestMethod::Stop(_) => json!({"ok":true}),
            RequestMethod::Status(_) => json!({
                "online":true, "version":version, "sidecar_data_addr":addr,
                "self_underlay_ip":"127.0.0.1", "detail":"ready"
            }),
            RequestMethod::Peers(_) => json!({"peers":[]}),
        };
        control
            .write_all(&encode_ndjson(&Response::success(request.id, result)).unwrap())
            .unwrap();
        if stop {
            return;
        }
    }
}

async fn running(handle: &EngineHandle, version: &str) -> SidecarSnapshot {
    timeout(Duration::from_secs(10), async {
        loop {
            let live = handle
                .components()
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.driver == DriverKind::Vnt)
                .and_then(|c| c.sidecar);
            if let Some(snapshot) =
                live.filter(|s| s.start.as_ref().is_some_and(|s| s.version == version))
            {
                return snapshot;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("waiting for expected sidecar version")
}

#[tokio::test]
async fn pinned_sidecar_reload_and_rollback_preserve_a_running_driver() {
    // Keep the private Unix socket paths below Darwin's path length limit.
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let signer = Identity::from_seed([39; 32]);
    let live = base.join("bin/braid-vnt");
    fs::create_dir(live.parent().unwrap()).unwrap();
    let old = binary(base, "0.1.0", 0, false);
    let old_pin = hex::encode(Sha256::digest(old.as_bytes()));
    fs::write(&live, &old).unwrap();
    fs::set_permissions(&live, fs::Permissions::from_mode(0o755)).unwrap();
    let config_path = base.join("braid.yaml");
    fs::write(&config_path, format!(
        "node: workstation\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.0.42\n\
        drivers:\n  direct:\n    enabled: false\n  vnt:\n    enabled: true\n    sha256: '{old_pin}'\n\
        update:\n  trusted_signers: ['{}']\n", signer.public_key_string()
    )).unwrap();
    let config = BraidConfig::load(&config_path).unwrap();
    let store = ReleaseStore::new(config.update_store_dir(base));
    let mut options = EngineOptions::from_config(&config, base).unwrap();
    options.config_path = Some(config_path.clone());
    let (device, _port) = ChannelPacketDevice::new(config.overlay.mtu, 32);
    let engine = BraidEngine::start(
        config,
        Identity::from_seed([46; 32]),
        Arc::new(device),
        options,
    )
    .await
    .unwrap();
    let handle = engine.handle();
    let initial = running(&handle, "0.1.0").await;
    let release = |version: &str, test_status, crash| {
        let bytes = binary(base, version, test_status, crash);
        let source = base.join("release-input");
        fs::write(&source, &bytes).unwrap();
        let spec = ReleaseSpec {
            component: ComponentKind::Vnt,
            target: current_target().into(),
            semver: version.into(),
            rank: 2,
            proto_abi: 1,
            notes: None,
        };
        (store.pack(&signer, &spec, &source).unwrap(), bytes)
    };
    let pin = || {
        BraidConfig::load(&config_path)
            .unwrap()
            .drivers
            .vnt
            .process
            .sha256
            .unwrap()
    };

    let (good, bytes) = release("1.0.0", 0, false);
    handle.scan_updates().await.unwrap();
    let applied = handle
        .apply_update(ComponentKind::Vnt, Some(good.sha256.clone()), None, None)
        .await
        .unwrap();
    assert!(applied.hot_reloaded);
    assert!(!applied.restart_required);
    let working = running(&handle, "1.0.0").await;
    assert_ne!(working.pid, initial.pid);
    assert_eq!(pin(), good.sha256);
    assert_eq!(fs::read_to_string(&live).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(live.with_extension("prev")).unwrap(),
        old
    );
    assert_eq!(
        fs::metadata(&live).unwrap().permissions().mode() & 0o777,
        0o755
    );

    let (bad_test, _) = release("2.0.0", 19, false);
    handle.scan_updates().await.unwrap();
    assert!(handle
        .apply_update(ComponentKind::Vnt, Some(bad_test.sha256), None, None)
        .await
        .is_err());
    assert_eq!(running(&handle, "1.0.0").await.pid, working.pid);
    assert_eq!(pin(), good.sha256);
    assert_eq!(fs::read_to_string(&live).unwrap(), bytes);

    let (bad_start, _) = release("3.0.0", 0, true);
    handle.scan_updates().await.unwrap();
    assert!(handle
        .apply_update(ComponentKind::Vnt, Some(bad_start.sha256), None, None)
        .await
        .is_err());
    let restored = running(&handle, "1.0.0").await;
    assert_ne!(restored.pid, working.pid);
    assert_eq!(restored.sha256.as_deref(), Some(good.sha256.as_str()));
    assert_eq!(pin(), good.sha256);
    assert_eq!(fs::read_to_string(&live).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(base.join("self-tests")).unwrap(),
        "1.0.0\n2.0.0\n3.0.0\n"
    );
    assert!(!live.with_extension("new").exists());
    let ledger: serde_json::Value =
        serde_json::from_slice(&fs::read(base.join("state/components.json")).unwrap()).unwrap();
    assert_eq!(ledger["components"]["vnt"]["sha256"], good.sha256);
    engine.shutdown().await.unwrap();
}
