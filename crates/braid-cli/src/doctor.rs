//! Read-only checks. Never execute a sidecar or print config values, paths or parser errors.
#[cfg(not(feature = "embedded"))]
use braid_core::config::SidecarOptions;
use braid_core::config::{BraidConfig, DriverKind, DriversConfig};
use braid_core::identity::Identity;
#[cfg(not(feature = "embedded"))]
use braid_core::update::{component_binary, ComponentKind, InstalledLedger};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;

enum Check {
    Pass(&'static str),
    Warn(&'static str, &'static str),
    Fail(&'static str, &'static str),
}
use Check::{Fail, Pass, Warn};

pub fn run(path: &Path, as_json: bool) -> bool {
    let mut checks = Vec::new();
    let (mut errors, mut warnings) = (0, 0);
    inspect(path, |name, result| {
        let (status, message, hint) = match result {
            Pass(msg) => ("ok", msg, None),
            Warn(msg, hint) => {
                warnings += 1;
                ("warning", msg, Some(hint))
            }
            Fail(msg, hint) => {
                errors += 1;
                ("error", msg, Some(hint))
            }
        };
        if as_json {
            checks.push(json!({"name": name, "status": status, "message": message, "hint": hint}));
        } else {
            println!("[{status}] {name}: {message}");
            if let Some(hint) = hint {
                println!("  {hint}");
            }
        }
    });
    if as_json {
        println!(
            "{}",
            json!({
                "ok": errors == 0,
                "offline": true,
                "embedded": cfg!(feature = "embedded"),
                "errors": errors,
                "warnings": warnings,
                "checks": checks,
            })
        );
    } else {
        println!(
            "Offline checks: {errors} error(s), {warnings} warning(s). No network tests performed."
        );
    }
    errors == 0
}

fn inspect(path: &Path, mut add: impl FnMut(&str, Check)) {
    // Match 'braid up' when the user passes a symlink to the configuration.
    let Ok(path) = path.canonicalize() else {
        add(
            "config",
            Fail(
                "Cannot locate the configuration.",
                "Check --config and file permissions.",
            ),
        );
        return;
    };
    let Ok(yaml) = read_text(&path) else {
        add(
            "config",
            Fail(
                "Cannot read the configuration.",
                "Use a readable UTF-8 YAML file.",
            ),
        );
        return;
    };
    let config = match BraidConfig::from_yaml(&yaml) {
        Ok(config) => config,
        Err(_error) => {
            #[cfg(feature = "embedded")]
            if let Some(pin) = _error.downcast_ref::<braid_core::config::IncompatiblePin>() {
                add(&format!("{}.sha256", pin.0), Fail(
                    "A separate executable SHA-256 pin is incompatible with a built-in channel.",
                    "Verify the whole Braid release before removing this driver pin.",
                ));
                return;
            }
            // serde_yaml errors may quote raw user input, including secrets.
            add("config", Fail("Invalid YAML or Braid settings.", "Review syntax, node name, overlay, peer addresses and keys with braid check-config."));
            return;
        }
    };
    let base = path
        .parent()
        .expect("canonical configuration file has a parent");
    add("config", Pass("Configuration is valid."));
    add("identity", identity(&config, base));
    #[cfg(feature = "embedded")]
    {
        add(
            "runtime",
            Pass("One Braid process hosts all enabled channels."),
        );
        if !config.lazy.sidecar_env(DriverKind::Tailscale).is_empty() {
            add(
                "lazy.go_memory",
                Warn(
                    "Per-channel Go memory settings are inactive in the shared Go runtime.",
                    "Set process-wide GOGC or GOMEMLIMIT at launch if needed.",
                ),
            );
        }
    }
    if !config.drivers.direct.enabled && config.drivers.sidecars().next().is_none() {
        add(
            "drivers",
            Warn(
                "All drivers are disabled.",
                "Enable at least one channel for peer traffic.",
            ),
        );
    }
    for (driver, options) in config.drivers.sidecars() {
        #[cfg(feature = "embedded")]
        {
            let check = if options.binary.is_some() {
                Warn(
                    "The channel is built into Braid. Its legacy binary path is ignored.",
                    "Remove the unused binary field when convenient.",
                )
            } else {
                Pass("Channel code is included in Braid.")
            };
            add(&format!("{driver}.runtime"), check);
            if driver == DriverKind::Zerotier
                && options.driver_config.get("mock_loopback") != Some(&Value::Bool(true))
            {
                add("zerotier.libzt", libzt());
            }
        }
        #[cfg(not(feature = "embedded"))]
        add(
            &format!("{driver}.binary"),
            binary(&config, base, driver, options),
        );
        let settings = config.drivers.public_options(driver);
        if let Some(check) = live_settings(driver, options.listen_port, &settings) {
            add(&format!("{driver}.settings"), check);
        }
        add(
            &format!("{driver}.credentials"),
            credentials(&config.drivers, base, driver, &settings),
        );
    }
}

fn read_text(path: &Path) -> std::io::Result<String> {
    if !fs::metadata(path)?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    fs::read_to_string(path)
}

fn identity(config: &BraidConfig, base: &Path) -> Check {
    let path = config.private_key_path(base);
    if !path.is_file() {
        return Fail("Missing or inaccessible private key.", "Check private_key relative to the configuration file. Restore the original key for an existing node.");
    }
    let Ok(identity) = Identity::load(path) else {
        return Fail(
            "Unreadable or invalid private key.",
            "Check permissions and the Ed25519 key format.",
        );
    };
    if config
        .peers
        .values()
        .any(|peer| peer.pubkey == identity.public_key())
    {
        return Fail(
            "A peer uses this node's identity.",
            "Use distinct identities for the local node and every peer.",
        );
    }
    Pass("Local identity loaded and distinct from peers.")
}

#[cfg(feature = "embedded")]
fn libzt() -> Check {
    let filename = if cfg!(windows) {
        "libzt.dll"
    } else if cfg!(target_os = "macos") {
        "libzt.dylib"
    } else {
        "libzt.so"
    };
    let available = std::env::current_exe()
        .ok()
        .and_then(|exe| fs::metadata(exe.with_file_name(filename)).ok())
        .is_some_and(|m| m.is_file() && m.len() != 0);
    if available {
        Warn("Found libzt. Offline checks cannot verify its ABI or shutdown support.",
            "Use the matching Braid build of libzt with joined shutdown. The loader checks it at startup.")
    } else {
        Fail("ZeroTier requires the libzt shared library.",
            "Place the matching Braid build of libzt with joined shutdown beside the Braid executable.")
    }
}

#[cfg(not(feature = "embedded"))]
fn binary(
    config: &BraidConfig,
    base: &Path,
    driver: DriverKind,
    options: &SidecarOptions,
) -> Check {
    let kind: ComponentKind = driver
        .as_str()
        .parse()
        .expect("all sidecars are components");
    let Ok(path) = component_binary(config, base, kind) else {
        return Fail(
            "Cannot resolve the sidecar.",
            "Check the driver's binary setting.",
        );
    };
    let Ok(meta) = fs::metadata(&path) else {
        return Fail(
            "Sidecar missing or inaccessible.",
            "Check binary or install the sidecar in bin/ beside the configuration.",
        );
    };
    if !meta.is_file() || meta.len() == 0 {
        return Fail("Invalid sidecar file.", "Provide a non-empty regular file.");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Fail(
                "Sidecar has no execute permissions.",
                "Check the executable mode of the installed sidecar.",
            );
        }
    }
    let Some(expected) = &options.sha256 else {
        return Warn(
            "Sidecar found without a SHA-256 pin.",
            "Set sha256 from a trusted release to verify this file.",
        );
    };
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Fail(
            "Invalid SHA-256 pin.",
            "Set sha256 to 64 hexadecimal characters.",
        );
    }
    // Reuse the release inventory's streaming hash without loading or saving state.
    let mut inventory = InstalledLedger::default();
    if inventory.reconcile(kind, &path, None, &[]).is_err() {
        return Fail(
            "Cannot hash the sidecar.",
            "Check read permissions and retry after pending file changes finish.",
        );
    }
    if !inventory
        .components
        .get(&kind)
        .is_some_and(|record| record.sha256.eq_ignore_ascii_case(expected))
    {
        return Fail(
            "Sidecar SHA-256 mismatch.",
            "Verify the installed binary against the trusted release.",
        );
    }
    Pass("Sidecar found and SHA-256 verified.")
}

