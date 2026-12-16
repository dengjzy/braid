use braid_core::config::{DriverKind, DriversConfig};
use braid_core::identity::Identity;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "node: laptop\noverlay: {cidr: 10.173.0.0/16, ip: 10.173.0.2}\n";
const SCRIPT: &str = "#!/bin/sh\ntouch was-run\n";
const PIN: &str = "d17907f52469663845e0a55a94c129d729f3bf5f4aefc116d3c04d685c522206";
const SECRET: &str = "sensitive-do-not-print";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("braid-doctor-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(root.join("config/bin")).unwrap();
        Self(root)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join("config").join(name)
    }

    fn binary(&self, driver: DriverKind) {
        let path = self.file("bin").join(driver.binary_name());
        fs::write(&path, SCRIPT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn run(&self, json: bool, code: i32) -> String {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_braid"));
        cmd.current_dir(&self.0)
            .args(["doctor", "--config", "config/braid.yaml"]);
        if json {
            cmd.arg("--json");
        }
        let result = cmd.output().unwrap();
        assert!(result.stderr.is_empty());
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert!(!stdout.contains(SECRET));
        assert_eq!(result.status.code(), Some(code), "{stdout}");
        assert!(!self.0.join("was-run").exists());
        assert!(!self.file("was-run").exists());
        assert!(!self.file("state").exists());
        assert!(!self.file("sock").exists());
        stdout
    }

    fn report(&self, code: i32) -> Value {
        let report: Value = serde_json::from_str(&self.run(true, code)).unwrap();
        assert_eq!(report["ok"], code == 0);
        assert_eq!(report["offline"], true);
        report
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap()
}

#[test]
fn checks_config_relative_paths_and_pin_without_executing_sidecars() {
    let f = Fixture::new();
    Identity::generate().write(f.file("custom.key")).unwrap();
    f.binary(DriverKind::Netbird);
    fs::write(f.file("setup.key"), SECRET).unwrap();
    let yaml = format!(
        "{BASE}private_key: custom.key
drivers:
  netbird:
    enabled: true
    setup_key_file: setup.key
    sha256: '{}'
  vnt: {{enabled: false, binary: missing, token_file: missing}}
",
        PIN.to_uppercase()
    );
    fs::write(f.file("braid.yaml"), &yaml).unwrap();
    if [DriverKind::Netbird]
        .into_iter()
        .any(|d| !DriversConfig::available(d))
    {
        assert_eq!(check(&f.report(1), "config")["status"], "error");
        return;
    }
    if cfg!(feature = "single-process") {
        let report = f.report(1);
        assert_eq!(check(&report, "netbird.sha256")["status"], "error");
        assert!(f.run(false, 1).contains("SHA-256"));
        let check = Command::new(env!("CARGO_BIN_EXE_braid"))
            .arg("check-config")
            .arg("--config")
            .arg(f.file("braid.yaml"))
            .output()
            .unwrap();
        assert!(!check.status.success());
        assert!(String::from_utf8_lossy(&check.stderr).contains("drivers.netbird.sha256"));
        assert_eq!(fs::read_to_string(f.file("braid.yaml")).unwrap(), yaml);
        return;
    }
    let report = f.report(0);
    assert_eq!(report["warnings"], 0);
    assert_eq!(report["checks"].as_array().unwrap().len(), 4);
    assert_eq!(check(&report, "netbird.binary")["status"], "ok");
    assert_eq!(check(&report, "netbird.credentials")["status"], "ok");
    assert!(f.run(false, 0).contains("SHA-256 verified"));
    assert_eq!(fs::read_to_string(f.file("braid.yaml")).unwrap(), yaml);
    assert_eq!(fs::read_to_string(f.file("setup.key")).unwrap(), SECRET);
    fs::write(
        f.file("bin").join(DriverKind::Netbird.binary_name()),
        "changed",
    )
    .unwrap();
    assert!(f.run(false, 1).contains("SHA-256 mismatch"));
}

#[test]
fn aggregates_errors_and_redacts_values_and_paths() {
    let f = Fixture::new();
    let yaml = format!(
        "{BASE}drivers:
  netbird: {{enabled: true, binary: '{SECRET}', setup_key_file: '{SECRET}'}}
  easytier: {{enabled: true, secret_file: empty.key}}
  vnt: {{enabled: true, driver_config: {{token: '{SECRET}'}}}}
  zerotier: {{enabled: true, network_id: '0000000000000000'}}
"
    );
    fs::write(f.file("empty.key"), "   \n").unwrap();
    fs::write(f.file("braid.yaml"), yaml).unwrap();
    if [
        DriverKind::Netbird,
        DriverKind::Easytier,
        DriverKind::Vnt,
        DriverKind::Zerotier,
    ]
    .into_iter()
    .any(|d| !DriversConfig::available(d))
    {
        assert_eq!(check(&f.report(1), "config")["status"], "error");
        return;
    }
    let report = f.report(1);
    if cfg!(feature = "single-process") {
        assert_eq!(report["errors"], 6);
        assert_eq!(check(&report, "netbird.runtime")["status"], "warning");
    } else {
        assert_eq!(report["errors"], 10);
        assert_eq!(check(&report, "netbird.binary")["status"], "error");
    }
    for name in [
        "identity",
        "netbird.credentials",
        "easytier.credentials",
        "easytier.settings",
        "vnt.settings",
        "zerotier.credentials",
    ] {
        assert_eq!(check(&report, name)["status"], "error");
        assert!(check(&report, name)["hint"].is_string());
    }
    assert_eq!(check(&report, "vnt.credentials")["status"], "ok");
    assert!(!f.file("identity.key").exists());
    assert!(f.run(false, 1).contains("setup_key_file"));
}

#[test]
fn invalid_config_and_identity_are_reported_without_echoing_input() {
    let f = Fixture::new();
    assert_eq!(check(&f.report(1), "config")["status"], "error");
    fs::write(f.file("braid.yaml"), format!("{BASE}{SECRET}: invalid")).unwrap();
    assert_eq!(f.report(1)["errors"], 1);
    fs::write(f.file("braid.yaml"), BASE).unwrap();
    fs::write(f.file("identity.key"), SECRET).unwrap();
    assert_eq!(check(&f.report(1), "identity")["status"], "error");
    fs::remove_file(f.file("identity.key")).unwrap();
    let id = Identity::generate();
    id.write(f.file("identity.key")).unwrap();
    let yaml = format!(
        "{BASE}peers:\n  nas: {{ip: 10.173.0.3, pubkey: '{}'}}\n",
        id.public_key_string()
    );
    fs::write(f.file("braid.yaml"), yaml).unwrap();
    assert!(f.run(false, 1).contains("peer uses this node's identity"));
}

#[test]
fn unpinned_tailscale_with_possible_prior_login_only_warns() {
    let f = Fixture::new();
    Identity::generate().write(f.file("identity.key")).unwrap();
    f.binary(DriverKind::Tailscale);
    let name = DriverKind::Tailscale.binary_name();
    fs::rename(f.file("bin").join(name), f.file(name)).unwrap();
    let yaml = format!("{BASE}drivers:\n  tailscale: {{enabled: true, binary: {name}}}\n");
    fs::write(f.file("braid.yaml"), yaml).unwrap();
    if [DriverKind::Tailscale]
        .into_iter()
        .any(|d| !DriversConfig::available(d))
    {
        assert_eq!(check(&f.report(1), "config")["status"], "error");
        return;
    }
    if cfg!(feature = "single-process") {
        let report = f.report(1);
        assert_eq!(check(&report, "tailscale.credentials")["status"], "error");
        assert_eq!(check(&report, "tailscale.runtime")["status"], "warning");
        return;
    }
    let report = f.report(0);
    assert_eq!(report["warnings"], 2);
    assert_eq!(check(&report, "tailscale.credentials")["status"], "warning");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(f.file(name), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(f.run(false, 1).contains("execute permissions"));
    }
}

#[test]
fn live_driver_settings_are_checked_after_merging_and_skipped_for_mocks() {
    let f = Fixture::new();
    Identity::generate().write(f.file("identity.key")).unwrap();
    for driver in [DriverKind::Easytier, DriverKind::Vnt, DriverKind::Zerotier] {
        f.binary(driver);
    }
    let yaml = format!(
        "{BASE}drivers:
  easytier:
    enabled: true
    network_name: '{SECRET}'
    driver_config: {{network_secret: '{SECRET}', ip: '10.174.0.1/24', listeners: []}}
  vnt:
    enabled: true
    ip: 10.175.0.1
    driver_config: {{token: '{SECRET}', device_id: '{SECRET}', server: '127.0.0.1:8000'}}
  zerotier:
    enabled: true
    listen_port: 0
    driver_config: {{mock_loopback: true}}
"
    );
    fs::write(f.file("braid.yaml"), &yaml).unwrap();
    if [DriverKind::Easytier, DriverKind::Vnt, DriverKind::Zerotier]
        .into_iter()
        .any(|d| !DriversConfig::available(d))
    {
        assert_eq!(check(&f.report(1), "config")["status"], "error");
        return;
    }
    let report = f.report(0);
    assert_eq!(check(&report, "easytier.settings")["status"], "ok");
    assert_eq!(check(&report, "vnt.settings")["status"], "ok");
    let invalid = yaml
        .replace(", listeners: []", ", listeners: invalid")
        .replace("127.0.0.1:8000", SECRET)
        .replace("mock_loopback: true", "network_id: '1234567890abcdef'");
    fs::write(f.file("braid.yaml"), invalid).unwrap();
    let report = f.report(1);
    for name in ["easytier.settings", "vnt.settings", "zerotier.settings"] {
        assert_eq!(check(&report, name)["status"], "error");
    }
}

#[cfg(feature = "embedded")]
#[test]
fn embedded_doctor_requires_no_channel_executables_and_validates_mock_settings() {
    let f = Fixture::new();
    Identity::generate().write(f.file("identity.key")).unwrap();
    let mut yaml = format!("{BASE}drivers:\n");
    let names = ["easytier", "vnt", "tailscale", "netbird", "zerotier"];
    for name in names {
        yaml.push_str(&format!("  {name}: {{enabled: true, driver_config: {{mock_loopback: true, mock_bind_addr: '127.0.0.1:0'}}}}\n"));
    }
    fs::write(f.file("braid.yaml"), &yaml).unwrap();
    let report = f.report(0);
    assert_eq!(report["embedded"], true);
    assert_eq!(report["warnings"], 5);
    for name in names {
        assert_eq!(check(&report, &format!("{name}.runtime"))["status"], "ok");
        assert_eq!(
            check(&report, &format!("{name}.credentials"))["status"],
            "warning"
        );
    }
    assert!(!f.run(false, 0).contains("sidecar"));
    fs::write(
        f.file("braid.yaml"),
        yaml.replace("127.0.0.1:0", "0.0.0.0:0"),
    )
    .unwrap();
    assert_eq!(f.report(1)["errors"], 5);
}
