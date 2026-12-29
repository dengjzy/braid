//! End-to-end tests for the loopback web panel against a real engine.

use braid_core::config::{BraidConfig, DriverKind};
use braid_core::engine::{BraidEngine, EngineOptions};
use braid_core::identity::Identity;
use braid_core::ticket::{Ticket, TICKET_VERSION};
use braid_core::tun::{ChannelPacketDevice, ChannelPacketPort};
use braid_core::webui::WebUi;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[path = "common/http.rs"]
mod http;
use http::Response;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Panel {
    ui: WebUi,
    _engine: BraidEngine,
    base: tempfile::TempDir,
    config_path: PathBuf,
    /// Keeps the engine's packet device open for the life of the test.
    _port: ChannelPacketPort,
}

impl Panel {
    fn config_path(&self) -> &Path {
        &self.config_path
    }

    fn base(&self) -> &Path {
        self.base.path()
    }

    fn config(&self) -> BraidConfig {
        BraidConfig::load(&self.config_path).unwrap()
    }
}

async fn start_panel() -> Panel {
    start_panel_with_lazy(false).await
}

async fn start_panel_with_lazy(lazy_enabled: bool) -> Panel {
    start_panel_with_settings(lazy_enabled, true).await
}

async fn start_panel_with_settings(lazy_enabled: bool, sync_metadata: bool) -> Panel {
    start_panel_configured(lazy_enabled, sync_metadata, false).await
}

async fn start_panel_configured(lazy_enabled: bool, sync_metadata: bool, metrics: bool) -> Panel {
    // The panel treats a service manager's environment as "supervised"; keep tests unmanaged.
    std::env::remove_var("INVOCATION_ID");
    std::env::remove_var("XPC_SERVICE_NAME");

    let base = tempfile::tempdir().unwrap();
    let identity = Identity::generate();
    identity.write(base.path().join("identity.key")).unwrap();
    let peer = Identity::from_seed([7; 32]);
    let config_path = base.path().join("braid.yaml");
    let lazy = if lazy_enabled {
        "lazy: {mode: asymmetric, idle_peer_k: 0, probe_strategy: off, go_mem_diet: true}\n"
    } else {
        ""
    };
    let underlay = if lazy_enabled {
        "    underlay:\n      tailscale: [\"127.0.0.1:7733\"]\n"
    } else {
        ""
    };
    std::fs::write(
        &config_path,
        format!(
            r#"node: laptop
mesh: {{sync_metadata: {sync_metadata}}}
logging: {{metrics: {metrics}}}
overlay:
  cidr: 10.173.0.0/16
  ip: 10.173.0.20
drivers:
  direct:
    enabled: true
    listen: "127.0.0.1:0"
  tailscale:
    enabled: {lazy_enabled}
    listen_port: 7733
  zerotier:
    enabled: false
{lazy}peers:
  nas:
    ip: 10.173.0.10
    pubkey: "{}"
    static_direct: ["127.0.0.1:9"]
{underlay}"#,
            peer.public_key_string()
        ),
    )
    .unwrap();

    let config = BraidConfig::load(&config_path).unwrap();
    let (device, port) = ChannelPacketDevice::new(config.overlay.mtu, 16);
    let mut options = EngineOptions::from_config(&config, base.path()).unwrap();
    options.base_dir = Some(base.path().to_owned());
    options.config_path = Some(config_path.clone());
    let engine = BraidEngine::start(config.clone(), identity, Arc::new(device), options)
        .await
        .unwrap();
    let ui = WebUi::start(
        "127.0.0.1:0".parse().unwrap(),
        engine.handle(),
        &config,
        base.path(),
        &config_path,
    )
    .await
    .unwrap();
    Panel {
        ui,
        _engine: engine,
        base,
        config_path,
        _port: port,
    }
}

async fn request(panel: &Panel, method: &str, path: &str, body: Option<&Value>) -> Response {
    http::request(panel.ui.addr(), method, path, body).await
}

async fn get(panel: &Panel, path: &str) -> Response {
    request(panel, "GET", path, None).await
}

async fn post(panel: &Panel, path: &str, body: Value) -> Response {
    request(panel, "POST", path, Some(&body)).await
}

async fn put(panel: &Panel, path: &str, body: Value) -> Response {
    request(panel, "PUT", path, Some(&body)).await
}

struct RawResponse {
    status: u16,
    body: String,
}

impl RawResponse {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|error| panic!("response is not JSON ({error}): {}", self.body))
    }
}

async fn raw_request(
    panel: &Panel,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> RawResponse {
    let mut stream = tokio::net::TcpStream::connect(panel.ui.addr())
        .await
        .unwrap();
    let payload = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    ));
    stream.write_all(head.as_bytes()).await.unwrap();
    if body.is_some() {
        stream.write_all(payload.as_bytes()).await.unwrap();
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .expect("complete HTTP response");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status line");
    RawResponse {
        status,
        body: body.to_string(),
    }
}

#[tokio::test]
async fn serves_the_embedded_page_and_refuses_unknown_routes() {
    let panel = start_panel().await;

    let page = get(&panel, "/").await;
    assert_eq!(page.status, 200);
    assert!(page
        .header("content-type")
        .is_some_and(|value| value.starts_with("text/html")));
    assert!(!page.body.is_empty());
    assert_eq!(page.header("cache-control"), Some("no-store"));
    assert_eq!(get(&panel, "/index.html").await.status, 200);

    let missing = get(&panel, "/nonexistent").await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"], "not found");

    let wrong_method = post(&panel, "/api/status", json!({})).await;
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("allow"), Some("GET"));

    let unknown_api = post(&panel, "/api/nope", json!({})).await;
    assert_eq!(unknown_api.status, 404);
    assert!(unknown_api.json()["error"].is_string());
}

