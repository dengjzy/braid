use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddr};
pub(super) const MAX_EVENTS: usize = 256;

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub overlay_ip: Ipv4Addr,
    pub devices: usize,
    pub reachable: usize,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Device {
    pub overlay_ip: Ipv4Addr,
    pub paths: Vec<Path>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Path {
    pub channel: Option<String>,
    pub state: String,
    pub primary: bool,
    pub backup: bool,
    pub rtt_ms: Option<f64>,
    pub loss_rate: f64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Channel {
    pub driver: String,
    pub state: String,
    pub online: bool,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Event {
    pub timestamp_ms: u64,
    pub overlay_ip: Option<Ipv4Addr>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub reason: String,
    pub route_gap_ms: Option<u64>,
}

/// Typed Rust client. Never use system proxies or follow redirects.
#[derive(Clone)]
pub struct Client {
    addr: SocketAddr,
    http: reqwest::Client,
}
impl Client {
    pub fn new(addr: SocketAddr) -> Result<Self> {
        ensure!(addr.ip().is_loopback(), "read-only API requires loopback");
        let http = super::http_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(Self { addr, http })
    }
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let mut response = self
            .http
            .get(format!("http://{}/api/v1/{path}", self.addr))
            .send()
            .await?;
        ensure!(
            response.status() == reqwest::StatusCode::OK,
            "API returned {}",
            response.status()
        );
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len() + chunk.len() <= 8 * 1024 * 1024,
                "API response too large"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&body)?)
    }
    pub async fn status(&self) -> Result<Status> {
        self.get("status").await
    }
    pub async fn devices(&self) -> Result<Vec<Device>> {
        self.get("devices").await
    }
    pub async fn channels(&self) -> Result<Vec<Channel>> {
        self.get("channels").await
    }
    pub async fn events(&self, limit: usize) -> Result<Vec<Event>> {
        ensure!((1..=MAX_EVENTS).contains(&limit), "expected limit=1..256");
        self.get(&format!("events?limit={limit}")).await
    }
}