// Mirror the embedded Rust engines' mandatory fields after the core has merged
// top-level settings into driver_config. Mock sockets bypass these engines.
fn live_settings(driver: DriverKind, port: u16, options: &Map<String, Value>) -> Option<Check> {
    #[cfg(feature = "embedded")]
    {
        if options
            .get("mock_loopback")
            .is_some_and(|v| !v.is_boolean())
        {
            return Some(Fail("Invalid mock_loopback value.", "Use a boolean."));
        }
        if let Some(bind) = options.get("mock_bind_addr") {
            if options.get("mock_loopback") != Some(&Value::Bool(true))
                || !bind
                    .as_str()
                    .and_then(|a| a.parse::<std::net::SocketAddr>().ok())
                    .is_some_and(|a| a.ip().is_loopback())
            {
                return Some(Fail("Invalid mock_bind_addr.", "Use a numeric loopback socket address and explicitly set mock_loopback to true."));
            }
        }
    }
    if !matches!(
        driver,
        DriverKind::Easytier | DriverKind::Vnt | DriverKind::Zerotier
    ) || options.get("mock_loopback").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    if port == 0 {
        return Some(Fail("Invalid listen port.", "Set a nonzero listen_port."));
    }
    let text = |key: &str| options.get(key).and_then(Value::as_str).unwrap_or_default();
    match driver {
        DriverKind::Easytier => {
            // The library accepts an omitted listener list on a dial-only node.
            let listeners = options.get("listeners").and_then(Value::as_array);
            if text("network_name").is_empty()
                || text("ip").is_empty()
                || !(listeners.is_some_and(|list| list.iter().all(Value::is_string))
                    || (cfg!(feature = "embedded") && !options.contains_key("listeners")))
            {
                return Some(Fail(
                    "Incomplete EasyTier settings.",
                    "Set network_name, ip and a driver_config.listeners array of URLs.",
                ));
            }
        }
        DriverKind::Vnt
            if text("device_id").is_empty()
                || text("server").parse::<std::net::SocketAddr>().is_err()
                || text("ip").parse::<std::net::Ipv4Addr>().is_err() =>
        {
            return Some(Fail(
                "Incomplete or invalid VNT settings.",
                "Set IPv4 ip, driver_config.device_id and driver_config.server (IP:port).",
            ));
        }
        _ => {}
    }
    Some(Pass("Required driver settings present."))
}