#[tokio::test]
async fn config_reports_every_driver_and_live_state() {
    let panel = start_panel().await;
    let response = get(&panel, "/api/config").await;
    assert_eq!(response.status, 200);
    let config = response.json();

    assert_eq!(config["node"], "laptop");
    assert!(config["public_key"]
        .as_str()
        .is_some_and(|key| key.starts_with("ed25519:")));
    assert!(config["direct_endpoints"].is_array());
    assert_eq!(config["managed"], false);
    assert_eq!(config["restart_required"], false);
    assert_eq!(config["overlay"]["cidr"], "10.173.0.0/16");
    assert_eq!(config["overlay"]["ip"], "10.173.0.20");
    assert_eq!(config["overlay"]["split_dns"], false);
    assert_eq!(
        config["paths"]["config"],
        panel.config_path().display().to_string()
    );

    let drivers = config["drivers"].as_array().unwrap();
    let names: Vec<&str> = drivers
        .iter()
        .map(|driver| driver["driver"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "direct",
            "tailscale",
            "netbird",
            "easytier",
            "vnt",
            "zerotier"
        ]
    );
    let tailscale = drivers
        .iter()
        .find(|driver| driver["driver"] == "tailscale")
        .unwrap();
    assert_eq!(tailscale["enabled"], false);
    assert_eq!(tailscale["listen_port"], 7733);
    assert!(tailscale["listen"].is_null());
    assert!(tailscale["credentials"][0]["present"] == false);
    assert_eq!(tailscale["credentials"][0]["name"], "auth_key");

    let direct = &drivers[0];
    assert_eq!(direct["enabled"], true);
    assert_eq!(direct["binary"], "built in");

    assert_eq!(config["peers"][0]["name"], "nas");
    assert_eq!(config["peers"][0]["ip"], "10.173.0.10");
    assert_eq!(config["peers"][0]["static_direct"][0], "127.0.0.1:9");
    assert_eq!(config["routing"]["hysteresis"], 0.15);
}

#[tokio::test]
async fn provider_guides_only_offer_the_expected_official_destinations() {
    let panel = start_panel().await;
    let config = get(&panel, "/api/config").await.json();
    let drivers = config["drivers"].as_array().unwrap();
    let links = |name: &str| {
        &drivers.iter().find(|d| d["driver"] == name).unwrap()["provider_links"]
    };
    for name in ["direct", "vnt", "easytier"] {
        assert!(links(name).is_null());
    }
    for (driver, console, docs) in [
        ("netbird", "https://app.netbird.io/settings?tab=setup-keys",
         "https://docs.netbird.io/manage/peers/register-machines-using-setup-keys"),
        ("tailscale", "https://console.tailscale.com/admin/settings/keys",
         "https://tailscale.com/docs/features/access-control/auth-keys"),
        ("zerotier", "https://central.zerotier.com/", "https://docs.zerotier.com/start/"),
    ] {
        assert_eq!(*links(driver), json!({"console": console, "docs": docs}));
    }
}

#[tokio::test]
async fn provider_setup_key_stays_private_and_invalid_network_ids_leave_config_intact() {
    let panel = start_panel().await;
    let key = "synthetic-enrollment-value";
    let result = post(
        &panel,
        "/api/credential",
        json!({"driver": "netbird", "value": key, "activate": true}),
    )
    .await;
    assert_eq!(result.status, 200);
    assert!(!result.body.contains(key));
    let path = panel.base().join("secrets/netbird.key");
    assert!(std::fs::read_to_string(&path).unwrap().trim() == key);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    let before = std::fs::read_to_string(panel.config_path()).unwrap();
    assert!(!before.contains(key));
    let config = get(&panel, "/api/config").await.json();
    assert!(!config.to_string().contains(key));
    let netbird = config["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["driver"] == "netbird")
        .unwrap();
    assert_eq!(netbird["enabled"], true);
    assert_eq!(netbird["credentials"][0]["present"], true);
    assert_eq!(netbird["credentials"][0]["name"], "setup_key");
    for id in ["123456789a", "0000000000000000", "123456789abcdefg"] {
        let rejected = post(
            &panel,
            "/api/driver",
            json!({"driver": "zerotier", "network_id": id, "enabled": true}),
        )
        .await;
        assert_eq!(rejected.status, 400);
        assert!(std::fs::read_to_string(panel.config_path()).unwrap() == before);
    }
}

#[tokio::test]
async fn zerotier_needs_a_nonzero_inner_port_even_when_other_channels_use_the_same_port() {
    let panel = start_panel().await;
    let before = std::fs::read(panel.config_path()).unwrap();
    let edit = |port| {
        json!({
            "driver": "zerotier", "enabled": true, "network_id": "0011223344556677", "listen_port": port
        })
    };
    let response = post(&panel, "/api/driver", edit(0)).await;
    assert_eq!(response.status, 400);
    assert!(std::fs::read(panel.config_path()).unwrap() == before);

    // An old zero-port profile must stay editable while disabled. Enabling
    // it without sending a new port must still validate the merged profile.
    let mut disabled = edit(0);
    disabled["enabled"] = json!(false);
    assert_eq!(post(&panel, "/api/driver", disabled).await.status, 200);
    let enable = json!({"driver": "zerotier", "enabled": true});
    assert_eq!(post(&panel, "/api/driver", enable).await.status, 400);
    assert!(!panel.config().drivers.zerotier.process.enabled);

    let shared = panel.config().drivers.tailscale.process.listen_port;
    assert_ne!(shared, 0);
    assert_eq!(post(&panel, "/api/driver", edit(shared)).await.status, 200);
    assert_eq!(panel.config().drivers.zerotier.process.listen_port, shared);
}

#[tokio::test]
async fn direct_stun_defaults_and_custom_server_survive_toggle() {
    let panel = start_panel().await;
    let view = get(&panel, "/api/config").await.json();
    assert_eq!(view["drivers"][0]["options"]["stun_servers"], json!(["stun.cloudflare.com:3478"]));
    let edit = json!({"driver":"direct","stun_enabled":false,"stun_servers":["stun.example.org:4567"]});
    assert_eq!(post(&panel, "/api/driver", edit).await.status, 200);
    assert!(!panel.config().drivers.direct.uses_stun());
    for invalid in ["https://bad:1", "bad..host:3478", "example.org:0", "example.org:99999"] {
        let edit = json!({"driver":"direct","stun_servers":[invalid]});
        assert_eq!(post(&panel, "/api/driver", edit).await.status, 400);
    }
    let on = json!({"driver":"direct","stun_enabled":true});
    assert_eq!(post(&panel, "/api/driver", on).await.status, 200);
    assert!(panel.config().drivers.direct.uses_stun());
    assert_eq!(panel.config().drivers.direct.stun_hosts(), ["stun.example.org:4567"]);
}

#[tokio::test]
async fn power_saving_defaults_off_and_restores_custom_policy() {
    let panel = start_panel().await;
    let view = get(&panel, "/api/config").await.json();
    assert_eq!(view["lazy"]["mode"], "off");
    assert_eq!(view["drivers"][0]["options"]["stun_enabled"], true);
    for (enabled, expected) in [(true, "symmetric"), (false, "off"), (true, "symmetric")] {
        let response = post(&panel, "/api/overlay", json!({"power_saving":enabled})).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.json()["restart_required"], true);
        let view = get(&panel, "/api/config").await.json();
        assert_eq!(view["lazy"]["mode"], expected);
        assert_eq!(view["lazy"]["top_k"], 1);
        assert!(panel.config().drivers.direct.stun_servers.is_empty());
    }

    let panel = start_panel_with_lazy(true).await;
    let original = panel.config().lazy;
    for enabled in [false, true] {
        let response = post(&panel, "/api/overlay", json!({"power_saving":enabled})).await;
        assert_eq!(response.status, 200);
        assert_eq!(panel.config().lazy.mode != braid_core::config::LazyMode::Off, enabled);
    }
    assert_eq!(panel.config().lazy, original);
}

