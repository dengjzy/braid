use crate::udp4;
use anyhow::{ensure, Result};
use braid_proto::{
    ipc::FLAG_RELAY_PATH,
    rpc::{PathKind, PeerEndpoint, PeersResult, StartParams},
};
use serde::Deserialize;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::sync::{mpsc, Mutex};
use vnt::{
    channel::{punch::PunchModel, sender::IpPacketSender, UseChannelType, BUFFER_SIZE},
    cipher::CipherModel,
    compression::Compressor,
    core::{Config, Vnt},
    protocol::{body::ENCRYPTION_RESERVED, HEAD_LEN},
    vnt_device::DeviceWrite,
    VntCallback,
};

#[derive(Deserialize)]
struct Settings {
    server: SocketAddr,
    #[serde(default)]
    tcp: bool,
    token: String,
    ip: Ipv4Addr,
    device_id: String,
    password: Option<String>,
    #[serde(default)]
    stun_servers: Vec<String>,
}

#[derive(Clone)]
struct RxDevice(mpsc::Sender<Vec<u8>>);

impl DeviceWrite for RxDevice {
    fn write(&self, bytes: &[u8]) -> io::Result<usize> {
        // Drop if the bounded userspace queue is full; never block VNT's threads.
        if bytes.len() <= 65535 {
            let _ = self.0.try_send(bytes.to_vec());
        }
        Ok(bytes.len())
    }
}

#[derive(Clone)]
struct Callback;
impl VntCallback for Callback {}

pub struct Engine {
    vnt: Vnt,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    local: SocketAddrV4,
    tx: Mutex<Sender>,
    relay_only: bool,
}

struct Sender {
    tx: IpPacketSender,
    packet: Vec<u8>,
    scratch: Vec<u8>,
}

fn launch(settings: Settings, name: String, port: u16) -> Result<Engine> {
    ensure!(
        port != 0
            && !settings.ip.is_unspecified()
            && !settings.ip.is_multicast()
            && !settings.ip.is_loopback()
            && !settings.ip.is_broadcast(),
        "invalid VNT overlay endpoint"
    );
    ensure!(
        !settings.token.is_empty() && !settings.device_id.is_empty(),
        "VNT requires token and device_id"
    );
    let local = SocketAddrV4::new(settings.ip, port);
    let cipher = if settings.password.is_some() {
        CipherModel::Chacha20Poly1305
    } else {
        CipherModel::None
    };
    ensure!(
        settings.server.port() != 0 && !settings.server.ip().is_unspecified(),
        "invalid VNT server endpoint"
    );
    // The pinned scheduler calls gen_range(0..stun_servers.len()) once
    // registered. For an empty list use VNT's supported relay transport,
    // without inventing a public STUN server or panicking in the scheduler.
    let relay_only = settings.stun_servers.is_empty();
    let config = Config::new(
        settings.token,
        settings.device_id,
        name,
        if settings.tcp {
            format!("tcp://{}", settings.server)
        } else {
            settings.server.to_string()
        },
        vec![],
        settings.stun_servers,
        vec![],
        vec![],
        settings.password,
        None,
        Some(settings.ip),
        true,
        cipher,
        false,
        PunchModel::IPv4Udp,
        Some(vec![0]),
        false,
        if relay_only {
            UseChannelType::Relay
        } else {
            UseChannelType::All
        },
        None,
        0,
        Compressor::None,
        false,
        false,
        None,
    )
    .map_err(|_| anyhow::anyhow!("invalid VNT configuration"))?;
    let (tx, rx) = mpsc::channel(128);
    let vnt = Vnt::new_device(config, Callback, RxDevice(tx))
        .map_err(|_| anyhow::anyhow!("VNT custom-device initialization failed"))?;
    let tx = vnt
        .ipv4_packet_sender()
        .ok_or_else(|| anyhow::anyhow!("VNT packet sender unavailable"))?;
    Ok(Engine {
        vnt,
        rx: Mutex::new(rx),
        local,
        relay_only,
        tx: Mutex::new(Sender {
            tx,
            packet: vec![0; BUFFER_SIZE],
            scratch: vec![0; BUFFER_SIZE],
        }),
    })
}

impl Drop for Engine {
    fn drop(&mut self) {
        if !self.vnt.is_stopped() {
            self.vnt.stop();
        }
    }
}

