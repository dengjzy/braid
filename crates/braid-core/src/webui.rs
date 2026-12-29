//! Loopback web panel for a running node.
//!
//! Reads combine engine state and the current `braid.yaml`. Exit settings, new
//! peers, and node metadata can be applied to the running engine.

use crate::config::{
    BraidConfig, DriverEdit, DriverKind, DriversConfig, EditError, ExitNodeConfig, ExitNodeEdit,
    LazyConfig, MeshConfig, OverlayEdit, PeerEdit, RoutingEdit, UpdateConfig, UpdateConfigEdit,
};
use crate::engine::{ComponentStatus, EngineHandle};
use crate::identity::Identity;
use crate::ticket::{self, Ticket};
use crate::update::{valid_sha256, ComponentKind};
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

mod exit_check;
pub mod readonly;

fn panel_html() -> &'static [u8] {
    static PAGE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PAGE.get_or_init(|| {
        let packed = include_bytes!(concat!(env!("OUT_DIR"), "/panel.zlib"));
        miniz_oxide::inflate::decompress_to_vec_zlib(packed).expect("invalid embedded Web UI")
    })
}

#[test]
fn embedded_panel_matches_build_input() {
    assert_eq!(panel_html(), include_bytes!("webui_page.html").as_slice());
}
const MAX_REQUEST_BYTES: usize = 65_536;
const MAX_CONNECTIONS: usize = 64;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_EVENTS: usize = 500;
const DEFAULT_EVENT_LIMIT: usize = 50;
const MAX_PING_ROUNDS: usize = 20;
const DEFAULT_PING_ROUNDS: usize = 3;

pub struct WebUi {
    task: JoinHandle<()>,
    addr: SocketAddr,
}