#[tokio::test]
async fn overlay_edit_persists_split_dns_and_flags_a_restart() {
    let panel = start_panel().await;

    let response = post(
        &panel,
        "/api/overlay",
        json!({ "split_dns": true, "mtu": 1300 }),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["ok"], true);
    assert_eq!(response.json()["restart_required"], true);

    let config = panel.config();
    assert!(config.overlay.split_dns);
    assert_eq!(config.overlay.mtu, 1300);

    let view = get(&panel, "/api/config").await.json();
    assert_eq!(view["overlay"]["split_dns"], true);
    assert_eq!(view["overlay"]["mtu"], 1300);
    assert_eq!(view["restart_required"], true);

    let rejected = post(&panel, "/api/overlay", json!({ "ip": "10.174.0.20" })).await;
    assert_eq!(rejected.status, 400);
    assert!(rejected.json()["error"].is_string());
    assert_eq!(
        panel.config().overlay.ip,
        "10.173.0.20".parse::<std::net::Ipv4Addr>().unwrap()
    );

    let malformed = request(&panel, "POST", "/api/overlay", Some(&json!("nope"))).await;
    assert_eq!(malformed.status, 400);
}

#[tokio::test]
async fn driver_edit_toggles_channels_and_persists_their_options() {
    let panel = start_panel().await;

    let response = post(
        &panel,
        "/api/driver",
        json!({ "driver": "tailscale", "enabled": true, "listen_port": 9123 }),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["restart_required"], true);

    let response = post(
        &panel,
        "/api/driver",
        json!({ "driver": "zerotier", "enabled": true, "network_id": "8056c2e21c000001" }),
    )
    .await;
    assert_eq!(response.status, 200);

    let response = post(
        &panel,
        "/api/driver",
        json!({
            "driver": "easytier",
            "enabled": true,
            "network_name": "braid-et",
            "ip": "10.144.0.1",
            "peers": ["tcp://public.easytier.top:11010"],
        }),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);

    let response = post(
        &panel,
        "/api/driver",
        json!({ "driver": "vnt", "enabled": true, "ip": "10.10.0.2" }),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);

    let response = post(
        &panel,
        "/api/driver",
        json!({ "driver": "direct", "listen": "127.0.0.1:17733" }),
    )
    .await;
    assert_eq!(response.status, 200);

    let config = panel.config();
    assert!(config.drivers.tailscale.process.enabled);
    assert_eq!(config.drivers.tailscale.process.listen_port, 9123);
    assert!(config.drivers.zerotier.process.enabled);
    assert_eq!(
        config.drivers.zerotier.network_id.as_deref(),
        Some("8056c2e21c000001")
    );
    assert_eq!(
        config.drivers.easytier.network_name.as_deref(),
        Some("braid-et")
    );
    assert_eq!(
        config.drivers.easytier.ip,
        Some("10.144.0.1".parse().unwrap())
    );
    assert_eq!(
        config.drivers.easytier.peers,
        ["tcp://public.easytier.top:11010"]
    );
    assert_eq!(config.drivers.vnt.ip, Some("10.10.0.2".parse().unwrap()));
    assert_eq!(config.drivers.direct.listen.port(), 17733);

    let view = get(&panel, "/api/config").await.json();
    assert_eq!(view["restart_required"], true);
    let zerotier = view["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|driver| driver["driver"] == "zerotier")
        .unwrap();
    assert_eq!(zerotier["enabled"], true);
    assert_eq!(zerotier["options"]["network_id"], "8056c2e21c000001");
    let easytier = view["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|driver| driver["driver"] == "easytier")
        .unwrap();
    assert_eq!(easytier["options"]["network_name"], "braid-et");
    assert_eq!(easytier["options"]["ip"], "10.144.0.1");
    assert_eq!(
        easytier["options"]["peers"][0],
        "tcp://public.easytier.top:11010"
    );
}

#[tokio::test]
async fn credential_writes_the_secret_and_links_it_from_braid_yaml() {
    let panel = start_panel().await;

    let response = post(
        &panel,
        "/api/credential",
        json!({ "driver": "tailscale", "value": "tskey-secret", "activate": true }),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["restart_required"], true);

    let path = panel.base().join("secrets/tailscale.key");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().trim(),
        "tskey-secret"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "secret file must not be world readable");
    }

    let config = panel.config();
    assert_eq!(
        config.drivers.tailscale.auth_key_file,
        Some(PathBuf::from("secrets/tailscale.key")),
        "braid.yaml must record the file the engine reads"
    );
    let options = config
        .drivers
        .driver_options(DriverKind::Tailscale, panel.base())
        .unwrap();
    assert_eq!(options["auth_key"], "tskey-secret");

    let view = get(&panel, "/api/config").await.json();
    let tailscale = view["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|driver| driver["driver"] == "tailscale")
        .unwrap();
    assert_eq!(tailscale["enabled"], true);
    assert_eq!(tailscale["credentials"][0]["present"], true);
    assert!(!view.to_string().contains("tskey-secret"));
    let rotation = post(
        &panel,
        "/api/credential",
        json!({"driver":"tailscale","value":"second-key","activate":true}),
    )
    .await;
    assert_eq!(rotation.status, 200);
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "second-key");
    assert!(panel.config().drivers.tailscale.process.enabled);
    assert_eq!(
        tailscale["credentials"][0]["source"],
        "secrets/tailscale.key"
    );

    // A request body well past the old 8 KiB cap must still be accepted.
    let long_key = "k".repeat(9_000);
    let large = post(
        &panel,
        "/api/credential",
        json!({ "driver": "netbird", "value": long_key }),
    )
    .await;
    assert_eq!(large.status, 200, "{}", large.body);
    assert_eq!(
        std::fs::read_to_string(panel.base().join("secrets/netbird.key"))
            .unwrap()
            .trim()
            .len(),
        9_000
    );

    let empty = post(
        &panel,
        "/api/credential",
        json!({ "driver": "netbird", "value": "   " }),
    )
    .await;
    assert_eq!(empty.status, 400);

    let unsupported = post(
        &panel,
        "/api/credential",
        json!({ "driver": "zerotier", "value": "nope" }),
    )
    .await;
    assert_eq!(unsupported.status, 400);
}