fn credentials(
    drivers: &DriversConfig,
    base: &Path,
    driver: DriverKind,
    options: &Map<String, Value>,
) -> Check {
    let mock = options.get("mock_loopback").and_then(Value::as_bool) == Some(true);
    let (key, hint) = match driver {
        DriverKind::Tailscale => (
            "auth_key",
            "Check auth_key_file or the saved Tailscale identity.",
        ),
        DriverKind::Netbird => (
            "setup_key",
            "Provide a non-empty setup_key_file for NetBird.",
        ),
        DriverKind::Easytier => (
            "network_secret",
            "Provide a non-empty secret_file for EasyTier.",
        ),
        DriverKind::Vnt => ("token", "Provide a non-empty token_file for VNT."),
        DriverKind::Zerotier if !mock => {
            let id = options
                .get("network_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return if id.len() == 16
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && id != "0000000000000000"
            {
                Pass("Network ID has the expected format.")
            } else {
                Fail(
                    "Invalid or missing network ID.",
                    "Set network_id to 16 hexadecimal digits with a nonzero value.",
                )
            };
        }
        _ => return mock_notice(),
    };
    // Core resolves top-level *_file options even in mock mode.
    let configured = drivers.credential_file(driver);
    let go_file = matches!(driver, DriverKind::Tailscale | DriverKind::Netbird)
        .then(|| options.get(&format!("{key}_file")).and_then(Value::as_str))
        .flatten()
        .filter(|s| !s.is_empty());
    let inline = options.get(key).and_then(Value::as_str).unwrap_or_default();
    if let Some(file) = configured {
        if let Err(error) = check_file(&base.join(file), hint) {
            return error;
        }
    }
    if mock {
        return mock_notice();
    }
    if let Some(file) = go_file {
        if configured.is_some() || !inline.is_empty() {
            return Fail(
                "Both key and driver_config key file are set.",
                "Choose just one credential source.",
            );
        }
        // Go sees a nested driver_config path verbatim, relative to the service's cwd.
        if Path::new(file).is_relative() {
            return Warn(
                "Relative driver_config key path depends on the service working directory.",
                "Move the file setting to the top-level driver options.",
            );
        }
        if let Err(error) = check_file(Path::new(file), hint) {
            return error;
        }
    } else if configured.is_none() && inline.trim().is_empty() {
        #[cfg(feature = "embedded")]
        if driver == DriverKind::Tailscale
            && !fs::metadata(base.join("state/tailscale/tailscaled.state"))
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            return Fail("No Tailscale auth key or saved identity.", hint);
        }
        return if driver == DriverKind::Tailscale && !options.contains_key(key) {
            Warn(
                "No auth key configured. Tailscale may reuse saved state.",
                hint,
            )
        } else {
            Fail("Missing or empty credential.", hint)
        };
    }
    Pass("Credential present. Validity requires an online check.")
}

fn check_file(path: &Path, hint: &'static str) -> Result<(), Check> {
    match read_text(path) {
        Err(_) => Err(Fail("Credential file missing or unreadable.", hint)),
        Ok(value) if value.trim().is_empty() => Err(Fail("Empty credential file.", hint)),
        Ok(_) => Ok(()),
    }
}

fn mock_notice() -> Check {
    Warn(
        "Loopback mock configured.",
        "Disable mock_loopback to use the real network.",
    )
}
