//! Explicit checks only. Passive status polling never probes the Internet.
use super::{parse_body, ApiError, ApiResult};
use crate::config::ExitMode;
use crate::engine::{EngineHandle, EngineStatus};
use crate::exit_diagnostics::{route_matches, system_proxies};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    peer: String,
    mode: ExitMode,
}

pub(super) fn available(status: &EngineStatus, name: &str) -> ApiResult<()> {
    let Some(peer) = status.peers.get(name) else {
        return Err(ApiError::bad(format!("unknown exit node {name}")));
    };
    if !peer.can_exit {
        return Err(ApiError::bad(format!(
            "node {name} is not advertising exit node capability"
        )));
    }
    if peer.session_ids.is_none() || !peer.links.iter().any(|l| l.primary && l.state.is_up()) {
        return Err(ApiError::bad(format!("exit node {name} is offline")));
    }
    Ok(())
}

// Use the bound listener and a fixed CONNECT target. No URL or port is accepted
// from the caller. Success means the exit established TCP, not that system
// applications use the proxy, nor that TLS or an HTTP request succeeded.
async fn probe(bound: SocketAddr) -> &'static str {
    if !bound.ip().is_loopback() {
        return "unavailable";
    }
    let attempt = async {
        let mut stream = TcpStream::connect(bound).await?;
        stream
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await?;
        let mut status = [0_u8; 13];
        stream.read_exact(&mut status).await?;
        Ok::<_, std::io::Error>(matches!(&status, b"HTTP/1.1 200 " | b"HTTP/1.0 200 "))
    };
    match tokio::time::timeout(Duration::from_secs(8), attempt).await {
        Ok(Ok(true)) => "connected",
        Ok(Ok(false)) => "rejected",
        Ok(Err(_)) => "unavailable",
        Err(_) => "timeout",
    }
}

pub(super) async fn check(engine: &EngineHandle, body: &[u8]) -> ApiResult<Value> {
    let request: Check = parse_body(body)?;
    let status = engine.status().await?;
    let exit = &status.exit_node;
    if exit.config.use_node.as_deref() != Some(&request.peer) || request.mode != exit.config.mode {
        return Err(ApiError::conflict("the exit selection changed"));
    }
    available(&status, &request.peer)?;
    let result = match request.mode {
        ExitMode::Proxy => {
            let bound = exit
                .local_proxy_bound
                .filter(|_| exit.proxy_active && exit.proxy_error.is_none())
                .ok_or_else(|| ApiError::bad("local exit proxy is unavailable"))?;
            let (system, outcome) = tokio::join!(system_proxies(bound), probe(bound));
            json!({"mode":"proxy","system":system,"outcome":outcome,"bound":bound})
        }
        ExitMode::Tun => {
            let tun = exit
                .tun_name
                .as_deref()
                .filter(|_| exit.os_route_active)
                .ok_or_else(|| ApiError::bad("system IPv4 route is not installed"))?;
            json!({"mode":"tun","route_matches":route_matches(tun).await})
        }
    };
    // Do not delay a disconnect while waiting for the network.
    let latest = engine.status().await?;
    let now = &latest.exit_node;
    if now.config != exit.config
        || now.local_proxy_bound != exit.local_proxy_bound
        || now.proxy_active != exit.proxy_active
        || now.os_route_active != exit.os_route_active
        || latest.peers.get(&request.peer).and_then(|p| p.session_ids)
            != status.peers[&request.peer].session_ids
    {
        return Err(ApiError::conflict("exit changed during check"));
    }
    available(&latest, &request.peer)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn fixed_connect_probe_distinguishes_tunnel_and_error_replies() {
        for (line, expected) in [
            ("HTTP/1.1 200 Connection Established", "connected"),
            ("HTTP/1.1 502 Bad Gateway", "rejected"),
            ("not HTTP", "unavailable"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let expected = b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n";
                let mut buf = vec![0; expected.len()];
                stream.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, expected);
                stream
                    .write_all(format!("{line}\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
            });
            assert_eq!(probe(addr).await, expected);
            server.await.unwrap();
        }
    }
}
