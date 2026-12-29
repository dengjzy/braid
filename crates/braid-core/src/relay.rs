//! Bounded TCP rendezvous. The server sees only capabilities and ciphertext.
use anyhow::{ensure, Result};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Semaphore},
    time::timeout,
};
pub type Key = [u8; 32];
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn tag(k: &Key, b: &[u8]) -> Hmac<Sha256> {
    let mut h = Hmac::<Sha256>::new_from_slice(k).expect("fixed key");
    h.update(b);
    h
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Grant {
    pub server: SocketAddr,
    id: [u8; 16],
    pub until: u64,
    key: Key,
}
impl Grant {
    pub fn issue(server: SocketAddr, master: &Key, until: u64) -> Self {
        let mut g = Self {
            server,
            id: rand::random(),
            until,
            key: [0; 32],
        };
        g.key = g.derive(master);
        g
    }
    fn derive(&self, master: &Key) -> Key {
        let mut h = tag(master, b"braid-relay-v1");
        h.update(&self.id);
        h.update(&self.until.to_be_bytes());
        h.finalize().into_bytes().into()
    }
    pub async fn connect(&self, side: u8) -> Result<TcpStream> {
        let mut s = TcpStream::connect(self.server).await?;
        s.set_nodelay(true)?;
        let mut c = [0; 33];
        s.read_exact(&mut c[..32]).await?;
        c[32] = side;
        s.write_all(&self.id).await?;
        s.write_u64(self.until).await?;
        s.write_all(&[side]).await?;
        s.write_all(&tag(&self.key, &c).finalize().into_bytes())
            .await?;
        ensure!(s.read_u8().await? == 1, "relay unavailable");
        Ok(s)
    }
}
#[derive(Serialize, Deserialize)]
pub struct Route {
    pub peer: String,
    pub grant: Grant,
    pub side: u8,
}
async fn accept(mut s: TcpStream, key: Key) -> Result<([u8; 16], u8, u64, TcpStream)> {
    s.set_nodelay(true)?;
    let mut c: [u8; 33] = [0; 33];
    let nonce: Key = rand::random();
    c[..32].copy_from_slice(&nonce);
    s.write_all(&nonce).await?;
    let mut id = [0; 16];
    s.read_exact(&mut id).await?;
    let until = s.read_u64().await?;
    ensure!(until == 0 || now() < until, "expired");
    let side = s.read_u8().await?;
    ensure!(side <= 1, "invalid side");
    c[32] = side;
    let mut proof = [0; 32];
    s.read_exact(&mut proof).await?;
    let g = Grant {
        server: s.local_addr()?,
        id,
        until,
        key: [0; 32],
    };
    tag(&g.derive(&key), &c)
        .verify_slice(&proof)
        .map_err(|_| anyhow::anyhow!("bad grant"))?;
    Ok((id, side, until, s))
}
type Waiter = (u64, TcpStream, tokio::sync::OwnedSemaphorePermit);
type Ready = (
    TcpStream,
    TcpStream,
    tokio::sync::OwnedSemaphorePermit,
    tokio::sync::OwnedSemaphorePermit,
    u64,
);
const RELAY_LIMIT: usize = 128;
const PREAUTH_LIMIT: usize = 256;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WAIT_EXPIRY: u64 = 35;
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_SESSION: Duration = Duration::from_secs(60 * 60);

fn admit(
    waiting: &mut HashMap<([u8; 16], u8), Waiter>,
    now: u64,
    id: [u8; 16],
    side: u8,
    until: u64,
    stream: TcpStream,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Option<Ready> {
    if let Some((expires, peer, other)) = waiting.remove(&(id, 1 - side)) {
        if expires > now {
            return Some((stream, peer, slot, other, until));
        }
        drop((peer, other));
    }
    let expires = if until == 0 { now + WAIT_EXPIRY } else { until };
    waiting.insert((id, side), (expires, stream, slot));
    None
}

async fn pump<R, W>(
    mut read: R,
    mut write: W,
    last: Arc<std::sync::atomic::AtomicU64>,
    epoch: std::time::Instant,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = [0u8; 8192];
    loop {
        let Ok(n) = read.read(&mut buf).await else {
            return;
        };
        if n == 0 {
            return;
        }
        last.store(
            epoch.elapsed().as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        if write.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

async fn relay_streams(a: TcpStream, b: TcpStream, lifetime: Duration) {
    let epoch = std::time::Instant::now();
    let deadline = tokio::time::Instant::now() + lifetime;
    let last = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (ar, aw) = a.into_split();
    let (br, bw) = b.into_split();
    tokio::pin! {
        let forward = pump(ar, bw, last.clone(), epoch);
        let backward = pump(br, aw, last.clone(), epoch);
    }
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tokio::select! {
            _ = &mut forward => break,
            _ = &mut backward => break,
            _ = tokio::time::sleep_until(deadline) => break,
            _ = tick.tick() => {
                let elapsed = epoch.elapsed();
                let active = Duration::from_millis(last.load(std::sync::atomic::Ordering::Relaxed));
                if elapsed.saturating_sub(active) >= IDLE_TIMEOUT {
                    break;
                }
            }
        }
    }
}

pub async fn serve(addr: SocketAddr, key: Key) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    serve_listener(listener, key).await
}

async fn serve_listener(listener: TcpListener, key: Key) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(64);
    let limit = Arc::new(Semaphore::new(RELAY_LIMIT));
    let preauth = Arc::new(Semaphore::new(PREAUTH_LIMIT));
    let mut waiting = HashMap::<([u8; 16], u8), Waiter>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            incoming = listener.accept(), if preauth.available_permits() > 0 => {
                match incoming {
                    Ok((s,_)) => {
                        let Ok(pre) = preauth.clone().try_acquire_owned() else { continue };
                        let tx = tx.clone();
                        let limit = limit.clone();
                        tokio::spawn(async move {
                            let result = timeout(HANDSHAKE_TIMEOUT, accept(s,key)).await;
                            drop(pre);
                            if let Ok(Ok((id,side,until,s))) = result {
                                let Ok(slot) = limit.try_acquire_owned() else { return };
                                let _ = tx.send((id,side,until,s,slot)).await;
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!(%error, "relay accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            Some((id,side,until,s,slot)) = rx.recv() => {
                if let Some((mut peer, mut p, slot, other, until)) =
                    admit(&mut waiting, now(), id, side, until, s, slot)
                {
                    tokio::spawn(async move {
                        let _slots=(slot,other);
                        if peer.write_u8(1).await.is_err() || p.write_u8(1).await.is_err(){return}
                        let lifetime = if until == 0 {
                            MAX_SESSION
                        } else {
                            Duration::from_secs(until.saturating_sub(now())).min(MAX_SESSION)
                        };
                        if lifetime.is_zero() { return; }
                        relay_streams(peer, p, lifetime).await;
                    });
                }
            }
            _=tick.tick()=>waiting.retain(|_,(expires,_,_)|*expires>now()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn expired_waiter_does_not_drop_incoming_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let old_client = TcpStream::connect(addr).await.unwrap();
        let (old_server, _) = listener.accept().await.unwrap();
        let incoming_client = TcpStream::connect(addr).await.unwrap();
        let (incoming_server, _) = listener.accept().await.unwrap();
        let permits = Arc::new(Semaphore::new(4));
        let expired = permits.clone().try_acquire_owned().unwrap();
        let fresh = permits.clone().try_acquire_owned().unwrap();
        let id = [3u8; 16];
        let mut waiting = HashMap::new();
        waiting.insert((id, 0), (now().saturating_sub(1), old_server, expired));
        let paired = admit(
            &mut waiting,
            now(),
            id,
            1,
            now() + 60,
            incoming_server,
            fresh,
        );
        assert!(paired.is_none(), "expired waiter must not be paired");
        assert!(waiting.get(&(id, 0)).is_none());
        let (_, mut stored, _) = waiting.remove(&(id, 1)).expect("incoming peer kept");
        let mut incoming_client = incoming_client;
        incoming_client.write_all(b"x").await.unwrap();
        let mut byte = [0u8; 1];
        timeout(Duration::from_secs(2), stored.read_exact(&mut byte))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(byte[0], b'x');
        drop(old_client);
    }

    #[tokio::test]
    async fn unauthenticated_clients_do_not_consume_relay_permits() {
        let master = [9u8; 32];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_listener(listener, master));
        let mut silent = Vec::new();
        for _ in 0..RELAY_LIMIT {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let mut nonce = [0u8; 32];
            timeout(Duration::from_secs(2), s.read_exact(&mut nonce))
                .await
                .unwrap()
                .unwrap();
            silent.push(s);
        }
        let grant = Grant::issue(addr, &master, now() + 60);
        let (left, right) = tokio::join!(grant.connect(0), grant.connect(1));
        let (mut left, mut right) = (left.unwrap(), right.unwrap());
        left.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        timeout(Duration::from_secs(2), right.read_exact(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf, b"ping");
        drop(silent);
        server.abort();
    }
}