impl WebUi {
    /// Bind the loopback panel. Reads are always allowed; writes touch the config file.
    pub async fn start(
        addr: SocketAddr,
        engine: EngineHandle,
        config: &BraidConfig,
        base: &Path,
        config_path: &Path,
    ) -> Result<Self> {
        anyhow::ensure!(addr.ip().is_loopback(), "web panel must bind loopback");
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind web panel {addr}"))?;
        let addr = listener.local_addr()?;
        let token = std::env::var("BRAID_WEBUI_TOKEN")
            .ok()
            .filter(|value| !value.is_empty())
            .map(String::into_bytes);
        let panel = Panel {
            pairing: tokio::sync::Mutex::new(None),
            token,
            startup: restart_fingerprint(&serde_json::to_value(SettingsView::build(
                config,
                base,
                config_path,
            ))?),
            mesh: config.mesh.clone(),
            hot_added_peers: std::sync::Mutex::new(std::collections::HashSet::new()),
            exit_node_edits: tokio::sync::Mutex::new(()),
            update_edits: tokio::sync::Mutex::new(()),
            base: base.to_path_buf(),
            config_path: config_path.to_path_buf(),
            managed: std::env::var_os("INVOCATION_ID").is_some()
                || std::env::var_os("XPC_SERVICE_NAME").is_some(),
            dirty: AtomicBool::new(false),
        };
        let task = tokio::spawn(serve(listener, engine, panel));
        Ok(Self { task, addr })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for WebUi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the settings page shows: the effective configuration with credentials reduced to presence.
#[derive(Serialize)]
struct SettingsView {
    node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    meta_updated_ms: u64,
    public_key: Option<String>,
    direct_endpoints: Vec<String>,
    overlay: OverlayView,
    mesh: MeshConfig,
    update: UpdateConfig,
    exit_node: ExitNodeConfig,
    available_drivers: Vec<DriverKind>,
    drivers: Vec<DriverView>,
    peers: Vec<PeerView>,
    routing: RoutingView,
    lazy: LazyConfig,
    paths: PathsView,
}

#[derive(Serialize)]
struct ComponentView<'a> {
    #[serde(flatten)]
    status: &'a ComponentStatus,
    residency: &'a [String],
}

#[derive(Serialize)]
struct OverlayView {
    cidr: String,
    ip: String,
    mtu: u16,
    hosts_sync: bool,
    split_dns: bool,
}

#[derive(Serialize)]
struct DriverView {
    driver: DriverKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_links: Option<ProviderLinks>,
    enabled: bool,
    listen_port: Option<u16>,
    listen: Option<String>,
    binary: String,
    credentials: Vec<CredentialView>,
    options: Map<String, Value>,
}

// Navigation only. Neither profile settings nor panel inputs can supply an
// external destination. The embedded page remains a self-contained asset.
#[derive(Serialize)]
struct ProviderLinks {
    console: &'static str,
    docs: &'static str,
}

fn provider_links(driver: DriverKind) -> Option<ProviderLinks> {
    Some(match driver {
        DriverKind::Netbird => ProviderLinks {
            console: "https://app.netbird.io/settings?tab=setup-keys",
            docs: "https://docs.netbird.io/manage/peers/register-machines-using-setup-keys",
        },
        DriverKind::Tailscale => ProviderLinks {
            console: "https://console.tailscale.com/admin/settings/keys",
            docs: "https://tailscale.com/docs/features/access-control/auth-keys",
        },
        DriverKind::Zerotier => ProviderLinks {
            console: "https://central.zerotier.com/",
            docs: "https://docs.zerotier.com/start/",
        },
        _ => return None,
    })
}

#[derive(Serialize)]
struct CredentialView {
    name: &'static str,
    present: bool,
    source: String,
}

#[derive(Serialize)]
struct PeerView {
    name: String,
    ip: String,
    public_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    meta_updated_ms: u64,
    static_direct: Vec<String>,
    underlay: Vec<UnderlayView>,
}

#[derive(Serialize)]
struct UnderlayView {
    driver: DriverKind,
    addresses: Vec<String>,
}

#[derive(Serialize)]
struct RoutingView {
    hysteresis: f64,
    dup_small_bytes: usize,
    dup_rate_limit_bytes_per_second: u64,
    dup_max_rtt_diff_ms: u64,
    prefer: Vec<PreferView>,
}

#[derive(Serialize)]
struct PreferView {
    peer: String,
    drivers: Vec<DriverKind>,
}

#[derive(Serialize)]
struct PathsView {
    config: String,
    identity: String,
    state: String,
    socks: String,
}

impl SettingsView {
    fn build(config: &BraidConfig, base: &Path, config_path: &Path) -> Self {
        let mut views = vec![DriverView {
            driver: DriverKind::Direct,
            provider_links: None,
            enabled: config.drivers.direct.enabled,
            listen_port: None,
            listen: Some(config.drivers.direct.listen.to_string()),
            binary: "built in".into(),
            credentials: Vec::new(),
            options: Map::from_iter([
                ("stun_enabled".into(), json!(config.drivers.direct.uses_stun())),
                ("stun_servers".into(), json!(config.drivers.direct.stun_hosts())),
                ("stun_default".into(), json!(crate::config::DEFAULT_STUN)),
                ("stun_socket".into(), json!(config.drivers.direct.stun)),
            ]),
        }];
        // Disabled channels stay visible so the panel can switch them on.
        for (driver, options) in config.drivers.all_library_channels() {
            if !crate::config::DriversConfig::available(driver) {
                continue;
            }
            let public = config.drivers.public_options(driver);
            views.push(DriverView {
                driver,
                provider_links: provider_links(driver),
                enabled: options.enabled,
                listen_port: Some(options.listen_port),
                listen: None,
                binary: "built in".into(),
                credentials: credentials_of(config, driver, &public),
                options: redact(&public),
            });
        }
        Self {
            node: config.node.clone(),
            note: config.note.clone(),
            tags: config.tags.clone(),
            meta_updated_ms: config.meta_updated_ms,
            public_key: Identity::load(config.private_key_path(base))
                .ok()
                .map(|identity| identity.public_key_string()),
            direct_endpoints: ticket::local_ticket_endpoints(config)
                .iter()
                .map(ToString::to_string)
                .collect(),
            overlay: OverlayView {
                cidr: config.overlay.cidr.to_string(),
                ip: config.overlay.ip.to_string(),
                mtu: config.overlay.mtu,
                hosts_sync: config.overlay.hosts_sync,
                split_dns: config.overlay.split_dns,
            },
            mesh: config.mesh.clone(),
            update: config.update.clone(),
            exit_node: config.exit_node.clone(),
            available_drivers: views.iter().map(|view| view.driver).collect(),
            drivers: views,
            peers: config
                .peers
                .iter()
                .map(|(name, peer)| PeerView {
                    name: name.clone(),
                    ip: peer.ip.to_string(),
                    public_key: format_public_key(&peer.pubkey.to_bytes()),
                    note: peer.note.clone(),
                    tags: peer.tags.clone(),
                    meta_updated_ms: peer.meta_updated_ms,
                    static_direct: peer.static_direct.iter().map(ToString::to_string).collect(),
                    underlay: peer
                        .underlay
                        .iter()
                        .map(|(driver, addresses)| UnderlayView {
                            driver: *driver,
                            addresses: addresses.iter().map(ToString::to_string).collect(),
                        })
                        .collect(),
                })
                .collect(),
            routing: RoutingView {
                hysteresis: config.routing.hysteresis,
                dup_small_bytes: config.routing.dup_small_bytes,
                dup_rate_limit_bytes_per_second: config.routing.dup_rate_limit_bytes_per_sec,
                dup_max_rtt_diff_ms: config.routing.dup_max_rtt_diff_ms,
                prefer: config
                    .routing
                    .prefer
                    .iter()
                    .map(|(peer, drivers)| PreferView {
                        peer: peer.clone(),
                        drivers: drivers.clone(),
                    })
                    .collect(),
            },
            lazy: config.lazy.clone(),
            paths: PathsView {
                config: config_path.display().to_string(),
                identity: config.private_key_path(base).display().to_string(),
                state: base.join("state").display().to_string(),
                socks: base.join("sock").display().to_string(),
            },
        }
    }
}

fn credentials_of(
    config: &BraidConfig,
    driver: DriverKind,
    options: &Map<String, Value>,
) -> Vec<CredentialView> {
    let (name, file) = match driver {
        DriverKind::Tailscale => ("auth_key", &config.drivers.tailscale.auth_key_file),
        DriverKind::Netbird => ("setup_key", &config.drivers.netbird.setup_key_file),
        DriverKind::Easytier => ("network_secret", &config.drivers.easytier.secret_file),
        DriverKind::Vnt => ("token", &config.drivers.vnt.token_file),
        DriverKind::Zerotier | DriverKind::Direct => return Vec::new(),
    };
    let inline = options
        .get(name)
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let source = if let Some(path) = file {
        path.display().to_string()
    } else if inline {
        "driver_config".to_string()
    } else {
        "not configured".to_string()
    };
    vec![CredentialView {
        name,
        present: file.is_some() || inline,
        source,
    }]
}

/// Secrets reach the panel only as a placeholder; anything local can read this.
fn redact(options: &Map<String, Value>) -> Map<String, Value> {
    options
        .iter()
        .map(|(key, value)| {
            let lowered = key.to_ascii_lowercase();
            let secret = ["secret", "token", "password", "key", "auth"]
                .iter()
                .any(|needle| lowered.contains(needle));
            let value = if secret && !value.is_null() {
                Value::from("********")
            } else {
                value.clone()
            };
            (key.clone(), value)
        })
        .collect()
}

fn format_public_key(bytes: &[u8; 32]) -> String {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    format!("ed25519:{}", STANDARD.encode(bytes))
}

struct Panel {
    pairing: tokio::sync::Mutex<Option<crate::pairing::Session>>,
    /// Optional shared secret read from `BRAID_WEBUI_TOKEN` at startup.
    token: Option<Vec<u8>>,
    /// Restart-sensitive portion of the configuration as it looked at startup.
    startup: Value,
    /// The running engine keeps these settings until restart.
    mesh: MeshConfig,
    /// Peers hot-added live into the engine without requiring a daemon restart.
    hot_added_peers: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Commit exit-node YAML and the corresponding engine command in the same order.
    exit_node_edits: tokio::sync::Mutex<()>,
    /// Keep update configuration edits ordered on disk and in the engine.
    update_edits: tokio::sync::Mutex<()>,
    base: PathBuf,
    config_path: PathBuf,
    managed: bool,
    /// Set by restart-requiring writes, covering changes a config diff cannot see.
    dirty: AtomicBool,
}

impl Panel {
    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    fn record_hot_peer(&self, name: &str) {
        if let Ok(mut set) = self.hot_added_peers.lock() {
            set.insert(name.to_owned());
        }
    }
}

/// Live exit settings and metadata do not participate in restart detection.
fn restart_fingerprint(view: &Value) -> Value {
    let mut copy = view.clone();
    if let Some(root) = copy.as_object_mut() {
        root.remove("note");
        root.remove("tags");
        root.remove("meta_updated_ms");
        root.remove("exit_node");
        root.remove("update");
        if let Some(peers) = root.get_mut("peers").and_then(Value::as_array_mut) {
            for peer in peers {
                if let Some(obj) = peer.as_object_mut() {
                    obj.remove("note");
                    obj.remove("tags");
                    obj.remove("meta_updated_ms");
                }
            }
        }
    }
    copy
}

/// A refused request, carrying enough detail to pick the HTTP status.
struct ApiError {
    status: u16,
    reason: &'static str,
    message: String,
    allow: Option<&'static str>,
}

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            reason: "Bad Request",
            message: message.into(),
            allow: None,
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            reason: "Not Found",
            message: message.into(),
            allow: None,
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: 401,
            reason: "Unauthorized",
            message: message.into(),
            allow: None,
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: 409,
            reason: "Conflict",
            message: message.into(),
            allow: None,
        }
    }

    fn method_not_allowed(allow: &'static str) -> Self {
        Self {
            status: 405,
            reason: "Method Not Allowed",
            message: "method not allowed".into(),
            allow: Some(allow),
        }
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: 500,
            reason: "Internal Server Error",
            message: error.to_string(),
            allow: None,
        }
    }

    fn response(&self) -> Vec<u8> {
        let body = json!({ "error": self.message }).to_string();
        let allow = self
            .allow
            .map(|allow| format!("Allow: {allow}\r\n"))
            .unwrap_or_default();
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{allow}\r\n",
            self.status,
            self.reason,
            body.len()
        );
        [head.as_bytes(), body.as_bytes()].concat()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(error)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        Self::internal(error)
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(error: serde_json::Error) -> Self {
        Self::bad(format!("invalid JSON: {error}"))
    }
}

