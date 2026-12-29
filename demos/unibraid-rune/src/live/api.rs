//! Minimal client for Braid's fixed loopback HTTP/1.1, Content-Length JSON responses.
//! No proxies, redirects, credentials, configuration reads or arbitrary endpoints.
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
pub struct Status {
    pub node: String,
    pub overlay_ip: Ipv4Addr,
    pub exit_node: Option<Exit>,
    pub peers: BTreeMap<String, Peer>,
}
#[derive(Deserialize)]
pub struct Exit {
    pub tun_name: Option<String>,
}
#[derive(Deserialize)]
pub struct Peer {
    pub ip: Ipv4Addr,
    pub note: Option<String>,
    pub session_ids: Option<[u32; 2]>,
    pub links: Vec<Link>,
}
#[derive(Deserialize)]
pub struct Link {
    pub id: String,
    pub state: String,
    pub rtt_ms: Option<f64>,
    pub loss_rate: Option<f64>,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub backup: bool,
}
impl Link {
    pub fn up(&self) -> bool {
        self.state == "up"
    }
    pub fn asleep(&self) -> bool {
        matches!(self.state.as_str(), "sleeping" | "asleep")
    }
    pub fn driver(&self) -> &str {
        self.id.split('/').next().unwrap_or("")
    }
    pub fn rtt(&self) -> String {
        self.rtt_ms
            .filter(|v| self.up() && *v >= 0.)
            .map(|v| format!("{v:.1} ms"))
            .unwrap_or_else(|| "—".into())
    }
    pub fn loss(&self) -> String {
        self.loss_rate
            .filter(|v| self.up() && (0.0..=1.0).contains(v))
            .map(|v| format!("{:.1}%", v * 100.))
            .unwrap_or_else(|| "—".into())
    }
}
impl Peer {
    pub fn primary(&self) -> Option<&Link> {
        self.links.iter().find(|l| l.primary && l.up())
    }
    pub fn backup(&self) -> Option<&Link> {
        self.links.iter().find(|l| l.backup && !l.primary && l.up())
    }
    pub fn reachable(&self) -> bool {
        self.primary().is_some() && self.session_ids.is_some()
    }
}
#[derive(Deserialize)]
pub struct Event {
    pub peer: String,
    pub timestamp: u64,
    pub old_link: Option<String>,
    pub new_link: Option<String>,
    pub reason: String,
}
#[derive(Deserialize)]
pub struct Report {
    pub peer: String,
    pub rounds: Vec<Round>,
}
#[derive(Deserialize)]
pub struct Round {
    pub links: BTreeMap<String, Option<f64>>,
    pub fused_ms: Option<f64>,
    #[serde(default)]
    pub skipped: BTreeMap<String, String>,
}
impl Report {
    // Missing measurements and explicit skips are not timeouts. Zero is a valid RTT.
    pub fn summary(&self, id: &str) -> String {
        let (mut sent, mut replies, mut skipped) = (0, 0, 0);
        for r in &self.rounds {
            if r.skipped.contains_key(id) {
                skipped += 1;
                continue;
            }
            let v = if id == "fused" {
                if r.fused_ms.is_none() && !r.links.keys().any(|k| !r.skipped.contains_key(k)) {
                    continue;
                }
                r.fused_ms
            } else if let Some(v) = r.links.get(id) {
                *v
            } else {
                continue;
            };
            sent += 1;
            if v.is_some_and(|value| value >= 0.) {
                replies += 1;
            }
        }
        match (sent, skipped) {
            (0, 0) => "无数据".into(),
            (0, _) => "已跳过".into(),
            (_, 0) => format!("{replies} / {sent}"),
            _ => format!("{replies}/{sent} · 跳过 {skipped}"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Client(pub u16);
const RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
const INVALID: &str = "本机面板响应格式不兼容";
const UNAVAILABLE: &str = "无法连接本机面板";
const TIMEOUT: &str = "本机面板请求超时";
impl Client {
    pub fn status(self) -> Result<Status> {
        self.request("/api/status", None)
    }
    pub fn events(self) -> Result<Vec<Event>> {
        self.request("/api/events?limit=100", None)
    }
    pub fn ping(self, name: &str) -> Result<Report> {
        let report: Report = self.request(
            "/api/ping",
            Some(serde_json::json!({"peer":name,"count":3}).to_string()),
        )?;
        if report.peer != name {
            return Err(INVALID);
        }
        Ok(report)
    }
    fn request<T: DeserializeOwned>(self, path: &str, body: Option<String>) -> Result<T> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.0));
        let deadline = Instant::now() + Duration::from_secs(if body.is_some() { 15 } else { 2 });
        let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(650))
            .map_err(|_| UNAVAILABLE)?;
        sock.set_write_timeout(Some(Duration::from_millis(650)))
            .map_err(|_| UNAVAILABLE)?;
        let method = if body.is_some() { "POST" } else { "GET" };
        let body = body.unwrap_or_default();
        write!(sock,"{method} {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).map_err(|_|UNAVAILABLE)?;
        let mut raw = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(TIMEOUT)?;
            sock.set_read_timeout(Some(remaining))
                .map_err(|_| TIMEOUT)?;
            let n = sock.read(&mut chunk).map_err(|_| TIMEOUT)?;
            if n == 0 {
                break;
            }
            if raw.len() + n > RESPONSE_LIMIT {
                return Err("本机面板响应过大");
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        parse_response(&raw)
    }
}
fn parse_response<T: DeserializeOwned>(raw: &[u8]) -> Result<T> {
    let end = raw
        .windows(4)
        .position(|b| b == b"\r\n\r\n")
        .ok_or(INVALID)?;
    let mut lines = std::str::from_utf8(&raw[..end])
        .map_err(|_| INVALID)?
        .split("\r\n");
    let mut status = lines.next().ok_or(INVALID)?.split_whitespace();
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/1.0")) || status.next() != Some("200") {
        return Err("面板拒绝请求或不支持该接口");
    }
    let mut length = None;
    let mut json = false;
    for header in lines {
        let (key, value) = header.split_once(':').ok_or(INVALID)?;
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(INVALID);
            }
            length = Some(value.trim().parse::<usize>().map_err(|_| INVALID)?);
        } else if key.eq_ignore_ascii_case("content-type") {
            json = value
                .split(';')
                .next()
                .is_some_and(|ty| ty.trim().eq_ignore_ascii_case("application/json"));
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(INVALID);
        }
    }
    let body = &raw[end + 4..];
    if length != Some(body.len()) || !json {
        return Err(INVALID);
    }
    serde_json::from_slice(body).map_err(|_| INVALID)
}
