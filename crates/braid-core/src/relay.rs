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
pub async fn serve(addr: SocketAddr, key: Key) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    let (tx, mut rx) = mpsc::channel(64);
    let limit = Arc::new(Semaphore::new(128));
    let mut waiting =
        HashMap::<([u8; 16], u8), (u64, TcpStream, tokio::sync::OwnedSemaphorePermit)>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            incoming = listener.accept() => {
                let (s,_) = incoming?;
                let Ok(slot) = limit.clone().try_acquire_owned() else { continue };
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Ok(Ok((id,side,until,s)))=timeout(Duration::from_secs(5),accept(s,key)).await {
                        let _ = tx.send((id,side,until,s,slot)).await;
                    }
                });
            }
            Some((id,side,until,mut s,slot)) = rx.recv() => {
                if let Some((expires,mut p,other))=waiting.remove(&(id,1-side)) {
                    if expires<=now(){continue}
                    tokio::spawn(async move {
                        let _slots=(slot,other);
                        if s.write_u8(1).await.is_err() || p.write_u8(1).await.is_err(){return}
                        let (mut sr,mut sw)=s.split();
                        let (mut pr,mut pw)=p.split();
                        let expiry=if until==0 {86400}else{until.saturating_sub(now())};
                        tokio::select!{
                            _=tokio::io::copy(&mut sr,&mut pw)=>{},
                            _=tokio::io::copy(&mut pr,&mut sw)=>{},
                            _=tokio::time::sleep(Duration::from_secs(expiry))=>{}
                        }
                    });
                } else {
                    let expires=if until==0 {now()+35}else{until};
                    waiting.insert((id,side),(expires,s,slot));
                }
            }
            _=tick.tick()=>waiting.retain(|_,(expires,_,_)|*expires>now()),
        }
    }
}
