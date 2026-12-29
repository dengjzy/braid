use crate::{management::Identity, wire::Config};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::Signer;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

pub type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
pub fn hash(key: &str) -> [u8; 36] {
    let mut out = [0; 36];
    out[..4].copy_from_slice(b"sha-");
    out[4..].copy_from_slice(&Sha256::digest(key.as_bytes()));
    out
}
fn auth(id: &Identity, config: &Config, host: &str) -> Result<Vec<u8>> {
    let relay = config.relay.as_ref().context("no relay")?;
    let mut msg = vec![1, 6, 0x21, 0x12, 0xa4, 0x42];
    msg.extend(hash(&id.public));
    if config.auth.is_empty() {
        if !relay.signature.is_empty() {
            let sig = B64.decode(&relay.signature)?;
            ensure!(sig.len() == 32, "invalid relay signature");
            msg.push(1);
            msg.extend(sig);
            msg.extend(relay.payload.as_bytes());
        }
    } else {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_be_bytes();
        msg[0] = 2;
        msg.extend(u16::try_from(config.auth.len())?.to_be_bytes());
        msg.extend(&config.auth);
        let mut proof = b"netbird-peer-auth-proof-v1".to_vec();
        proof.push(1);
        proof.extend(&msg[42..]);
        proof.extend(ts);
        proof.push(u8::try_from(host.len())?);
        proof.extend(host.as_bytes());
        msg.push(1);
        msg.extend(((72 + host.len()) as u16).to_be_bytes());
        msg.extend(ts);
        msg.extend(id.auth.sign(&proof).to_bytes());
        msg.extend(host.as_bytes());
    }
    ensure!(msg.len() <= 8192, "relay token too large");
    Ok(msg)
}
async fn dial(url: &str, config: &Config, id: &Identity) -> Result<(Socket, u8, String)> {
    let uri: tonic::codegen::http::Uri = url.parse()?;
    let host = uri.host().context("missing relay host")?;
    let scheme = match uri.scheme_str() {
        Some("rels") => "wss",
        Some("rel") if host == "127.0.0.1" => "ws",
        _ => anyhow::bail!("secure relay required"),
    };
    let authority = uri.authority().context("invalid relay address")?;
    let (mut ws, _) = connect_async(format!("{scheme}://{authority}/relay")).await?;
    let request = auth(id, config, host)?;
    let version = request[0];
    ws.send(Message::Binary(request.into())).await?;
    let reply = ws.next().await.context("no relay response")??.into_data();
    ensure!(
        reply.len() > 2 && reply[1] == 7 && reply[0] > 0 && reply[0] <= version,
        "invalid relay response"
    );
    let addr = if reply[0] == 1 {
        &reply[2..]
    } else {
        ensure!(reply.len() >= 4, "bad relay address");
        let n = u16::from_be_bytes([reply[2], reply[3]]) as usize;
        reply.get(4..4 + n).context("short relay address")?
    };
    Ok((ws, reply[0], std::str::from_utf8(addr)?.to_owned()))
}
pub async fn connect(config: &Config, id: &Identity) -> Result<(Socket, u8, String)> {
    for addr in config
        .relay
        .as_ref()
        .context("management did not advertise a relay")?
        .urls
        .iter()
        .take(4)
    {
        if let Ok(Ok(connection)) =
            tokio::time::timeout(Duration::from_secs(8), dial(addr, config, id)).await
        {
            return Ok(connection);
        }
    }
    anyhow::bail!("no available NetBird relay")
}
pub async fn send(ws: &mut Socket, version: u8, peer: &[u8; 36], packet: &[u8]) -> Result<()> {
    let mut msg = Vec::with_capacity(38 + packet.len());
    msg.extend([version, 3]);
    msg.extend(peer);
    msg.extend(packet);
    tokio::time::timeout(Duration::from_secs(5), ws.send(Message::Binary(msg.into()))).await??;
    Ok(())
}
