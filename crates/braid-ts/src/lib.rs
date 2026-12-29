//! Userspace Tailscale UDP transport. Keep Rust identities separate from tsnet.
use anyhow::{anyhow, ensure, Result};
use std::{net::SocketAddr, path::Path, time::Duration};
use tailscale::{netstack::UdpSocket, AuthState, Config, Device};

pub struct Engine {
    socket: UdpSocket,
    device: Option<Device>,
}

impl Engine {
    pub async fn open(
        state: &Path,
        host: &str,
        key: Option<&str>,
        port: u16,
        ephemeral: bool,
        control: Option<&str>,
    ) -> Result<Self> {
        let dir = state.join("tailscale-rs");
        let path = dir.join("identity.json");
        let key = key.map(str::trim).filter(|v| !v.is_empty());
        ensure!(
            key.is_some() || path.is_file(),
            "Tailscale requires a key or saved Rust identity"
        );
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        let mut config = Config::default_with_key_file(path)
            .await
            .map_err(|_| anyhow!("cannot load Tailscale identity"))?;
        config.requested_hostname = Some(host.into());
        config.ephemeral = ephemeral;
        if let Some(url) = control.filter(|v| !v.is_empty()) {
            config.control_server_url = url.parse().map_err(|_| anyhow!("invalid control URL"))?;
            ensure!(
                config.control_server_url.scheme() == "https",
                "Tailscale requires HTTPS"
            );
        }
        let device = Device::new(&config, key.map(String::from))
            .await
            .map_err(|_| anyhow!("Tailscale startup failed"))?;
        let setup = async {
            ensure!(
                matches!(device.is_authorized().await, Ok(AuthState::Authorized)),
                "Tailscale authorization required"
            );
            let ip = device
                .ipv4_addr()
                .await
                .map_err(|_| anyhow!("no Tailscale IPv4 address"))?;
            let socket = device
                .udp_bind((ip, port).into())
                .await
                .map_err(|_| anyhow!("Tailscale UDP bind failed"))?;
            Ok(socket)
        }
        .await;
        let socket = match setup {
            Ok(socket) => socket,
            Err(err) => {
                let _ = device.shutdown(Some(Duration::from_secs(3))).await;
                return Err(err);
            }
        };
        Ok(Self {
            device: Some(device),
            socket,
        })
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.socket.local_addr()
    }
    pub async fn status(&self) -> (bool, &'static str) {
        if let Some(d) = &self.device {
            if matches!(
                tokio::time::timeout(Duration::from_secs(2), d.is_authorized()).await,
                Ok(Ok(AuthState::Authorized))
            ) {
                return (true, "authorized, UDP bound");
            }
        }
        (false, "authorization unavailable")
    }
    pub async fn send_to(&self, data: &[u8], peer: SocketAddr) -> Result<()> {
        self.socket
            .send_to(peer, data)
            .await
            .map_err(|_| anyhow!("Tailscale send failed"))
    }
    pub async fn recv_from(&self, data: &mut [u8]) -> Result<(usize, SocketAddr, u8)> {
        let (peer, n) = self
            .socket
            .recv_from(data)
            .await
            .map_err(|_| anyhow!("Tailscale receive failed"))?;
        Ok((n, peer, 0))
    }
    pub async fn shutdown(&mut self) -> Result<()> {
        if let Some(d) = self.device.take() {
            ensure!(
                d.shutdown(Some(Duration::from_secs(3))).await,
                "Tailscale shutdown timed out"
            );
        }
        Ok(())
    }
}
