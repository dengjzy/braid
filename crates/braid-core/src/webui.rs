//! Loopback read-only web panel for a running node.

use crate::config::{BraidConfig, DriverKind};
use crate::engine::EngineHandle;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const PAGE: &str = include_str!("webui_page.html");
const MAX_REQUEST_BYTES: usize = 8192;

pub struct WebUi {
    task: JoinHandle<()>,
    addr: SocketAddr,
}

impl WebUi {
    /// Bind a loopback panel. Every endpoint is read-only.
    pub async fn start(
        addr: SocketAddr,
        engine: EngineHandle,
        config: &BraidConfig,
        base: &Path,
    ) -> Result<Self> {
        anyhow::ensure!(addr.ip().is_loopback(), "web panel must bind loopback");
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind web panel {addr}"))?;
        let addr = listener.local_addr()?;
        let view = SettingsView::build(config, base)?;
        let task = tokio::spawn(serve(listener, engine, view));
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
    overlay: OverlayView,
    drivers: Vec<DriverView>,
    peers: Vec<PeerView>,
    routing: RoutingView,
    paths: PathsView,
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
    enabled: bool,
    listen_port: Option<u16>,
    listen: Option<String>,
    binary: String,
    credentials: Vec<CredentialView>,
    options: Map<String, Value>,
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
    fn build(config: &BraidConfig, base: &Path) -> Result<Self> {
        let drivers = config.drivers.sidecars();
        let mut views = vec![DriverView {
            driver: DriverKind::Direct,
            enabled: config.drivers.direct.enabled,
            listen_port: None,
            listen: Some(config.drivers.direct.listen.to_string()),
            binary: "built in".into(),
            credentials: Vec::new(),
            options: Map::new(),
        }];
        for (driver, options) in drivers {
            views.push(DriverView {
                driver,
                enabled: options.enabled,
                listen_port: Some(options.listen_port),
                listen: None,
                binary: resolve_binary(base, options.binary.as_deref(), driver),
                credentials: credentials_of(config, driver, &options.driver_config),
                options: redact(&options.driver_config),
            });
        }
        Ok(Self {
            node: config.node.clone(),
            overlay: OverlayView {
                cidr: config.overlay.cidr.to_string(),
                ip: config.overlay.ip.to_string(),
                mtu: config.overlay.mtu,
                hosts_sync: config.overlay.hosts_sync,
                split_dns: config.overlay.split_dns,
            },
            drivers: views,
            peers: config
                .peers
                .iter()
                .map(|(name, peer)| PeerView {
                    name: name.clone(),
                    ip: peer.ip.to_string(),
                    public_key: format_public_key(&peer.pubkey.to_bytes()),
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
            paths: PathsView {
                config: base.join("braid.yaml").display().to_string(),
                identity: config.private_key_path(base).display().to_string(),
                state: base.join("state").display().to_string(),
                socks: base.join("sock").display().to_string(),
            },
        })
    }
}

fn resolve_binary(base: &Path, configured: Option<&Path>, driver: DriverKind) -> String {
    match configured {
        Some(path) => base.join(path).display().to_string(),
        None => base
            .join("bin")
            .join(driver.binary_name())
            .display()
            .to_string(),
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

async fn serve(listener: TcpListener, engine: EngineHandle, view: SettingsView) {
    let view = match serde_json::to_value(&view) {
        Ok(view) => view,
        Err(error) => {
            tracing::error!(%error, "web panel settings view");
            return;
        }
    };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let engine = engine.clone();
        let view = view.clone();
        tokio::spawn(async move {
            if let Err(error) = respond(stream, engine, &view).await {
                tracing::debug!(%error, "web panel request failed");
            }
        });
    }
}

async fn respond(mut stream: TcpStream, engine: EngineHandle, config: &Value) -> Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        anyhow::ensure!(buffer.len() <= MAX_REQUEST_BYTES, "request too large");
    }
    let request = String::from_utf8_lossy(&buffer);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let response = match path {
        "/" | "/index.html" => reply("text/html; charset=utf-8", PAGE.as_bytes()),
        "/api/status" => match engine.status().await {
            Ok(status) => json_reply(&status),
            Err(error) => json_error(&error),
        },
        "/api/events" => {
            let limit = parse_limit(query).unwrap_or(50);
            match engine.events(limit).await {
                Ok(events) => json_reply(&events),
                Err(error) => json_error(&error),
            }
        }
        "/api/components" => match engine.components().await {
            Ok(components) => json_reply(&components),
            Err(error) => json_error(&error),
        },
        "/api/config" => json_reply(config),
        _ => not_found(),
    };
    stream.write_all(&response).await?;
    stream.flush().await?;
    Ok(())
}

fn parse_limit(query: &str) -> Option<usize> {
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("limit="))?;
    value
        .parse()
        .ok()
        .filter(|limit| *limit > 0 && *limit <= 500)
}

fn json_reply<T: Serialize>(value: &T) -> Vec<u8> {
    match serde_json::to_vec(value) {
        Ok(body) => reply("application/json", &body),
        Err(error) => json_error(&anyhow::Error::from(error)),
    }
}

fn json_error(error: &anyhow::Error) -> Vec<u8> {
    let body = json!({ "error": error.to_string() }).to_string();
    let head = format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body.as_bytes()].concat()
}

fn not_found() -> Vec<u8> {
    reply("text/plain; charset=utf-8", b"not found")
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
