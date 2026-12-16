use crate::udp4;
use anyhow::{ensure, Result};
use braid_proto::{
    ipc::FLAG_RELAY_PATH,
    rpc::{PathKind, PeerEndpoint, PeersResult, StartParams},
};
use easytier::{
    common::config::{ConfigLoader, NetworkIdentity, PeerConfig, TomlConfigLoader},
    common::stun::StunInfoCollector,
    common::{acl_processor::AclRuleBuilder, global_ctx::GlobalCtx},
    connector::{
        direct::DirectConnectorManager, manual::ManualConnectorManager,
        tcp_hole_punch::TcpHolePunchConnector, udp_hole_punch::UdpHolePunchConnector,
    },
    instance::listeners::ListenerManager,
    peers::{create_packet_recv_chan, peer_manager::RouteAlgoType},
    peers::{peer_manager::PeerManager, PacketRecvChanReceiver},
    tunnel::{packet_def::ZCPacket, TunnelScheme},
};
use serde::Deserialize;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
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
    #[serde(default)]
    listeners: Vec<url::Url>,
    // None retains upstream defaults; [] keeps STUN off in local tests.
    stun_servers: Option<Vec<String>>,
}

pub struct Engine {
    // These managers own the listener, reconnect and NAT traversal tasks.
    _listeners: ListenerManager<PeerManager>,
    _manual: ManualConnectorManager,
    _direct: DirectConnectorManager,
    _udp: UdpHolePunchConnector,
    _tcp: TcpHolePunchConnector,
    manager: Arc<PeerManager>,
    rx: Arc<Mutex<PacketRecvChanReceiver>>,
    local: SocketAddrV4,
}

pub async fn open(params: &StartParams) -> Result<Engine> {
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
    // The top-level Braid ip option is an address without a prefix. A
    // parsed /32 would make every peer appear to be a broadcast to EasyTier.
    let prefix = if settings.ip.contains('/') {
        settings.ip
    } else {
        format!("{}/24", settings.ip)
    };
    let ip: cidr::Ipv4Inet = prefix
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
    start(config, local).await
}

fn matches_listener(expected: &url::Url, running: &url::Url) -> bool {
    let Ok(TunnelScheme::Ip(scheme)) = TunnelScheme::try_from(expected) else {
        return expected == running;
    };
    let requested = expected.port().unwrap_or_else(|| scheme.default_port());
    let port = running.port_or_known_default().unwrap_or(0);
    if port == 0 || (requested != 0 && requested != port) {
        return false;
    }
    let mut expected = expected.clone();
    expected.set_port(Some(port)).is_ok() && &expected == running
}

async fn start(config: TomlConfigLoader, local: SocketAddrV4) -> Result<Engine> {
    let mut flags = config.get_flags();
    // `tun` is compiled out. The runtime `no_tun` switch, on the other
    // hand, activates host NAT proxies and steals UDP addressed to our
    // virtual IP before it reaches the in-process NIC receive queue.
    flags.no_tun = false;
    flags.enable_ipv6 = false;
    flags.disable_upnp = true;
    let listeners = config.get_listener_uris();
    let no_stun = config
        .get_stun_servers()
        .is_some_and(|servers| servers.is_empty());
    if no_stun {
        flags.disable_tcp_hole_punching = true;
        flags.disable_udp_hole_punching = true;
        // A closed, loopback-only network must not discover other interfaces.
        let local_only = listeners
            .iter()
            .chain(config.get_peers().iter().map(|p| &p.uri))
            .all(|uri| match uri.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                Some(url::Host::Domain(host)) => {
                    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
                }
                _ => false,
            });
        if local_only {
            flags.bind_device = false;
            flags.disable_p2p = true;
        }
    }
    config.set_flags(flags);
    let ctx = Arc::new(GlobalCtx::new(config));
    if no_stun {
        // The upstream config only overrides UDP and IPv6. Its independent
        // TCP STUN list otherwise probes public hosts even with [].
        ctx.replace_stun_info_collector(Box::new(StunInfoCollector::new(vec![], vec![], vec![])));
    }
    // Braid terminates UDP itself. Do not start EasyTier's host IP gateways.
    let (tx, rx) = create_packet_recv_chan();
    let manager = Arc::new(PeerManager::new(RouteAlgoType::Ospf, ctx.clone(), tx));
    manager.set_allow_loopback_tunnel(false);
    let mut listener = ListenerManager::new(ctx.clone(), manager.clone());
    let manual = ManualConnectorManager::new(ctx.clone(), manager.clone());
    let mut direct = DirectConnectorManager::new(ctx.clone(), manager.clone());
    let mut udp = UdpHolePunchConnector::new(manager.clone());
    let mut tcp = TcpHolePunchConnector::new(manager.clone());
    let startup: Result<()> = async {
        ctx.get_acl_filter()
            .reload_rules(AclRuleBuilder::build(&ctx)?.as_ref());
        listener.prepare_listeners().await?;
        listener.run().await?;
        manager.run().await?;
        direct.run();
        udp.run().await?;
        tcp.run().await?;
        let peers = ctx.config.get_peers();
        let mut accepted = 0;
        for peer in &peers {
            if manual.add_connector_by_url(peer.uri.clone()).await.is_ok() {
                accepted += 1
            }
        }
        ensure!(
            peers.is_empty() || accepted > 0,
            "no valid EasyTier connector"
        );
        Ok(())
    }
    .await;
    if startup.is_err() {
        manager.clear_resources().await;
        anyhow::bail!("EasyTier initialization failed (check listen and peer configuration)");
    }
    // run() preflights each bind, then schedules the real listeners.
    // Upstream ignores some IPv6 bind failures and advertises port 0 (or
    // a different TCP port). Check the actual address before reporting ready.
    let bound = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let mut running = ctx.get_running_listeners();
            running.retain(|url| url.scheme() != "ring");
            if running.len() >= listeners.len() {
                return listeners.iter().all(|requested| {
                    let Some(i) = running
                        .iter()
                        .position(|url| matches_listener(requested, url))
                    else {
                        return false;
                    };
                    running.swap_remove(i);
                    true
                });
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if !matches!(bound, Ok(true)) {
        manager.clear_resources().await;
        anyhow::bail!("EasyTier did not bind all configured listeners");
    }
    let rx = Arc::new(Mutex::new(rx));
    Ok(Engine {
        _listeners: listener,
        _manual: manual,
        _direct: direct,
        _udp: udp,
        _tcp: tcp,
        manager,
        rx,
        local,
    })
}