#[tokio::test]
async fn routing_edit_updates_the_policy_and_rejects_a_bad_hysteresis() {
    let panel = start_panel().await;

    let response = post(
        &panel,
        "/api/routing",
        json!({
            "hysteresis": 0.25,
            "dup_small_bytes": 1024,
            "dup_rate_limit_bytes_per_second": 65536,
            "dup_max_rtt_diff_ms": 80,
            "prefer": [{ "peer": "nas", "drivers": ["direct", "tailscale"] }],
        }),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["restart_required"], true);

    let config = panel.config();
    assert_eq!(config.routing.hysteresis, 0.25);
    assert_eq!(config.routing.dup_small_bytes, 1024);
    assert_eq!(config.routing.dup_rate_limit_bytes_per_sec, 65_536);
    assert_eq!(config.routing.dup_max_rtt_diff_ms, 80);
    assert_eq!(
        config.routing.prefer["nas"],
        [DriverKind::Direct, DriverKind::Tailscale]
    );

    let view = get(&panel, "/api/config").await.json();
    assert_eq!(view["routing"]["hysteresis"], 0.25);
    assert_eq!(view["routing"]["dup_small_bytes"], 1024);
    assert_eq!(view["routing"]["dup_rate_limit_bytes_per_second"], 65_536);
    assert_eq!(view["routing"]["dup_max_rtt_diff_ms"], 80);
    assert_eq!(view["routing"]["prefer"][0]["peer"], "nas");
    assert_eq!(view["routing"]["prefer"][0]["drivers"][0], "direct");

    let rejected = post(&panel, "/api/routing", json!({ "hysteresis": 2.0 })).await;
    assert_eq!(rejected.status, 400);
    assert_eq!(panel.config().routing.hysteresis, 0.25);
}

fn ticket(node: &str, ip: &str, identity: &Identity, direct: &[&str]) -> String {
    Ticket {
        version: TICKET_VERSION,
        node: node.into(),
        overlay_ip: ip.parse().unwrap(),
        public_key: identity.public_key_string(),
        direct: direct.iter().map(|addr| addr.parse().unwrap()).collect(),
    }
    .encode()
}