impl From<EditError> for ApiError {
    fn from(error: EditError) -> Self {
        match error {
            EditError::Invalid(message) => Self::bad(message),
            EditError::NotFound(message) => Self::not_found(message),
            EditError::Internal(error) => Self::internal(error),
        }
    }
}

type ApiResult<T> = std::result::Result<T, ApiError>;

async fn serve(listener: TcpListener, engine: EngineHandle, panel: Panel) {
    let panel = std::sync::Arc::new(panel);
    let connections = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "web panel accept failed; retrying");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            tracing::debug!(%peer, "web panel connection limit reached; dropping connection");
            drop(stream);
            continue;
        };
        let engine = engine.clone();
        let panel = panel.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = respond(stream, engine, &panel).await {
                tracing::debug!(%error, "web panel request failed");
            }
        });
    }
}

async fn respond(mut stream: TcpStream, engine: EngineHandle, panel: &Panel) -> Result<()> {
    let request = match tokio::time::timeout(
        REQUEST_TIMEOUT,
        read_request(&mut stream, panel.token.as_deref()),
    )
    .await
    {
        Ok(Ok(request)) => request,
        Ok(Err(error)) => {
            let response = error.response();
            return finish(&mut stream, response).await;
        }
        Err(_) => {
            let response = ApiError::bad("request timed out").response();
            let _ = finish(&mut stream, response).await;
            return Ok(());
        }
    };
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((request.target.as_str(), ""));
    let response = route(&request.method, path, query, &request.body, engine, panel).await;
    finish(&mut stream, response).await
}

async fn finish(stream: &mut TcpStream, response: Vec<u8>) -> Result<()> {
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        stream.write_all(&response).await?;
        stream.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("response write timed out"))??;
    Ok(())
}

async fn route(
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    engine: EngineHandle,
    panel: &Panel,
) -> Vec<u8> {
    if method == "GET" && matches!(path, "/" | "/index.html") {
        return reply("text/html; charset=utf-8", panel_html());
    }
    if method == "GET" && path == "/api/metrics" && engine.log.metrics_enabled() {
        return match engine.diagnostics().await {
            Ok(report) => reply("text/plain; version=0.0.4; charset=utf-8", report.metrics().as_bytes()),
            Err(err) => ApiError::internal(err).response(),
        };
    }
    match api(method, path, query, body, &engine, panel).await {
        Ok(value) => json_reply(&value),
        Err(error) => error.response(),
    }
}

