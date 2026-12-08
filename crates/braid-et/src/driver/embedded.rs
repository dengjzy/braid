use crate::{
    sidecar::{Backend, Underlay},
    udp4,
};
use anyhow::{ensure, Result};
use braid_proto::rpc::StartParams;
use easytier::{
    common::config::{ConfigLoader, NetworkIdentity, PeerConfig, TomlConfigLoader},
    instance::instance::Instance,
    peers::{peer_manager::PeerManager, PacketRecvChanReceiver},
    tunnel::packet_def::ZCPacket,
};
use serde::Deserialize;
use std::{
    io,
    net::{SocketAddr, SocketAddrV4},
    sync::Arc,
};
use tokio::sync::Mutex;

#[derive(Deserialize)]
struct Settings {
    network_name: String,
    network_secret: String,
    // A static IPv4 address with prefix, e.g. 10.174.0.2/24.
    ip: String,
    #[serde(default)]
    peers: Vec<url::Url>,
    listeners: Vec<url::Url>,
    // None retains upstream defaults; [] keeps STUN off in local tests.
    stun_servers: Option<Vec<String>>,
}

struct EasyTier {
    instance: Instance,
    manager: Arc<PeerManager>,
    rx: Arc<Mutex<PacketRecvChanReceiver>>,
    local: SocketAddrV4,
}

pub async fn open(params: &StartParams) -> Result<Backend> {
    let settings: Settings =
        serde_json::from_value(serde_json::Value::Object(params.driver_config.clone()))
            .map_err(|_| anyhow::anyhow!("invalid EasyTier driver_config"))?;
    ensure!(
        params.listen_port != 0,
        "EasyTier requires a nonzero listen_port"
    );
    ensure!(
        !settings.network_name.is_empty() && !settings.network_secret.is_empty(),
        "EasyTier requires network_name and network_secret"
    );
    let ip: cidr::Ipv4Inet = settings
        .ip
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid EasyTier IPv4 CIDR"))?;
    let local = SocketAddrV4::new(ip.address(), params.listen_port);
    ensure!(
        !local.ip().is_unspecified()
            && !local.ip().is_multicast()
            && !local.ip().is_loopback()
            && !local.ip().is_broadcast(),
        "invalid EasyTier overlay IP"
    );
    let config = TomlConfigLoader::default();
    config.set_ipv4(Some(ip));
    config.set_hostname(Some(params.node_name.clone()));
    config.set_network_identity(NetworkIdentity::new(
        settings.network_name,
        settings.network_secret,
    ));
    config.set_listeners(settings.listeners);
    config.set_peers(
        settings
            .peers
            .into_iter()
            .map(|uri| PeerConfig {
                uri,
                peer_public_key: None,
            })
            .collect(),
    );
    config.set_stun_servers(settings.stun_servers.clone());
    config.set_stun_servers_v6(settings.stun_servers);
    let socket = start(config, local).await?;
    Ok(Backend {
        addr: local.into(),
        detail: "EasyTier 2.6.4 (embedded IPv4/UDP)",
        socket: Box::new(socket),
    })
}

async fn start(config: TomlConfigLoader, local: SocketAddrV4) -> Result<EasyTier> {
    let mut flags = config.get_flags();
    // `tun` is compiled out. The runtime `no_tun` switch, on the other
    // hand, activates host NAT proxies and steals UDP addressed to our
    // virtual IP before it reaches the in-process NIC receive queue.
    flags.no_tun = false;
    flags.enable_ipv6 = false;
    flags.disable_upnp = true;
    config.set_flags(flags);
    let mut instance = Instance::new(config);
    if instance.run().await.is_err() {
        instance.clear_resources().await;
        anyhow::bail!("EasyTier initialization failed (check listen and peer configuration)");
    }
    let manager = instance.get_peer_manager();
    let rx = instance.get_peer_packet_receiver();
    Ok(EasyTier {
        instance,
        manager,
        rx,
        local,
    })
}

pub async fn self_test() -> Result<&'static str> {
    let config = TomlConfigLoader::default();
    config.set_ipv4(Some("10.174.0.1/24".parse()?));
    config.set_listeners(vec![]);
    config.set_stun_servers(Some(vec![]));
    config.set_stun_servers_v6(Some(vec![]));
    let mut socket = start(config, "10.174.0.1:7733".parse()?).await?;
    socket.shutdown().await;
    Ok("EasyTier 2.6.4 no-TUN instance initialized")
}

#[async_trait::async_trait]
impl Underlay for EasyTier {
    async fn send_to(&mut self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        self.manager
            .send_msg_by_ip(
                ZCPacket::new_with_payload(&udp4::encode(self.local, peer, payload)),
                (*peer.ip()).into(),
                true,
            )
            .await
            .map_err(io::Error::other)
    }

    async fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut rx = self.rx.lock().await;
        loop {
            let packet = rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
            if let Some(result) = udp4::receive(packet.payload(), self.local, buf) {
                return Ok(result);
            }
        }
    }

    async fn shutdown(&mut self) {
        self.instance.clear_resources().await;
    }
}