#[tokio::test]
async fn local_only_metadata_is_saved_without_claiming_sync() {
    let panel = start_panel_with_settings(false, false).await;
    let saved = put(
        &panel,
        "/api/nodes/nas/meta",
        json!({ "note": "local only", "tags": ["private"] }),
    )
    .await;
    assert_eq!(saved.status, 200);
    assert_eq!(saved.json()["synced"], false);
    let moved = ticket("nas", "10.173.0.19", &Identity::from_seed([7; 32]), &[]);
    let rejected = post(&panel, "/api/join", json!({ "ticket": moved })).await;
    assert_eq!(rejected.status, 409);
    let config = panel.config();
    assert_eq!(config.peers["nas"].ip.to_string(), "10.173.0.10");
    assert_eq!(config.peers["nas"].note.as_deref(), Some("local only"));
    let status = get(&panel, "/api/status").await.json();
    assert_eq!(status["peers"]["nas"]["ip"], "10.173.0.10");
    assert_eq!(status["peers"]["nas"]["note"], "local only");
}

#[tokio::test]
async fn renamed_self_ticket_conflicts_in_preview_and_join_without_writing() {
    let panel = start_panel().await;
    let before = std::fs::read(panel.config_path()).unwrap();
    let local = Identity::load(panel.base().join("identity.key")).unwrap();
    let incoming = ticket("old-laptop", "10.173.0.40", &local, &[]);
    let body = json!({"ticket": incoming});
    let preview = post(&panel, "/api/ticket/preview", body.clone()).await;
    assert_eq!(preview.status, 200);
    assert!(preview.json()["conflict"].is_string());
    assert_eq!(post(&panel, "/api/join", body).await.status, 409);
    assert_eq!(std::fs::read(panel.config_path()).unwrap(), before);
}

#[tokio::test]
async fn invite_preview_join_update_and_remove_round_trip() {
    let panel = start_panel().await;

    let invite = get(&panel, "/api/invite").await;
    assert_eq!(invite.status, 200);
    let invite = invite.json();
    let local_ticket = invite["ticket"].as_str().unwrap().to_string();
    assert_eq!(invite["node"], "laptop");
    assert_eq!(invite["overlay_ip"], "10.173.0.20");
    assert!(invite["public_key"]
        .as_str()
        .is_some_and(|key| key.starts_with("ed25519:")));
    assert!(invite["direct"].is_array());
    let decoded = Ticket::decode(&local_ticket).unwrap();
    assert_eq!(decoded.node, "laptop");
    assert_eq!(
        decoded.overlay_ip,
        "10.173.0.20".parse::<std::net::Ipv4Addr>().unwrap()
    );

    // The local ticket always previews with a conflict, so the user cannot add themselves.
    let preview = post(
        &panel,
        "/api/ticket/preview",
        json!({ "ticket": local_ticket }),
    )
    .await;
    assert_eq!(preview.status, 200);
    assert!(preview.json()["conflict"].is_string());

    let desktop_identity = Identity::from_seed([11; 32]);
    let desktop = ticket(
        "desktop",
        "10.173.0.30",
        &desktop_identity,
        &["192.168.1.30:7733"],
    );
    let preview = post(&panel, "/api/ticket/preview", json!({ "ticket": desktop })).await;
    assert_eq!(preview.status, 200);
    let preview = preview.json();
    assert_eq!(preview["conflict"], Value::Null);
    assert_eq!(preview["already_exists"], false);
    assert_eq!(preview["ticket"]["node"], "desktop");
    assert_eq!(preview["ticket"]["overlay_ip"], "10.173.0.30");
    assert_eq!(preview["ticket"]["direct"][0], "192.168.1.30:7733");
    assert!(!panel.config().peers.contains_key("desktop"));

    // A ticket reusing a configured peer name with another key is a conflict.
    let conflicting = ticket(
        "nas",
        "10.173.0.31",
        &desktop_identity,
        &["192.168.1.31:7733"],
    );
    let preview = post(
        &panel,
        "/api/ticket/preview",
        json!({ "ticket": conflicting }),
    )
    .await;
    assert_eq!(preview.status, 200);
    assert!(preview.json()["conflict"]
        .as_str()
        .is_some_and(|message| message.contains("different public key")));

    let rejected = post(&panel, "/api/join", json!({ "ticket": conflicting })).await;
    assert_eq!(rejected.status, 409);
    assert!(rejected.json()["error"].is_string());
    assert_eq!(panel.config().peers.len(), 1);

    let joined = post(&panel, "/api/join", json!({ "ticket": desktop })).await;
    assert_eq!(joined.status, 200);
    assert_eq!(joined.json()["ok"], true);
    assert_eq!(joined.json()["restart_required"], false);
    assert_eq!(joined.json()["hot_applied"], true);
    assert_eq!(joined.json()["peer"], "desktop");
    assert_eq!(panel.config().peers["desktop"].static_direct.len(), 1);
    let live = get(&panel, "/api/status").await.json();
    assert!(
        live["peers"]["desktop"].is_object(),
        "hot-joined peer must appear immediately in /api/status"
    );

    // Updating node notes & tags persists immediately without flagging a restart.
    let self_meta = put(
        &panel,
        "/api/nodes/laptop/meta",
        json!({ "note": "主力笔记本", "tags": ["#工作", "主力"] }),
    )
    .await;
    assert_eq!(self_meta.status, 200, "{}", self_meta.body);
    assert_eq!(self_meta.json()["restart_required"], false);
    assert_eq!(self_meta.json()["note"], "主力笔记本");
    assert_eq!(self_meta.json()["tags"], json!(["工作", "主力"]));

    let peer_meta = put(
        &panel,
        "/api/nodes/desktop/meta",
        json!({ "note": "客厅小主机", "tags": ["家用", "NAS"] }),
    )
    .await;
    assert_eq!(peer_meta.status, 200, "{}", peer_meta.body);
    assert_eq!(peer_meta.json()["restart_required"], false);
    assert_eq!(peer_meta.json()["synced"], true);

    let live_after = get(&panel, "/api/status").await.json();
    assert_eq!(live_after["note"], "主力笔记本");
    assert_eq!(live_after["tags"], json!(["工作", "主力"]));
    assert_eq!(live_after["peers"]["desktop"]["note"], "客厅小主机");
    assert_eq!(
        live_after["peers"]["desktop"]["tags"],
        json!(["家用", "NAS"])
    );
    let cfg_after = get(&panel, "/api/config").await.json();
    assert_eq!(cfg_after["restart_required"], false);
    assert_eq!(cfg_after["note"], "主力笔记本");
    assert_eq!(
        panel.config().peers["desktop"].note.as_deref(),
        Some("客厅小主机")
    );

    let bad_ticket = post(&panel, "/api/join", json!({ "ticket": "braid1:nope" })).await;
    assert_eq!(bad_ticket.status, 400);

    let bad_preview = post(
        &panel,
        "/api/ticket/preview",
        json!({ "ticket": "braid1:nope" }),
    )
    .await;
    assert_eq!(bad_preview.status, 400);

    let updated = put(
        &panel,
        "/api/peers/desktop",
        json!({
            "ip": "10.173.0.31",
            "static_direct": ["192.168.1.31:7733", "192.168.1.32:7733"],
            "underlay": [{ "driver": "tailscale", "addresses": ["100.64.0.31:7733"] }],
        }),
    )
    .await;
    assert_eq!(updated.status, 200);
    assert_eq!(updated.json()["restart_required"], true);
    let config = panel.config();
    assert_eq!(
        config.peers["desktop"].ip,
        "10.173.0.31".parse::<std::net::Ipv4Addr>().unwrap()
    );
    assert_eq!(config.peers["desktop"].static_direct.len(), 2);
    assert_eq!(
        config.peers["desktop"].underlay[&DriverKind::Tailscale],
        ["100.64.0.31:7733".parse().unwrap()]
    );

    let invalid = put(&panel, "/api/peers/desktop", json!({ "ip": "10.174.0.40" })).await;
    assert_eq!(invalid.status, 400);
    assert_eq!(
        panel.config().peers["desktop"].ip,
        "10.173.0.31".parse::<std::net::Ipv4Addr>().unwrap()
    );

    let unknown = put(&panel, "/api/peers/ghost", json!({ "ip": "10.173.0.40" })).await;
    assert_eq!(unknown.status, 404);

    let preference = post(
        &panel,
        "/api/routing",
        json!({ "prefer": [{ "peer": "desktop", "drivers": ["direct"] }] }),
    )
    .await;
    assert_eq!(preference.status, 200);
    assert!(panel.config().routing.prefer.contains_key("desktop"));

    let removed = request(&panel, "DELETE", "/api/peers/desktop", None).await;
    assert_eq!(removed.status, 200);
    assert_eq!(removed.json()["ok"], true);
    let config = panel.config();
    assert!(!config.peers.contains_key("desktop"));
    assert!(
        !config.routing.prefer.contains_key("desktop"),
        "removing a peer must drop its routing preference too"
    );

    let missing = request(&panel, "DELETE", "/api/peers/desktop", None).await;
    assert_eq!(missing.status, 404);

    assert_eq!(
        get(&panel, "/api/config").await.json()["restart_required"],
        true
    );
}