async fn api(
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    engine: &EngineHandle,
    panel: &Panel,
) -> ApiResult<Value> {
    match (method, path) {
        ("GET", "/api/status") => {
            let mut status = serde_json::to_value(engine.status().await?)?;
            if let Some(peers) = status["peers"].as_object_mut() {
                let links = peers
                    .values_mut()
                    .filter_map(|peer| peer["links"].as_array_mut());
                for link in links.flatten() {
                    if link["state"] == "sleeping" {
                        link["state"] = json!("asleep");
                    }
                }
            }
            Ok(status)
        }
        ("GET", "/api/components") => {
            let components = engine.components().await?;
            let views: Vec<_> = components
                .iter()
                .map(|status| ComponentView {
                    status,
                    residency: &status.pinned_by,
                })
                .collect();
            Ok(serde_json::to_value(views)?)
        }
        ("GET", "/api/events") => events(engine, query).await,
        ("GET", "/api/diagnostics") => Ok(serde_json::to_value(engine.diagnostics().await?)?),
        ("GET", "/api/logs") => {
            let limit = query_value(query, "limit").unwrap_or_else(|| "50".into())
                .parse::<usize>().ok().filter(|v| (1..=crate::diagnostics::HISTORY).contains(v))
                .ok_or_else(|| ApiError::bad("limit must be 1..=512"))?;
            let level = query_value(query, "level").map(|s| serde_json::from_value(Value::String(s)))
                .transpose().map_err(|_| ApiError::bad("invalid log level"))?.unwrap_or_default();
            Ok(serde_json::to_value(engine.logs(limit, level))?)
        }
        ("POST", "/api/logs/debug") => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct DurationRequest { minutes: u64 }
            let request: DurationRequest = parse_body(body)?;
            engine.log.set_debug(request.minutes).map_err(|e| ApiError::bad(e.to_string()))?;
            Ok(json!({"ok": true}))
        }
        ("GET", "/api/membership") => engine.membership(json!({"action":"status"})).await.map_err(|e|ApiError::bad(e.to_string())),
        ("POST", "/api/membership") => {
            let request:Value = parse_body(body)?;
            engine.membership(request).await.map_err(|e|ApiError::bad(e.to_string()))
        }
        ("GET", "/api/config") => config_view(panel, engine).await,
        ("GET", "/api/updates") => {
            let mut updates = engine.updates_status().await?;
            updates.managed = panel.managed;
            Ok(serde_json::to_value(updates)?)
        }
        ("POST", "/api/updates/config") => update_config(panel, engine, body).await,
        ("POST", "/api/updates/scan") => {
            let mut updates = engine.scan_updates().await?;
            updates.managed = panel.managed;
            Ok(json!({ "ok": true, "updates": updates }))
        }
        ("POST", "/api/updates/apply") => apply_update(panel, engine, body).await,
        ("POST", "/api/pair") => pair(panel, engine, body).await,
        ("GET", "/api/card") => Ok(json!({"card":crate::profile::card(&panel.config_path)?})),
        ("POST", "/api/card") => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Import {
                card: String,
            }
            let request: Import = parse_body(body)?;
            crate::profile::accept(&panel.config_path, &request.card)
                .map_err(|_| ApiError::bad("无法配对，请核对卡片签名、设备地址与已有配对"))?;
            Ok(json!({"restart_required":true}))
        }
        ("GET", "/api/invite") => invite(panel),
        ("POST", "/api/overlay") => overlay(panel, body),
        ("POST", "/api/credential") => credential(panel, body),
        ("POST", "/api/driver") => driver(panel, body),
        ("POST", "/api/routing") => routing(panel, body),
        ("POST", "/api/exit-node/check") => exit_check::check(engine, body).await,
        ("POST", "/api/exit-node") => exit_node(panel, engine, body).await,
        ("POST", "/api/join") => join(panel, engine, body).await,
        ("POST", "/api/ticket/preview") => preview(panel, engine, body).await,
        ("POST", "/api/ping") => ping(engine, body).await,
        ("POST", "/api/restart") => restart(panel, engine),
        (_, _) => {
            if let Some(name) = node_meta_name(path) {
                return match method {
                    "PUT" => update_node_meta(panel, engine, name, body).await,
                    _ => Err(ApiError::method_not_allowed("PUT")),
                };
            }
            if let Some(name) = peer_name(path) {
                return match method {
                    "PUT" => update_peer(panel, name, body),
                    "DELETE" => delete_peer(panel, name),
                    _ => Err(ApiError::method_not_allowed("DELETE, PUT")),
                };
            }
            match allowed_methods(path) {
                Some(allow) => Err(ApiError::method_not_allowed(allow)),
                None => Err(ApiError::not_found("not found")),
            }
        }
    }
}

/// Which methods a known path accepts; `None` means the path does not exist.
fn allowed_methods(path: &str) -> Option<&'static str> {
    Some(match path {
        "/api/card" | "/api/membership" => "GET, POST",
        "/" | "/index.html" | "/api/status" | "/api/components" | "/api/config" | "/api/invite"
        | "/api/events" | "/api/updates" | "/api/logs" | "/api/diagnostics" => "GET",
        "/api/pair" | "/api/overlay" | "/api/logs/debug"
        | "/api/credential"
        | "/api/join"
        | "/api/restart"
        | "/api/ping"
        | "/api/driver"
        | "/api/routing"
        | "/api/exit-node"
        | "/api/exit-node/check"
        | "/api/updates/config"
        | "/api/updates/scan"
        | "/api/updates/apply"
        | "/api/ticket/preview" => "POST",
        _ if node_meta_name(path).is_some() => "PUT",
        _ if peer_name(path).is_some() => "DELETE, PUT",
        _ => return None,
    })
}

