use anyhow::{anyhow, ensure, Context, Result};
use braid_proto::rpc::{PeersResult, StartParams};
use std::{io, net::SocketAddr};
use tokio::net::UdpSocket;

pub(super) enum Engine {
    #[cfg(feature = "netbird")]
    Netbird(Box<braid_netbird::Engine>),
    #[cfg(feature = "tailscale-rs")]
    Tailscale(Box<braid_ts::Engine>),
    #[cfg(feature = "easytier")]
    EasyTier(Box<braid_et::Engine>),
    #[cfg(feature = "vnt")]
    Vnt(Box<braid_vnt::Engine>),
    #[cfg(feature = "zerotier")]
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
            #[cfg(feature = "netbird")]
            "netbird" => Ok(Self::Netbird(Box::new(
                braid_netbird::Engine::open(params).await?,
            ))),
            #[cfg(feature = "tailscale-rs")]
            "tailscale" => {
                let cfg = &params.driver_config;
                let key = cfg.get("auth_key").and_then(|v| v.as_str());
                let url = cfg
                    .get("control_url")
                    .map(|v| v.as_str().context("invalid control_url"))
                    .transpose()?;
                let ephemeral = cfg
                    .get("ephemeral")
                    .map(|v| v.as_bool().context("invalid ephemeral"))
                    .transpose()?
                    .unwrap_or(false);
                Ok(Self::Tailscale(Box::new(
                    braid_ts::Engine::open(
                        std::path::Path::new(&params.state_dir),
                        &params.node_name,
                        key,
                        params.listen_port,
                        ephemeral,
                        url,
                    )
                    .await?,
                )))
            }
            #[cfg(feature = "easytier")]
            "easytier" => Ok(Self::EasyTier(Box::new(braid_et::open(&params).await?))),
            #[cfg(feature = "vnt")]
            "vnt" => Ok(Self::Vnt(Box::new(braid_vnt::open(&params).await?))),
            #[cfg(feature = "zerotier")]
            "zerotier" => Ok(Self::ZeroTier(braid_zt::open(&params).await?)),
            _ => unreachable!("checked before starting the runtime"),
        }
    }

    pub(super) fn local_addr(&self) -> Result<SocketAddr> {
        Ok(match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.local,
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(t) => t.local_addr(),
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => e.local_addr(),
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => v.local_addr(),
            #[cfg(feature = "zerotier")]
            Self::ZeroTier(z) => z.local_addr(),
            Self::Loopback(socket) => socket.local_addr()?,
        })
    }

    pub(super) async fn status(&self) -> (bool, &'static str) {
        match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.status(),
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(t) => t.status().await,
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => (e.is_online(), braid_et::Engine::DETAIL),
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => (v.is_online(), v.detail()),
            #[cfg(feature = "zerotier")]
            Self::ZeroTier(z) => (z.is_online(), braid_zt::Engine::DETAIL),
            Self::Loopback(_) => (true, "mock_loopback"),
        }
    }

    pub(super) async fn peers(&self) -> PeersResult {
        match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.peers(),
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(_) => PeersResult { peers: Vec::new() },
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => e.peers().await,
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => v.peers(),
            // Neither a raw UDP socket nor the physical peer inventory
            // supplies network-specific Braid endpoints.
            #[cfg(feature = "zerotier")]
            Self::ZeroTier(_) => PeersResult { peers: Vec::new() },
            Self::Loopback(_) => PeersResult { peers: Vec::new() },
        }
    }

    pub(super) async fn send_to(&self, payload: &[u8], peer: SocketAddr) -> Result<()> {
        match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.send(payload, peer).await?,
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(t) => t.send_to(payload, peer).await?,
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => e.send_to(payload, peer).await?,
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => v.send_to(payload, peer).await?,
            #[cfg(feature = "zerotier")]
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
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.recv(buf).await,
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(t) => t.recv_from(buf).await,
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => Ok(e.recv_from(buf).await?),
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => Ok(v.recv_from(buf).await?),
            #[cfg(feature = "zerotier")]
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

    pub(super) async fn shutdown(&mut self) -> Result<Option<&'static str>> {
        let stopped: Result<()> = match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(n) => n.stop().await,
            #[cfg(feature = "tailscale-rs")]
            Self::Tailscale(t) => t.shutdown().await,
            #[cfg(feature = "easytier")]
            Self::EasyTier(e) => e.shutdown().await,
            #[cfg(feature = "vnt")]
            Self::Vnt(v) => v.shutdown().await,
            #[cfg(feature = "zerotier")]
            Self::ZeroTier(z) => return Ok(z.shutdown_with_reason().await),
            Self::Loopback(_) => Ok(()),
        };
        stopped.map(|()| None)
    }
}