#[tokio::test]
async fn ping_reports_rounds_and_unknown_peers_are_not_found() {
    let panel = start_panel().await;

    let response = post(&panel, "/api/ping", json!({ "peer": "nas", "count": 1 })).await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["peer"], "nas");
    let rounds = body["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 1);
    assert!(rounds[0]["links"].is_object());

    let unknown = post(&panel, "/api/ping", json!({ "peer": "ghost" })).await;
    assert_eq!(unknown.status, 404);
    assert!(unknown.json()["error"].is_string());

    let too_few = post(&panel, "/api/ping", json!({ "peer": "nas", "count": 0 })).await;
    assert_eq!(too_few.status, 400);
    let too_many = post(&panel, "/api/ping", json!({ "peer": "nas", "count": 21 })).await;
    assert_eq!(too_many.status, 400);
}

#[tokio::test]
async fn events_filter_by_peer_and_validate_the_limit() {
    let panel = start_panel().await;

    let response = get(&panel, "/api/events?peer=nas&limit=10").await;
    assert_eq!(response.status, 200);
    let events = response.json();
    assert!(events.is_array());
    assert!(events
        .as_array()
        .unwrap()
        .iter()
        .all(|event| event["peer"] == "nas"));

    assert_eq!(get(&panel, "/api/events?limit=10").await.status, 200);
    assert_eq!(get(&panel, "/api/events?limit=0").await.status, 400);
    assert_eq!(get(&panel, "/api/events?limit=501").await.status, 400);
    assert_eq!(get(&panel, "/api/events?limit=soon").await.status, 400);
}

#[tokio::test]
async fn restart_is_refused_when_the_node_is_not_supervised() {
    let panel = start_panel().await;
    let response = post(&panel, "/api/restart", json!({})).await;
    assert_eq!(response.status, 409);
    assert!(response.json()["error"]
        .as_str()
        .is_some_and(|message| message.contains("not supervised")));
}

#[tokio::test]
async fn status_and_components_still_answer() {
    let panel = start_panel().await;

    let status = get(&panel, "/api/status").await;
    assert_eq!(status.status, 200);
    let status = status.json();
    assert_eq!(status["node"], "laptop");
    assert_eq!(status["overlay_ip"], "10.173.0.20");
    assert!(status["peers"]["nas"].is_object());

    let components = get(&panel, "/api/components").await;
    assert_eq!(components.status, 200);
    let components = components.json();
    assert_eq!(components.as_array().unwrap().len(), 1);
    assert_eq!(components[0]["driver"], "direct");
}