async fn update_config(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let edit: UpdateConfigEdit = parse_body(body)?;
    let _guard = panel.update_edits.lock().await;
    let previous = BraidConfig::load(&panel.config_path)?.update;
    let next = BraidConfig::apply_update_config_edit(&panel.config_path, &edit)?.update;
    match engine.update_config(next).await {
        Ok(mut updates) => {
            updates.managed = panel.managed;
            Ok(json!({ "ok": true, "restart_required": false, "updates": updates }))
        }
        Err(error) => {
            BraidConfig::apply_update_config_edit(&panel.config_path, &previous.into())?;
            Err(ApiError::internal(error))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    component: ComponentKind,
    sha256: String,
}

async fn apply_update(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let request: ApplyRequest = parse_body(body)?;
    if !valid_sha256(&request.sha256) {
        return Err(ApiError::bad(
            "sha256 must contain 64 lowercase hexadecimal digits",
        ));
    }
    let _guard = panel.update_edits.try_lock()
        .map_err(|_| ApiError::conflict("another update transaction is in progress"))?;
    let mut result = engine
        .apply_update(
            request.component,
            Some(request.sha256),
            Some(panel.config_path.clone()),
            None,
        )
        .await
        .map_err(|error| ApiError::conflict(format!("{error:#}")))?;
    if request.component == ComponentKind::Core && panel.managed {
        schedule_restart(engine);
        result.restart_triggered = true;
        result.restart_required = false;
    }
    Ok(serde_json::to_value(result)?)
}

fn node_meta_name(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/api/nodes/")
        .or_else(|| path.strip_prefix("/api/peers/"))?;
    let name = rest.strip_suffix("/meta")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

fn peer_name(path: &str) -> Option<&str> {
    path.strip_prefix("/api/peers/")
        .filter(|name| !name.is_empty() && !name.contains('/'))
}

async fn config_view(panel: &Panel, engine: &EngineHandle) -> ApiResult<Value> {
    let config = BraidConfig::load(&panel.config_path)?;
    let mut view = serde_json::to_value(SettingsView::build(
        &config,
        &panel.base,
        &panel.config_path,
    ))?;
    // Ignore peers that were already hot-loaded into the live engine when checking restart_required.
    let live = engine.status().await.ok();
    let live_peers: std::collections::HashSet<&str> = live.iter()
        .flat_map(|s| s.peers.keys().map(String::as_str)).collect();
    let mut startup = panel.startup.clone();
    // Signed roster changes are committed to disk and applied by the actor
    // together. A manual edit still requires restart when the peer remains live.
    if config.membership.is_some() && live.is_some() {
        if let Some(peers) = startup.get_mut("peers").and_then(Value::as_array_mut) {
            peers.retain(|p| p.get("name").and_then(Value::as_str).is_none_or(|n| {
                live_peers.contains(n) || config.peers.contains_key(n)
            }));
        }
    }
    let mut current_fp = restart_fingerprint(&view);
    if let (Some(cur_peers), Some(start_peers)) = (
        current_fp.get_mut("peers").and_then(Value::as_array_mut),
        startup.get("peers").and_then(Value::as_array),
    ) {
        let start_names: std::collections::HashSet<&str> = start_peers
            .iter()
            .filter_map(|p| p.get("name").and_then(Value::as_str))
            .collect();
        let hot_set = panel
            .hot_added_peers
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        cur_peers.retain(|peer| {
            let name = peer.get("name").and_then(Value::as_str).unwrap_or("");
            start_names.contains(name) || !(live_peers.contains(name) || hot_set.contains(name))
        });
    }
    let restart_required = panel.dirty.load(Ordering::SeqCst) || current_fp != startup;
    let object = view
        .as_object_mut()
        .context("settings view is not an object")?;
    object.insert("managed".into(), Value::Bool(panel.managed));
    object.insert("restart_required".into(), Value::Bool(restart_required));
    Ok(view)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairAction {
    code: Option<String>,
    action: String,
    control: Option<String>,
    request: Option<String>,
    remote:Option<crate::pairing::Remote>,
}

async fn pair(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let cmd: PairAction = parse_body(body)?;
    if BraidConfig::load(&panel.config_path)?.is_managed_network()
        && !matches!(cmd.action.as_str(), "cancel" | "deny")
    {
        return Err(ApiError::conflict("受管网络请通过成员管理批准设备"));
    }
    if cmd.action=="directory" {
        let catalog=std::env::var("BRAID_DERP_MAP").unwrap_or_else(|_|"https://tailcat.dev/derpmap.json".to_owned());
        let url=url::Url::parse(&catalog).map_err(|_|ApiError::bad("无效中继目录"))?;
        if url.scheme()!="https" || !url.username().is_empty() || url.password().is_some(){return Err(ApiError::bad("请使用 HTTPS 中继目录"));}
        return Ok(json!({"url":catalog}));
    }
    if matches!(cmd.action.as_str(),"previewJoin"|"join") {
        let code=cmd.code.as_deref().ok_or_else(||ApiError::bad("缺少邀请码"))?;
        let preview=crate::pairing::preview(&panel.config_path,code).map_err(|e|ApiError::bad(e.to_string()))?;
        if cmd.action=="previewJoin"{return Ok(json!({"preview":preview}));}
        let peer=crate::pairing::join(&panel.config_path,code,Some(engine.clone())).await.map_err(|e|ApiError::bad(e.to_string()))?;
        return Ok(json!({"peer":peer}));
    }
    let mut slot = panel.pairing.lock().await;
    if cmd.action == "start" {
        if slot.as_ref().is_some_and(|s| !s.expired() && s.decision.is_none()) {
            return Err(ApiError::conflict("上一次确认正在发送，请稍后再试"));
        }
        let addr=engine.direct_addr.ok_or_else(||ApiError::bad("请先启用 Direct"))?;
        let session=match cmd.remote{
            Some(remote)=>crate::pairing::Session::new(panel.config_path.clone(),addr,Some(remote)),
            None=>crate::pairing::Session::new(panel.config_path.clone(),addr,None),
        }
            .map_err(|e| ApiError::bad(e.to_string()))?;
        let result = json!({"code":session.code,"control":session.control,"until":session.until});
        *slot = Some(session);
        return Ok(result);
    }
    let session = slot.as_mut().filter(|s| Some(&s.control)==cmd.control.as_ref())
        .ok_or_else(|| ApiError::bad("邀请已失效，请重新生成"))?;
    let progress = session.progress.borrow().clone();
    if cmd.action == "poll" {
        return Ok(json!({"state":progress.state,"device":progress.pending}));
    }
    if cmd.action == "cancel" {
        if session.decision.is_some() { *slot = None; }
        return Ok(json!({"state":"cancelled"}));
    }
    if !matches!(cmd.action.as_str(), "approve" | "deny") || session.expired() {
        return Err(ApiError::bad("邀请不再有效"));
    }
    let pending = progress.pending.filter(|p| Some(&p.id)==cmd.request.as_ref())
        .ok_or_else(|| ApiError::bad("请求已变化，请重新核对"))?;
    let approve = cmd.action == "approve";
    // Deliver the decision first: a dead session or failed send must not leave the
    // mobile peer committed locally while the phone never receives approval.
    if !session.decision.as_ref().is_some_and(|decision| !decision.is_closed()) {
        return Err(ApiError::bad("配对会话已结束，请检查设备列表"));
    }
    let decision = session.decision.take().ok_or_else(|| ApiError::conflict("邀请已使用"))?;
    decision.send(approve).map_err(|_| ApiError::bad("配对会话已结束，请检查设备列表"))?;
    if approve {
        engine.accept_mobile(panel.config_path.clone(), pending.card,pending.remote).await.map_err(|e|ApiError::bad(e.to_string()))?;
        panel.record_hot_peer(&pending.name);
    }
    Ok(json!({"state": if approve {"sending"} else {"denied"}}))
}

fn invite(panel: &Panel) -> ApiResult<Value> {
    let config = BraidConfig::load(&panel.config_path)?;
    let identity = Identity::load(config.private_key_path(&panel.base))?;
    let public_key = identity.public_key_string();
    let direct = ticket::local_ticket_endpoints(&config);
    let ticket = Ticket::of(&config, public_key.clone(), direct.clone());
    Ok(json!({
        "ticket": ticket.encode(),
        "node": config.node,
        "overlay_ip": config.overlay.ip,
        "public_key": public_key,
        "direct": direct.iter().map(ToString::to_string).collect::<Vec<_>>(),
    }))
}

async fn events(engine: &EngineHandle, query: &str) -> ApiResult<Value> {
    let limit = match query_value(query, "limit") {
        None => DEFAULT_EVENT_LIMIT,
        Some(raw) => raw
            .parse::<usize>()
            .ok()
            .filter(|limit| (1..=MAX_EVENTS).contains(limit))
            .ok_or_else(|| ApiError::bad("limit must be between 1 and 500"))?,
    };
    let peer = query_value(query, "peer").filter(|peer| !peer.is_empty());
    let fetch = if peer.is_some() { MAX_EVENTS } else { limit };
    let mut events = engine.events(fetch).await?;
    if let Some(peer) = peer {
        // Filter before truncating so a quiet peer still fills the requested page.
        events.retain(|event| event.peer == peer);
        events.truncate(limit);
    }
    Ok(serde_json::to_value(events)?)
}

fn overlay(panel: &Panel, body: &[u8]) -> ApiResult<Value> {
    let edit: OverlayEdit = parse_body(body)?;
    BraidConfig::apply_overlay_edit(&panel.config_path, &edit)?;
    panel.mark_dirty();
    Ok(ok_json())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialRequest {
    #[serde(default)]
    activate: bool,
    driver: DriverKind,
    value: String,
}

fn credential(panel: &Panel, body: &[u8]) -> ApiResult<Value> {
    let request: CredentialRequest = parse_body(body)?;
    let value = request.value.trim();
    if value.is_empty() {
        return Err(ApiError::bad("credential is empty"));
    }
    if DriversConfig::credential_field(request.driver).is_none() {
        return Err(ApiError::bad(format!(
            "{} does not take a credential",
            request.driver
        )));
    }
    if !DriversConfig::available(request.driver) {
        return Err(ApiError::bad("channel unavailable in this build"));
    }
    let config = BraidConfig::load(&panel.config_path)?;
    let linked = config.drivers.credential_file(request.driver).is_some();
    let path = config.credential_path(&panel.base, request.driver)?;
    let parent = path.parent().context("missing credential directory")?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    writeln!(tmp, "{value}")?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|e| e.error)?;
    let activate =
        request.activate && matches!(request.driver, DriverKind::Tailscale | DriverKind::Netbird);
    if !linked || activate {
        let relative = format!("secrets/{}.key", request.driver);
        BraidConfig::link_credential(
            &panel.config_path,
            request.driver,
            (!linked).then_some(relative.as_str()),
            activate,
        )?;
    }
    panel.mark_dirty();
    Ok(ok_json())
}

fn driver(panel: &Panel, body: &[u8]) -> ApiResult<Value> {
    let edit: DriverEdit = parse_body(body)?;
    BraidConfig::apply_driver_edit(&panel.config_path, &edit)?;
    panel.mark_dirty();
    Ok(ok_json())
}

fn routing(panel: &Panel, body: &[u8]) -> ApiResult<Value> {
    let edit: RoutingEdit = parse_body(body)?;
    BraidConfig::apply_routing_edit(&panel.config_path, &edit)?;
    panel.mark_dirty();
    Ok(ok_json())
}

async fn exit_node(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let edit: ExitNodeEdit = parse_body(body)?;
    let _guard = panel.exit_node_edits.lock().await;
    let current = BraidConfig::load(&panel.config_path)?;
    let next = edit.apply(&current)?;
    if let Some(name) = &next.use_node {
        if next.mode == crate::config::ExitMode::Proxy && next.local_proxy_listen.is_none() {
            return Err(ApiError::bad("proxy mode requires a local listener"));
        }
        if edit.use_node.is_some() || edit.mode.is_some() {
            let status = engine.status().await?;
            exit_check::available(&status, name)?;
        }
    }
    let updated = BraidConfig::apply_exit_node_edit(&panel.config_path, &edit)?;
    match engine.update_exit_node(updated.exit_node).await {
        Ok(status) => Ok(json!({ "ok": true, "restart_required": false, "exit_node": status })),
        Err(error) => {
            BraidConfig::apply_exit_node_edit(&panel.config_path, &current.exit_node.into())?;
            Err(ApiError::internal(error))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketRequest {
    ticket: String,
}

async fn live_ticket_conflict(
    panel: &Panel,
    engine: &EngineHandle,
    config: &BraidConfig,
    incoming: &Ticket,
) -> ApiResult<Option<String>> {
    // Use the startup identity even if the operator replaced the key on disk.
    let key =
        crate::identity::parse_public_key(&incoming.public_key).map_err(ApiError::internal)?;
    if panel.startup["public_key"] == format_public_key(key.as_bytes()) {
        return Ok(Some("ticket uses this node's public key".into()));
    }
    let status = engine.status().await?;
    let Some(peer) = status.peers.get(&incoming.node) else {
        return Ok(None);
    };
    let live = peer.links.iter().map(|link| link.id.as_str());
    Ok(ticket::check_capacity(config, incoming, live)
        .err()
        .map(|err| err.to_string()))
}

async fn join(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let request: TicketRequest = parse_body(body)?;
    let incoming =
        Ticket::decode(&request.ticket).map_err(|error| ApiError::bad(error.to_string()))?;
    let config = BraidConfig::load(&panel.config_path)?;
    if config.is_managed_network() {
        return Err(ApiError::conflict("受管网络请通过成员管理批准设备"));
    }
    ticket::validate_local(&config, &incoming).map_err(|error| ApiError::bad(error.to_string()))?;
    ticket::check_conflict(&config, &incoming)
        .map_err(|error| ApiError::conflict(error.to_string()))?;
    if let Some(message) = live_ticket_conflict(panel, engine, &config, &incoming).await? {
        return Err(ApiError::conflict(message));
    }
    ticket::merge_peer(&panel.config_path, &incoming).map_err(ApiError::internal)?;
    let updated = BraidConfig::load(&panel.config_path)?;
    let peer_cfg = updated
        .peers
        .get(&incoming.node)
        .cloned()
        .ok_or_else(|| ApiError::internal("merged peer missing from config"))?;
    engine
        .hot_add_peer(incoming.node.clone(), peer_cfg)
        .await
        .map_err(ApiError::internal)?;
    panel.record_hot_peer(&incoming.node);
    Ok(json!({
        "ok": true,
        "restart_required": false,
        "hot_applied": true,
        "synced": panel.mesh.sync_peers,
        "peer": incoming.node,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeMetaRequest {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

async fn update_node_meta(
    panel: &Panel,
    engine: &EngineHandle,
    raw_name: &str,
    body: &[u8],
) -> ApiResult<Value> {
    let name = percent_decode(raw_name);
    let request: NodeMetaRequest = parse_body(body)?;
    crate::sync::normalize_meta(request.note.as_deref(), &request.tags)
        .map_err(|error| ApiError::bad(error.to_string()))?;
    let snapshot = engine
        .update_node_meta(name.clone(), request.note, request.tags)
        .await
        .map_err(|error| {
            let msg = error.to_string();
            if msg.contains("unknown node") {
                ApiError::not_found(msg)
            } else {
                ApiError::bad(msg)
            }
        })?;
    // Ensure config_path has the persisted metadata even if engine started without config_path.
    BraidConfig::apply_node_meta(
        &panel.config_path,
        &snapshot.node,
        snapshot.note.as_deref(),
        &snapshot.tags,
        snapshot.meta_updated_ms,
    )?;
    Ok(json!({
        "ok": true,
        "restart_required": false,
        "synced": panel.mesh.sync_metadata,
        "node": snapshot.node,
        "note": snapshot.note,
        "tags": snapshot.tags,
        "meta_updated_ms": snapshot.meta_updated_ms,
    }))
}

async fn preview(panel: &Panel, engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let request: TicketRequest = parse_body(body)?;
    let incoming =
        Ticket::decode(&request.ticket).map_err(|error| ApiError::bad(error.to_string()))?;
    let config = BraidConfig::load(&panel.config_path)?;
    let mut preview = ticket::preview(&config, &incoming);
    if preview.conflict.is_none() {
        preview.conflict = live_ticket_conflict(panel, engine, &config, &incoming).await?;
    }
    Ok(json!({
        "ticket": incoming,
        "already_exists": preview.already_exists,
        "conflict": preview.conflict,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PingRequest {
    peer: String,
    #[serde(default)]
    count: Option<usize>,
}

async fn ping(engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let request: PingRequest = parse_body(body)?;
    let count = request.count.unwrap_or(DEFAULT_PING_ROUNDS);
    if !(1..=MAX_PING_ROUNDS).contains(&count) {
        return Err(ApiError::bad("count must be between 1 and 20"));
    }
    let status = engine.status().await?;
    if !status.peers.contains_key(&request.peer) {
        return Err(ApiError::not_found(format!(
            "unknown peer {}",
            request.peer
        )));
    }
    let mut rounds = Vec::with_capacity(count);
    for _ in 0..count {
        rounds.push(engine.ping(&request.peer).await?);
    }
    Ok(json!({ "peer": request.peer, "rounds": rounds }))
}

fn update_peer(panel: &Panel, name: &str, body: &[u8]) -> ApiResult<Value> {
    let edit: PeerEdit = parse_body(body)?;
    BraidConfig::apply_peer_edit(&panel.config_path, name, &edit)?;
    panel.mark_dirty();
    Ok(ok_json())
}

fn delete_peer(panel: &Panel, name: &str) -> ApiResult<Value> {
    if !BraidConfig::remove_peer(&panel.config_path, name)? {
        return Err(ApiError::not_found(format!("unknown peer {name}")));
    }
    panel.mark_dirty();
    Ok(ok_json())
}

fn restart(panel: &Panel, engine: &EngineHandle) -> ApiResult<Value> {
    if !panel.managed {
        return Err(ApiError::conflict(
            "this node is not supervised; restart it yourself",
        ));
    }
    schedule_restart(engine);
    Ok(json!({ "ok": true }))
}

fn schedule_restart(engine: &EngineHandle) {
    let engine = engine.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Err(error) = engine.shutdown().await {
            tracing::warn!(%error, "engine shutdown for supervised restart failed");
        }
    });
}

fn parse_body<T: DeserializeOwned>(body: &[u8]) -> ApiResult<T> {
    serde_json::from_slice(body).map_err(ApiError::from)
}

fn ok_json() -> Value {
    json!({ "ok": true, "restart_required": true })
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_decode(value))
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 3 <= bytes.len() => {
                let decoded = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                if let Some(byte) = decoded {
                    output.push(byte);
                    index += 3;
                    continue;
                }
                output.push(b'%');
                index += 1;
            }
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

struct Request {
    method: String,
    target: String,
    body: Vec<u8>,
}

async fn read_request(
    stream: &mut TcpStream,
    token: Option<&[u8]>,
) -> std::result::Result<Request, ApiError> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| ApiError::bad(error.to_string()))?;
        if read == 0 {
            return Err(ApiError::bad(
                "connection closed before the request completed",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES {
            return Err(ApiError::bad("request too large"));
        }
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().ok_or_else(|| ApiError::bad("empty request"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let headers: Vec<(&str, &str)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim(), value.trim()))
        .collect();
    let path = target.split('?').next().unwrap_or(target.as_str());
    let is_api = path == "/api" || path.starts_with("/api/");

    if path.starts_with("/api/v1/") {
        readonly::validate_headers(&headers)?;
    }

    if is_api {
        if let Some(expected) = token {
            if !request_has_token(&headers, expected) {
                return Err(ApiError::unauthorized("missing or invalid Web UI token"));
            }
        }
    }

    // Every route, including reads, must be addressed to loopback so a DNS
    // rebinding attack cannot reach the panel through an attacker hostname.
    let host = header_value(&headers, "Host")
        .ok_or_else(|| ApiError::bad("missing Host header"))?;
    if !loopback_authority(host) {
        return Err(ApiError::bad(
            "web panel only accepts loopback Host headers",
        ));
    }

    let length = header_value(&headers, "Content-Length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_REQUEST_BYTES {
        return Err(ApiError::bad("request body too large"));
    }

    if is_api {
        if header_value(&headers, "Origin").is_some_and(|origin| {
            !origin_authority(origin)
                .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
        }) {
            return Err(ApiError::bad("cross-origin API request refused"));
        }
        if header_value(&headers, "Sec-Fetch-Site")
            .is_some_and(|site| site.eq_ignore_ascii_case("cross-site"))
        {
            return Err(ApiError::bad("cross-site API request refused"));
        }
        let mutating = matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");
        let always_json = method == "POST"
            && (matches!(
                path,
                "/api/card"
                    | "/api/membership"
                    | "/api/pair"
                    | "/api/join"
                    | "/api/exit-node"
                    | "/api/credential"
                    | "/api/logs/debug"
                    | "/api/driver"
                    | "/api/overlay"
                    | "/api/routing"
            ) || path.starts_with("/api/updates/"));
        if mutating && (length > 0 || always_json) {
            let is_json = header_value(&headers, "Content-Type")
                .is_some_and(is_json_content_type);
            if !is_json {
                return Err(ApiError::bad(
                    "mutating API requests require Content-Type: application/json",
                ));
            }
        }
    }

    let mut body = buffer[head_end..].to_vec();
    while body.len() < length {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| ApiError::bad(error.to_string()))?;
        if read == 0 {
            return Err(ApiError::bad(
                "connection closed before the body completed",
            ));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);
    Ok(Request {
        method,
        target,
        body,
    })
}

fn header_value<'a>(headers: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| *value)
}

fn origin_authority(origin: &str) -> Option<&str> {
    let (scheme, authority) = origin.split_once("://")?;
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        .then_some(authority)
}

fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn request_has_token(headers: &[(&str, &str)], expected: &[u8]) -> bool {
    if let Some(authorization) = header_value(headers, "Authorization") {
        let authorization = authorization.trim();
        if let Some((scheme, candidate)) = authorization.split_once(|c: char| c.is_whitespace())
        {
            if scheme.eq_ignore_ascii_case("bearer")
                && constant_time_eq(candidate.trim().as_bytes(), expected)
            {
                return true;
            }
        }
    }
    header_value(headers, "X-Braid-Token")
        .is_some_and(|candidate| constant_time_eq(candidate.trim().as_bytes(), expected))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in left.iter().zip(right) {
        diff |= left ^ right;
    }
    diff == 0
}

// The panel's browser-visible port can differ when reached through a local SSH forward.
fn loopback_authority(value: &str) -> bool {
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return addr.ip().is_loopback();
    }
    let literal = value
        .strip_prefix('[')
        .and_then(|ip| ip.strip_suffix(']'))
        .unwrap_or(value);
    if let Ok(ip) = literal.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    match value.split_once(':') {
        Some((name, port)) => name.eq_ignore_ascii_case("localhost") && port.parse::<u16>().is_ok(),
        None => value.eq_ignore_ascii_case("localhost"),
    }
}

fn json_reply<T: Serialize>(value: &T) -> Vec<u8> {
    match serde_json::to_vec(value) {
        Ok(body) => reply("application/json", &body),
        Err(error) => ApiError::internal(error).response(),
    }
}

fn reply(content_type: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

/// Open the panel in the user's browser; failure is reported, never fatal.
pub fn open_browser(addr: SocketAddr) -> Result<()> {
    let url = format!("http://{addr}/");
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(&url)
        .spawn()
        .with_context(|| format!("open {url}"))?;
    Ok(())
}