pub async fn open(params: &StartParams) -> Result<Engine> {
    let settings: Settings =
        serde_json::from_value(serde_json::Value::Object(params.driver_config.clone()))
            .map_err(|_| anyhow::anyhow!("invalid VNT driver_config"))?;
    let mut socket = launch(settings, params.node_name.clone(), params.listen_port)?;
    let ready = tokio::time::timeout(Duration::from_secs(15), async {
        while socket.vnt.connection_status().offline() && !socket.vnt.is_stopped() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        socket.vnt.connection_status().online()
            && socket.vnt.current_device().virtual_ip == *socket.local.ip()
    })
    .await;
    if !matches!(ready, Ok(true)) {
        socket.shutdown().await?;
        anyhow::bail!("VNT registration did not assign the requested IPv4 address");
    }
    Ok(socket)
}

#[cfg(feature = "sidecar")]
pub async fn self_test() -> Result<&'static str> {
    // Keep registration traffic on the host and out of any live VNT network.
    let server = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let mut socket = launch(
        Settings {
            server: server.local_addr()?,
            tcp: false,
            token: "self-test".into(),
            ip: "10.26.0.2".parse()?,
            device_id: "self-test".into(),
            password: None,
            stun_servers: vec![],
        },
        "self-test".into(),
        7733,
    )?;
    socket.shutdown().await?;
    Ok("VNT custom device initialized; no registration attempted with a live server")
}

impl Engine {
    pub const DETAIL: &'static str = "VNT (embedded IPv4/UDP)";

    pub fn detail(&self) -> &'static str {
        if self.relay_only {
            "VNT (embedded IPv4/UDP, relay only, no STUN servers configured)"
        } else {
            Self::DETAIL
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local.into()
    }

    pub fn is_online(&self) -> bool {
        !self.vnt.is_stopped()
            && self.vnt.connection_status().online()
            && self.vnt.current_device().virtual_ip == *self.local.ip()
    }

    pub fn peers(&self) -> PeersResult {
        let peers = self
            .vnt
            .device_list()
            .into_iter()
            .filter(|peer| peer.virtual_ip != *self.local.ip() && !peer.wireguard)
            .map(|peer| {
                let route = self.vnt.route(&peer.virtual_ip);
                let path = match route.as_ref() {
                    Some(r) if r.is_p2p() => PathKind::Direct,
                    Some(_) => PathKind::Relay,
                    None if self.relay_only => PathKind::Relay,
                    None => PathKind::Unknown,
                };
                PeerEndpoint {
                    underlay_ip: peer.virtual_ip.into(),
                    port: self.local.port(),
                    hostname: peer.name,
                    online: peer.status.is_online(),
                    path,
                    // 9999 is the upstream unmeasured route sentinel.
                    rtt_ms: route
                        .filter(|r| (0..9999).contains(&r.rt))
                        .map(|r| r.rt as f64),
                }
            })
            .collect();
        PeersResult { peers }
    }

    pub async fn send_to(&self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if !self.is_online() || self.vnt.current_device().not_in_network(*peer.ip()) {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        if payload.len() > BUFFER_SIZE - HEAD_LEN - ENCRYPTION_RESERVED - 28 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let raw = udp4::encode(self.local, peer, payload);
        // The callback can receive while VNT fills this header and appends
        // crypto overhead. Only concurrent writers share the scratch buffers.
        let len = HEAD_LEN + raw.len();
        let mut sender = self.tx.lock().await;
        let Sender {
            tx,
            packet,
            scratch,
        } = &mut *sender;
        packet[HEAD_LEN..len].copy_from_slice(&raw);
        tx.send_ip(packet, len, scratch, *peer.ip())
            .map_err(io::Error::other)
    }

    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, u8)> {
        let mut rx = self.rx.lock().await;
        loop {
            let packet = rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
            if let Some((n, peer)) = udp4::receive(&packet, self.local, buf) {
                // VNT's raw-IP callback strips path metadata. Only mark
                // relayed when a direct path is impossible.
                return Ok((n, peer, if self.relay_only { FLAG_RELAY_PATH } else { 0 }));
            }
        }
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.rx.get_mut().close();
        self.vnt.stop();
        let vnt = self.vnt.clone();
        let stopped =
            tokio::task::spawn_blocking(move || vnt.wait_timeout(Duration::from_secs(5))).await?;
        ensure!(stopped, "VNT did not confirm shutdown");
        Ok(())
    }
}
