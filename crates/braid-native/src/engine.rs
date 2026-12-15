use anyhow::{anyhow, ensure, Context, Result};
use braid_proto::rpc::{PeersResult, StartParams};
use std::{io, net::SocketAddr};
use tokio::net::UdpSocket;

pub(super) enum Engine {
    EasyTier(Box<braid_et::Engine>),
    Vnt(Box<braid_vnt::Engine>),
    ZeroTier(braid_zt::Engine),
    Loopback(UdpSocket),
}

impl Engine {
    pub(super) async fn open(driver: &str, params: StartParams) -> Result<Self> {
        if let Some(value) = params.driver_config.get("mock_loopback") {
            if value.as_bool().context("mock_loopback must be a boolean")? {
                let addr: SocketAddr = match params.driver_config.get("mock_bind_addr") {
                    None => ([127, 0, 0, 1], params.listen_port).into(),
                    Some(value) => value
                        .as_str()
                        .context("mock_bind_addr must be a socket address string")?
                        .parse()
                        .context("invalid mock_bind_addr")?,
                };
                ensure!(addr.ip().is_loopback(), "mock_bind_addr must be loopback");
                let socket = UdpSocket::bind(addr).await.context("bind mock underlay")?;
                return Ok(Self::Loopback(socket));
            }
        }
        match driver {
            "easytier" => Ok(Self::EasyTier(Box::new(braid_et::open(&params).await?))),
            "vnt" => Ok(Self::Vnt(Box::new(braid_vnt::open(&params).await?))),
            "zerotier" => Ok(Self::ZeroTier(braid_zt::open(&params).await?)),
            _ => unreachable!("checked before starting the runtime"),
        }
    }

    pub(super) fn local_addr(&self) -> Result<SocketAddr> {
        Ok(match self {
            Self::EasyTier(e) => e.local_addr(),
            Self::Vnt(v) => v.local_addr(),
            Self::ZeroTier(z) => z.local_addr(),
            Self::Loopback(socket) => socket.local_addr()?,
        })
    }

    pub(super) fn status(&self) -> (bool, &'static str) {
        match self {
            Self::EasyTier(e) => (e.is_online(), braid_et::Engine::DETAIL),
            Self::Vnt(v) => (v.is_online(), v.detail()),
            Self::ZeroTier(z) => (z.is_online(), braid_zt::Engine::DETAIL),
            Self::Loopback(_) => (true, "mock_loopback"),
        }
    }

    pub(super) async fn peers(&self) -> PeersResult {
        match self {
            Self::EasyTier(e) => e.peers().await,
            Self::Vnt(v) => v.peers(),
            // Neither a raw UDP socket nor libzt's physical peer inventory
            // supplies network-specific Braid endpoints.
            Self::ZeroTier(_) | Self::Loopback(_) => PeersResult { peers: Vec::new() },
        }
    }

    pub(super) async fn send_to(&self, payload: &[u8], peer: SocketAddr) -> Result<()> {
        match self {
            Self::EasyTier(e) => e.send_to(payload, peer).await?,
            Self::Vnt(v) => v.send_to(payload, peer).await?,
            Self::ZeroTier(z) => z.send_to(payload, peer).await?,
            Self::Loopback(socket) => {
                ensure!(peer.ip().is_loopback(), "mock destination must be loopback");
                let n = socket.send_to(payload, peer).await?;
                ensure!(n == payload.len(), "short UDP send");
            }
        }
        Ok(())
    }

    pub(super) async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr, u8)> {
        match self {
            Self::EasyTier(e) => Ok(e.recv_from(buf).await?),
            Self::Vnt(v) => Ok(v.recv_from(buf).await?),
            Self::ZeroTier(z) => Ok(z.recv_from(buf).await?),
            Self::Loopback(socket) => loop {
                match socket.recv_from(buf).await {
                    Ok((n, addr)) if addr.ip().is_loopback() => return Ok((n, addr, 0)),
                    Ok(_) => continue,
                    // A peer may restart at any time. Windows reports an
                    // earlier ICMP port-unreachable on the next UDP receive.
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                        ) =>
                    {
                        continue
                    }
                    Err(e) => return Err(anyhow!(e)),
                }
            },
        }
    }

    pub(super) async fn shutdown(&mut self) -> Result<()> {
        match self {
            Self::EasyTier(e) => e.shutdown().await,
            Self::Vnt(v) => v.shutdown().await,
            Self::ZeroTier(z) => z.shutdown().await,
            Self::Loopback(_) => Ok(()),
        }
    }
}