#[tokio::test]
async fn lazy_channels_report_asleep_links_and_component_residency() {
    let panel = start_panel_with_lazy(true).await;

    let status = get(&panel, "/api/status").await.json();
    assert_eq!(status["lazy"]["mode"], "asymmetric");
    let links = status["peers"]["nas"]["links"].as_array().unwrap();
    let tailscale_link = links
        .iter()
        .find(|link| link["id"] == "tailscale/127.0.0.1:7733")
        .unwrap();
    assert_eq!(tailscale_link["state"], "asleep");
    assert_eq!(status["peers"]["nas"]["explanation"]["reason"], "no_path");
    let ping = post(&panel, "/api/ping", json!({"peer":"nas", "count":1}))
        .await
        .json();
    let skipped = &ping["rounds"][0]["skipped"];
    assert_eq!(skipped["tailscale/127.0.0.1:7733"], "sleeping");
    assert_eq!(skipped["direct/127.0.0.1:9"], "no_session");
    assert_eq!(skipped["fused"], "no_route");

    let components = get(&panel, "/api/components").await.json();
    let tailscale = components
        .as_array()
        .unwrap()
        .iter()
        .find(|component| component["driver"] == "tailscale")
        .unwrap();
    assert_eq!(tailscale["state"], "sleeping");
    assert_eq!(tailscale["residency"], json!([]));
    assert!(tailscale["rss_bytes"].is_null());

    let config = get(&panel, "/api/config").await.json();
    assert_eq!(config["lazy"]["mode"], "asymmetric");
    assert_eq!(config["lazy"]["top_k"], 2);
    assert_eq!(config["lazy"]["idle_peer_k"], 0);
    assert_eq!(config["lazy"]["go_mem_diet"], true);
}

#[tokio::test]
async fn mobile_cards_round_trip_and_reject_invalid_writes() {
    use braid_core::profile;
    let panel = start_panel().await;
    let dir = tempfile::tempdir().unwrap();
    let phone = profile::init(dir.path()).unwrap();
    let ours = get(&panel, "/api/card").await.json()["card"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ours.starts_with("braid3:"));
    let before = std::fs::read(panel.config_path()).unwrap();
    for bad in [&ours[..], "braid3:bogus.invalid"] {
        assert_eq!(
            post(&panel, "/api/card", json!({"card":bad})).await.status,
            400
        );
        assert_eq!(std::fs::read(panel.config_path()).unwrap(), before);
    }
    assert!(profile::accept(&phone, &ours).is_err());
    profile::set_relay(&phone, "https://relay.example.org").unwrap();
    profile::set_relay(panel.config_path(), "https://relay.example.org").unwrap();
    profile::accept(&phone, &ours).unwrap();
    let other = profile::card(&phone).unwrap();
    let r = post(&panel, "/api/card", json!({"card":other})).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["restart_required"], true);
    let config = panel.config();
    let name = BraidConfig::load(&phone).unwrap().node;
    assert_eq!(config.drivers.direct.derp.unwrap().peer, name);
    assert!(config.peers.contains_key(&name));
}

#[tokio::test]
async fn cross_origin_mutating_api_requests_are_rejected() {
    let panel = start_panel().await;
    let host = format!("127.0.0.1:{}", panel.ui.addr().port());
    let cases = [
        ("/api/join", json!({"ticket": "braid1:not-a-ticket"})),
        ("/api/exit-node", json!({"advertise": false})),
        (
            "/api/credential",
            json!({"driver": "tailscale", "value": "attacker-key", "activate": true}),
        ),
    ];
    for (path, body) in &cases {
        let origin = raw_request(
            &panel,
            "POST",
            path,
            &[
                ("Host", &host),
                ("Origin", "https://evil.example"),
                ("Content-Type", "application/json"),
            ],
            Some(body),
        )
        .await;
        assert!(
            matches!(origin.status, 400 | 403),
            "{path} with cross-origin Origin: {}",
            origin.body
        );

        let form = raw_request(
            &panel,
            "POST",
            path,
            &[("Host", &host), ("Content-Type", "text/plain")],
            Some(body),
        )
        .await;
        assert!(
            matches!(form.status, 400 | 403),
            "{path} with text/plain body: {}",
            form.body
        );

        let fetch = raw_request(
            &panel,
            "POST",
            path,
            &[
                ("Host", &host),
                ("Content-Type", "application/json"),
                ("Sec-Fetch-Site", "cross-site"),
            ],
            Some(body),
        )
        .await;
        assert!(
            matches!(fetch.status, 400 | 403),
            "{path} with cross-site fetch metadata: {}",
            fetch.body
        );
    }
    let cross_origin_read = raw_request(
        &panel,
        "GET",
        "/api/config",
        &[("Host", &host), ("Origin", "https://evil.example")],
        None,
    )
    .await;
    assert!(
        matches!(cross_origin_read.status, 400 | 403),
        "{}",
        cross_origin_read.body
    );
    let cross_site_read = raw_request(
        &panel,
        "GET",
        "/api/config",
        &[("Host", &host), ("Sec-Fetch-Site", "cross-site")],
        None,
    )
    .await;
    assert!(
        matches!(cross_site_read.status, 400 | 403),
        "{}",
        cross_site_read.body
    );
    // None of the rejected requests may have changed the config or written a secret.
    let config = panel.config();
    assert!(!config.peers.contains_key("attacker"));
    assert!(!panel.base().join("secrets/tailscale.key").exists());
    assert!(!config.drivers.tailscale.process.enabled);
}

