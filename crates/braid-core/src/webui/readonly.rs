//! Independent, opt-in loopback API. No panel/config handle or control routes.
use super::{
    finish, header_value, json_reply, read_request, ApiError, ApiResult, Request,
    DEFAULT_EVENT_LIMIT, MAX_CONNECTIONS, REQUEST_TIMEOUT,
};
use crate::{
    config::DriverKind,
    engine::EngineHandle,
    lazy::DriverLifecycle,
    link_router::{LinkState, SwitchReason},
};
use anyhow::{ensure, Result};
use std::net::SocketAddr;
use tokio::{
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{timeout, Duration},
};

#[path = "../../../../sdk/src/client.rs"]
mod client;
pub use client::*;

fn http_builder() -> reqwest::ClientBuilder {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::Client::builder()
}

fn lifecycle(state: DriverLifecycle) -> String {
    use DriverLifecycle::*;
    match state {
        Disabled => "disabled",
        Sleeping => "sleeping",
        Starting => "starting",
        Running => "running",
        Stopping => "stopping",
    }
    .into()
}
fn path_state(state: LinkState) -> String {
    use LinkState::*;
    match state {
        Idle => "idle",
        Handshaking => "handshaking",
        Up { .. } => "up",
        Suspect => "suspect",
        Down => "down",
        Sleeping => "sleeping",
    }
    .into()
}
fn reason(value: SwitchReason) -> String {
    use SwitchReason::*;
    match value {
        LinkAvailable => "link_available",
        BetterCost => "better_cost",
        ProbeTimeout => "probe_timeout",
        SidecarOffline => "sidecar_offline",
        SidecarSleeping => "sidecar_sleeping",
    }
    .into()
}
// A link ID can contain an IP, port, or provider URL. Never forward the suffix.
fn channel(id: &str) -> Option<String> {
    use DriverKind::*;
    let prefix = id.split('/').next()?;
    [Direct, Tailscale, Netbird, Zerotier, Easytier, Vnt]
        .into_iter()
        .find(|kind| kind.as_str() == prefix)
        .map(|kind| kind.to_string())
}

pub(super) fn validate_headers(headers: &[(&str, &str)]) -> ApiResult<()> {
    for key in ["Host", "Origin", "Sec-Fetch-Site", "Content-Length"] {
        if headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .count()
            > 1
        {
            return Err(ApiError::bad("duplicate request header"));
        }
    }
    if header_value(headers, "Origin").is_some_and(|s| !s.starts_with("http://"))
        || header_value(headers, "Sec-Fetch-Site")
            .is_some_and(|s| !matches!(s, "none" | "same-origin"))
    {
        return Err(ApiError::bad("same-origin requests only"));
    }
    if header_value(headers, "Transfer-Encoding").is_some()
        || header_value(headers, "Content-Length").is_some_and(|s| s != "0")
    {
        return Err(ApiError::bad("request body not supported"));
    }
    Ok(())
}

fn unavailable(_: anyhow::Error) -> ApiError {
    ApiError::internal("engine unavailable")
}

async fn route(req: Request, engine: &EngineHandle) -> ApiResult<Vec<u8>> {
    if req.method != "GET" {
        return Err(ApiError::method_not_allowed("GET"));
    }
    let (path, query) = req
        .target
        .split_once('?')
        .map_or((req.target.as_str(), None), |(p, q)| (p, Some(q)));
    if query.is_some() && path != "/api/v1/events" {
        return Err(ApiError::bad("unexpected query"));
    }
    match path {
        "/api/v1/status" => {
            let s = engine.status().await.map_err(unavailable)?;
            Ok(json_reply(&Status {
                overlay_ip: s.overlay_ip,
                devices: s.peers.len(),
                reachable: s
                    .peers
                    .values()
                    .filter(|peer| peer.links.iter().any(|l| l.state.is_up()))
                    .count(),
            }))
        }
        "/api/v1/devices" => {
            let s = engine.status().await.map_err(unavailable)?;
            Ok(json_reply(
                &s.peers
                    .into_values()
                    .map(|p| Device {
                        overlay_ip: p.ip,
                        paths: p
                            .links
                            .into_iter()
                            .map(|l| Path {
                                channel: channel(&l.id),
                                state: path_state(l.state),
                                primary: l.primary,
                                backup: l.backup,
                                rtt_ms: l.rtt_ms,
                                loss_rate: l.loss_rate,
                            })
                            .collect(),
                    })
                    .collect::<Vec<_>>(),
            ))
        }
        "/api/v1/channels" => {
            let components = engine.components().await.map_err(unavailable)?;
            Ok(json_reply(
                &components
                    .into_iter()
                    .map(|c| Channel {
                        driver: c.driver.to_string(),
                        state: lifecycle(c.state),
                        online: c.online,
                    })
                    .collect::<Vec<_>>(),
            ))
        }
        "/api/v1/events" => {
            let limit = match query {
                None => DEFAULT_EVENT_LIMIT,
                Some(q) => q
                    .strip_prefix("limit=")
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|n| (1..=MAX_EVENTS).contains(n))
                    .ok_or_else(|| ApiError::bad("expected limit=1..256"))?,
            };
            let events = engine.events(limit).await.map_err(unavailable)?;
            let s = engine.status().await.map_err(unavailable)?;
            Ok(json_reply(
                &events
                    .into_iter()
                    .map(|e| Event {
                        timestamp_ms: e.timestamp,
                        overlay_ip: s.peers.get(&e.peer).map(|p| p.ip),
                        from: e.old_link.as_deref().and_then(channel),
                        to: e.new_link.as_deref().and_then(channel),
                        reason: reason(e.reason),
                        route_gap_ms: e.route_gap_ms,
                    })
                    .collect::<Vec<_>>(),
            ))
        }
        _ => Err(ApiError::not_found("unknown read-only endpoint")),
    }
}

async fn respond(mut stream: TcpStream, engine: EngineHandle) {
    let response = timeout(REQUEST_TIMEOUT, async {
        let req = read_request(&mut stream, None).await?;
        route(req, &engine).await
    })
    .await;
    let bytes = match response {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => err.response(),
        Err(_) => ApiError::bad("request timed out").response(),
    };
    let _ = finish(&mut stream, bytes).await;
}

/// Dropping the server also cancels in-flight connections.
pub struct Server {
    addr: SocketAddr,
    task: JoinHandle<()>,
}
impl Server {
    pub async fn start(addr: SocketAddr, engine: EngineHandle) -> Result<Self> {
        ensure!(addr.ip().is_loopback(), "read-only API requires loopback");
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = clients.join_next(), if !clients.is_empty() => {},
                    result = listener.accept() => match result {
                        Ok((stream, peer)) if peer.ip().is_loopback() && clients.len() < MAX_CONNECTIONS => {
                            clients.spawn(respond(stream, engine.clone()));
                        }
                        Ok(_) => {},
                        Err(error) => {
                            tracing::warn!(%error, "read-only API accept failed");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        });
        Ok(Self { addr, task })
    }
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
