use super::{invite, join};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use braid_core::{
    relay::{self, Grant, Key, Route},
    ticket::Ticket,
};
use chacha20poly1305::{aead::Aead, ChaCha20Poly1305, KeyInit};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::timeout,
};

#[derive(clap::Subcommand)]
pub enum Pair {
    /// Print a signed public contact card, optionally accepting a remote card from a file.
    Card {
        config: PathBuf,
        remote: Option<PathBuf>,
    },
    /// Use the same HTTPS DERP origin on both paired devices.
    Relay { config: PathBuf, origin: String },
    /// Generate a private master key on the relay operator's machine.
    Key { file: PathBuf },
    /// Serve authenticated TCP pairs. Keep the master file private.
    Serve { addr: SocketAddr, key: PathBuf },
    /// Wait up to five minutes for one joiner. Without --server use LAN discovery.
    Offer {
        config: PathBuf,
        code: PathBuf,
        #[arg(long, requires = "key")]
        server: Option<SocketAddr>,
        #[arg(long, requires = "server")]
        key: Option<PathBuf>,
    },
    /// Read a private invitation file and join using an initialized profile.
    Accept { config: PathBuf, code: PathBuf },
}
#[derive(Serialize, Deserialize)]
struct Invite {
    secret: Key,
    lan: [u8; 16],
    until: u64,
    via: Option<Grant>,
}
fn save(path: &Path, b: &[u8]) -> Result<()> {
    let mut f = std::fs::OpenOptions::new();
    f.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        f.mode(0o600);
    }
    f.open(path)?.write_all(b)?;
    Ok(())
}
fn master(path: PathBuf) -> Result<Key> {
    std::fs::read(path)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected 32-byte relay key"))
}
impl Pair {
    pub async fn run(self) -> Result<()> {
        match self {
            Self::Relay { config, origin } => braid_core::profile::set_relay(&config, &origin),
            Self::Card { config, remote } => {
                if let Some(file) = remote {
                    braid_core::profile::accept(&config, &std::fs::read_to_string(file)?)?;
                }
                println!("{}", braid_core::profile::card(&config)?);
                Ok(())
            }
            Self::Key { file } => save(&file, &rand::random::<Key>()),
            Self::Serve { addr, key } => relay::serve(addr, master(key)?).await,
            Self::Offer {
                config,
                code,
                server,
                key,
            } => {
                let until = relay::now() + 300;
                let mut i = Invite {
                    secret: rand::random(),
                    lan: rand::random(),
                    until,
                    via: None,
                };
                let data = if let Some((s, k)) = server.zip(key) {
                    let k = master(k)?;
                    i.via = Some(Grant::issue(s, &k, until));
                    Some(Grant::issue(s, &k, 0))
                } else {
                    None
                };
                let ticket = invite(&config, vec![])?;
                let lan = if i.via.is_none() {
                    Some((
                        TcpListener::bind("0.0.0.0:0").await?,
                        UdpSocket::bind("0.0.0.0:37733").await?,
                    ))
                } else {
                    None
                };
                save(
                    &code,
                    format!("braid2:{}", B64.encode(serde_json::to_vec(&i)?)).as_bytes(),
                )?;
                timeout(Duration::from_secs(300), async {
                    match lan {
                        Some((l, u)) => loop {
                            let s = listen(&l, &u, i.lan).await?;
                            match timeout(
                                Duration::from_secs(15),
                                exchange(s, &i, 0, &config, ticket.clone(), data.clone()),
                            )
                            .await
                            {
                                Ok(Ok(())) => return Ok(()),
                                Ok(Err(error)) => {
                                    tracing::warn!(%error, "ignoring invalid LAN pairing attempt");
                                    continue;
                                }
                                Err(_) => {
                                    tracing::warn!("LAN pairing attempt timed out");
                                    continue;
                                }
                            }
                        },
                        None => {
                            let s = i.via.as_ref().unwrap().connect(0).await?;
                            exchange(s, &i, 0, &config, ticket, data).await
                        }
                    }
                })
                .await?
            }
            Self::Accept { config, code } => {
                let b = std::fs::read_to_string(code)?;
                let i: Invite = serde_json::from_slice(
                    &B64.decode(
                        b.trim()
                            .strip_prefix("braid2:")
                            .context("expected braid2 invitation")?,
                    )?,
                )?;
                let left = i.until.saturating_sub(relay::now());
                anyhow::ensure!(left > 0, "invitation expired");
                let ticket = invite(&config, vec![])?;
                timeout(Duration::from_secs(left.min(45)), async {
                    let s = match &i.via {
                        Some(g) => g.connect(1).await?,
                        None => discover(i.lan).await?,
                    };
                    exchange(s, &i, 1, &config, ticket, None).await
                })
                .await?
            }
        }
    }
}
async fn listen(l: &TcpListener, u: &UdpSocket, id: [u8; 16]) -> Result<TcpStream> {
    let mut b = [0; 17];
    let mut reply = id.to_vec();
    reply.extend(l.local_addr()?.port().to_be_bytes());
    loop {
        tokio::select! {
        r=u.recv_from(&mut b)=>{
            let(n,a)=r?;
            if n == 16 && b[..n]==id {
                u.send_to(&reply,a).await?;
            }
        }
        r=l.accept()=>return Ok(r?.0)
        }
    }
}
async fn discover(id: [u8; 16]) -> Result<TcpStream> {
    let u = UdpSocket::bind("0.0.0.0:0").await?;
    u.set_broadcast(true)?;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut b = [0; 19];
    loop {
        tokio::select! {
        _=tick.tick()=>{u.send_to(&id,"255.255.255.255:37733").await?;}
        r=u.recv_from(&mut b)=>{let(n,mut a)=r?;if n==18&&b[..16]==id{a.set_port(u16::from_be_bytes([b[16],b[17]]));return Ok(TcpStream::connect(a).await?)}}
        }
    }
}
async fn exchange(
    mut s: TcpStream,
    i: &Invite,
    side: u8,
    config: &Path,
    mut t: Ticket,
    data: Option<Grant>,
) -> Result<()> {
    let route = config.with_extension("relay.json");
    if i.via.is_some() {
        ensure!(!route.try_exists()?, "relay profile already exists");
        t.direct.clear();
    } else {
        let listen = braid_core::config::BraidConfig::load(config)?
            .drivers
            .direct
            .listen;
        let mut addr = s.local_addr()?;
        addr.set_port(listen.port());
        ensure!(
            listen.port() != 0 && (listen.ip().is_unspecified() || listen.ip() == addr.ip()),
            "LAN invitation needs a reachable Direct listener"
        );
        t.direct = vec![addr];
    }
    let mut salt = [0; 64];
    let n = side as usize * 32;
    let ephemeral = x25519_dalek::StaticSecret::from(rand::random::<Key>());
    salt[n..n + 32].copy_from_slice(x25519_dalek::PublicKey::from(&ephemeral).as_bytes());
    s.write_all(&salt[n..n + 32]).await?;
    s.read_exact(&mut salt[32 - n..64 - n]).await?;
    let mut key = [0; 32];
    let other: Key = salt[32 - n..64 - n].try_into().unwrap();
    let shared = ephemeral.diffie_hellman(&x25519_dalek::PublicKey::from(other));
    ensure!(shared.was_contributory(), "invalid ephemeral key");
    hkdf::Hkdf::<sha2::Sha256>::new(Some(&i.secret), shared.as_bytes())
        .expand(b"braid2/enrollment/v1", &mut key)
        .unwrap();
    let cipher = ChaCha20Poly1305::new((&key).into());
    let msg = serde_json::to_vec(&(t.encode(), &data))?;
    let enc = cipher
        .encrypt((&[side; 12]).into(), msg.as_slice())
        .map_err(|_| anyhow::anyhow!("encryption failed"))?;
    ensure!(enc.len() <= 8192, "ticket too large");
    s.write_u16(enc.len() as u16).await?;
    s.write_all(&enc).await?;
    let size = s.read_u16().await?;
    ensure!(size <= 8192, "ticket too large");
    let mut b = vec![0; size as usize];
    s.read_exact(&mut b).await?;
    let plain = cipher
        .decrypt((&[1 - side; 12]).into(), b.as_slice())
        .map_err(|_| anyhow::anyhow!("invalid pairing proof"))?;
    let (remote, g): (String, Option<Grant>) = serde_json::from_slice(&plain)?;
    ensure!(
        g.is_some() == (side == 1 && i.via.is_some()),
        "unexpected relay grant"
    );
    let received = Ticket::decode(&remote)?;
    let local = braid_core::config::BraidConfig::load(config)?;
    braid_core::ticket::validate_local(&local, &received)?;
    braid_core::ticket::check_conflict(&local, &received)?;
    let peer = received.node;
    let proof = cipher
        .encrypt((&[side + 2; 12]).into(), &salt[..])
        .map_err(|_| anyhow::anyhow!("confirmation failed"))?;
    s.write_all(&proof).await?;
    let mut reply = [0; 80];
    s.read_exact(&mut reply).await?;
    ensure!(
        cipher
            .decrypt((&[3 - side; 12]).into(), &reply[..])
            .ok()
            .as_deref()
            == Some(&salt[..]),
        "confirmation mismatch"
    );
    ensure!(relay::now() < i.until, "invitation expired");
    join(&remote, config, None, None)?;
    if let Some(grant) = data.or(g) {
        save(&route, &serde_json::to_vec(&Route { peer, grant, side })?)?;
        println!("Use BRAID_RELAY_FILE={}", route.display());
    }
    println!("Local peer saved. Verify both nodes with braid ping.");
    Ok(())
}