#[cfg(feature = "sidecar")]
pub async fn self_test() -> Result<&'static str> {
    let config = TomlConfigLoader::default();
    config.set_ipv4(Some("10.174.0.1/24".parse()?));
    config.set_listeners(vec![]);
    config.set_stun_servers(Some(vec![]));
    config.set_stun_servers_v6(Some(vec![]));
    let mut socket = start(config, "10.174.0.1:7733".parse()?).await?;
    socket.shutdown().await?;
    Ok("EasyTier 2.6.4 no-TUN instance initialized")
}

impl Engine {
    pub const DETAIL: &'static str = "EasyTier 2.6.4 (embedded IPv4/UDP)";

    pub fn local_addr(&self) -> SocketAddr {
        self.local.into()
    }

    pub fn is_online(&self) -> bool {
        // EasyTier is decentralized. A listening instance is ready even if
        // the route table has no remote peers yet.
        self.manager
            .get_global_ctx()
            .get_ipv4()
            .is_some_and(|ip| ip.address() == *self.local.ip())
    }

    pub async fn peers(&self) -> PeersResult {
        let peers = self
            .manager
            .list_routes()
            .await
            .into_iter()
            .filter_map(|route| {
                let ip = Ipv4Addr::from(route.ipv4_addr?.address?);
                if ip == *self.local.ip() || ip.is_unspecified() {
                    return None;
                }
                Some(PeerEndpoint {
                    underlay_ip: ip.into(),
                    // EasyTier carries no peer Braid port. Use the network's
                    // configured port as a discovery hint, as for other overlays.
                    port: self.local.port(),
                    hostname: route.hostname,
                    online: true,
                    path: if route.next_hop_peer_id == route.peer_id {
                        PathKind::Direct
                    } else {
                        PathKind::Relay
                    },
                    rtt_ms: (route.path_latency > 0).then_some(f64::from(route.path_latency)),
                })
            })
            .collect();
        PeersResult { peers }
    }

    pub async fn send_to(&self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if payload.len() > 65507 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Upstream silently accepts packets without a destination route.
        if self
            .manager
            .get_msg_dst_peer_ipv4(peer.ip())
            .await
            .0
            .is_empty()
        {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        self.manager
            .send_msg_by_ip(
                ZCPacket::new_with_payload(&udp4::encode(self.local, peer, payload)),
                (*peer.ip()).into(),
                true,
            )
            .await
            .map_err(io::Error::other)
    }

    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, u8)> {
        let mut rx = self.rx.lock().await;
        loop {
            let packet = rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
            if let Some((n, addr)) = udp4::receive(packet.payload(), self.local, buf) {
                // EasyTier initializes the TTL counter at 1. Only forwarding
                // peers increment it.
                let relayed = packet
                    .peer_manager_header()
                    .is_some_and(|hdr| hdr.forward_counter > 1);
                return Ok((n, addr, if relayed { FLAG_RELAY_PATH } else { 0 }));
            }
        }
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.manager.clear_resources().await;
        Ok(())
    }
}