#[tokio::test]
async fn dns_rebinding_host_headers_are_rejected_even_for_reads() {
    let panel = start_panel().await;
    for path in ["/api/config", "/api/invite"] {
        let response = raw_request(
            &panel,
            "GET",
            path,
            &[("Host", "attacker.example:7735")],
            None,
        )
        .await;
        assert!(
            matches!(response.status, 400 | 403),
            "{path}: {}",
            response.body
        );
        assert!(!response.body.contains("ticket"));
    }
}

#[tokio::test]
async fn valid_loopback_requests_with_host_port_and_json_content_type_succeed() {
    let panel = start_panel().await;
    let host = format!("127.0.0.1:{}", panel.ui.addr().port());
    let origin = format!("http://{host}");
    let config = raw_request(
        &panel,
        "GET",
        "/api/config",
        &[
            ("Host", &host),
            ("Origin", &origin),
            ("Sec-Fetch-Site", "same-origin"),
        ],
        None,
    )
    .await;
    assert_eq!(config.status, 200, "{}", config.body);
    assert_eq!(config.json()["node"], "laptop");

    let updated = raw_request(
        &panel,
        "POST",
        "/api/overlay",
        &[
            ("Host", &host),
            ("Origin", &origin),
            ("Content-Type", "application/json; charset=utf-8"),
        ],
        Some(&json!({"split_dns": true})),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.body);
    assert!(panel.config().overlay.split_dns);

    // Bodyless writes used by the UI must not be blocked by the JSON content type rule.
    let restart = raw_request(&panel, "POST", "/api/restart", &[("Host", &host)], None).await;
    assert_eq!(restart.status, 409, "{}", restart.body);
    let delete = raw_request(
        &panel,
        "DELETE",
        "/api/peers/missing",
        &[("Host", &host)],
        None,
    )
    .await;
    assert_eq!(delete.status, 404, "{}", delete.body);
}

#[tokio::test]
async fn support_report_and_metrics_are_redacted_bounded_and_loopback_only() {
    let panel = start_panel().await;
    let response = get(&panel, "/api/diagnostics").await;
    assert_eq!(response.status, 200);
    let report = response.json();
    assert_eq!(report["peer_count"], 1);
    assert_eq!(report["log"]["persistent"], true);
    assert!(report["log"]["entries"].as_array().unwrap().iter().any(|e| e["event"] == "engine_started"));
    for forbidden in ["laptop", "\"nas\"", "127.0.", "10.173.", "pubkey", "identity.key", "session_ids", "last_error"] {
        assert!(!response.body.contains(forbidden), "leaked {forbidden}");
    }
    assert_eq!(get(&panel, "/api/logs?limit=513").await.status, 400);
    assert_eq!(get(&panel, "/api/logs?level=unknown").await.status, 400);
    assert_eq!(post(&panel, "/api/logs/debug", json!({"minutes":31})).await.status, 400);
    assert_eq!(post(&panel, "/api/logs/debug", json!({"minutes":5})).await.status, 200);
    let logs = get(&panel, "/api/logs?limit=1&level=info").await.json();
    assert_eq!(logs["entries"].as_array().unwrap().len(), 1);
    assert!(logs["debug_remaining_secs"].as_u64().unwrap() > 0);
    assert_eq!(get(&panel, "/api/metrics").await.status, 404);
    let metrics = start_panel_configured(false, true, true).await;
    let body = get(&metrics, "/api/metrics").await;
    assert_eq!(body.status, 200);
    assert!(body.body.contains("braid_channel_tx_packets_total{driver=\"direct\"}"));
    assert!(!body.body.contains("nas"));
    for path in ["/api/metrics", "/api/logs", "/api/diagnostics"] {
        for headers in [
            vec![("Host","untrusted.invalid")],
            vec![("Host","127.0.0.1"),("Sec-Fetch-Site","cross-site")],
        ] {
            assert_ne!(raw_request(&metrics, "GET", path, &headers, None).await.status, 200);
        }
    }
}

#[tokio::test]
async fn managed_membership_is_revision_checked_and_applied_without_restart() {
    let panel = start_panel().await;
    let route = "/api/membership";
    let initial = get(&panel, route).await.json();
    assert_eq!(initial["mode"], "personal");
    assert_eq!(initial["members"].as_array().unwrap().len(), 2);
    let create = json!({"action":"create","revision":0,"expected_members":initial["members"]});
    for headers in [
        vec![("Host", "localhost"), ("Content-Type", "text/plain")],
        vec![("Host", "localhost"), ("Content-Type", "application/json"), ("Sec-Fetch-Site", "cross-site")],
        vec![("Host", "example.org"), ("Content-Type", "application/json")],
    ] {
        let result = raw_request(&panel, "POST", route, &headers, Some(&create)).await;
        assert_eq!(result.status, 400);
    }
    let mut stale = create.clone();
    stale["expected_members"] = json!([]);
    assert_eq!(post(&panel, route, stale).await.status, 400);
    let published = post(&panel, route, create.clone()).await.json();
    assert_eq!(published["role"], "owner");
    assert_eq!(published["pending"], 1);
    assert_eq!(published["members"][1]["confirmed"], false);
    assert_eq!(post(&panel, route, create).await.status, 400);
    assert_eq!(post(&panel, "/api/pair", json!({"action":"start"})).await.status, 409);
    let next = post(&panel, route, json!({"action":"revoke","name":"nas","revision":1})).await.json();
    assert_eq!(next["revision"], 2);
    assert_eq!(next["pending"], 0);
    let cfg = get(&panel, "/api/config").await.json();
    assert_eq!(cfg["restart_required"], false);
    assert_eq!(cfg["peers"], json!([]));
    assert_eq!(get(&panel, "/api/status").await.json()["peers"], json!({}));
    assert!(BraidConfig::load(panel.config_path()).unwrap().peers.is_empty());
}
