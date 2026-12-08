use crate::{
    sidecar::{Backend, Underlay},
    udp4,
};
use anyhow::{ensure, Result};
use braid_proto::rpc::StartParams;
use serde::Deserialize;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::sync::mpsc;
use vnt::{
    channel::{punch::PunchModel, sender::IpPacketSender, UseChannelType, BUFFER_SIZE},
    cipher::CipherModel,
    compression::Compressor,
    core::{Config, Vnt},
    protocol::HEAD_LEN,
    vnt_device::DeviceWrite,
    VntCallback,
};

#[derive(Deserialize)]
struct Settings {
    server: SocketAddr,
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

struct VntUdp {
    vnt: Vnt,
    rx: mpsc::Receiver<Vec<u8>>,
    local: SocketAddrV4,
    tx: IpPacketSender,
    packet: Vec<u8>,
    scratch: Vec<u8>,
}

fn launch(settings: Settings, name: String, port: u16) -> Result<VntUdp> {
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
    let config = Config::new(
        settings.token,
        settings.device_id,
        name,
        settings.server.to_string(),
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
        UseChannelType::All,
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
    Ok(VntUdp {
        vnt,
        rx,
        local,
        tx,
        packet: vec![0; BUFFER_SIZE],
        scratch: vec![0; BUFFER_SIZE],
    })
}

pub async fn open(params: &StartParams) -> Result<Backend> {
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
        socket.shutdown().await;
        anyhow::bail!("VNT registration did not assign the requested IPv4 address");
    }
    Ok(Backend {
        addr: socket.local.into(),
        detail: "VNT v1.2.17 (embedded IPv4/UDP)",
        socket: Box::new(socket),
    })
}

pub async fn self_test() -> Result<&'static str> {
    // Keep registration traffic on the host and out of any live VNT network.
    let server = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let mut socket = launch(
        Settings {
            server: server.local_addr()?,
            token: "self-test".into(),
            ip: "10.26.0.2".parse()?,
            device_id: "self-test".into(),
            password: None,
            stun_servers: vec![],
        },
        "self-test".into(),
        7733,
    )?;
    socket.shutdown().await;
    Ok("VNT v1.2.17 custom device initialized; no registration attempted with a live server")
}

#[async_trait::async_trait]
impl Underlay for VntUdp {
    async fn send_to(&mut self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let raw = udp4::encode(self.local, peer, payload);
        // VNT fills its own header and appends crypto overhead in this buffer.
        let len = HEAD_LEN + raw.len();
        self.packet[HEAD_LEN..len].copy_from_slice(&raw);
        self.tx
            .send_ip(&mut self.packet, len, &mut self.scratch, *peer.ip())
            .map_err(io::Error::other)
    }

    async fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let packet = self.rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
            if let Some(result) = udp4::receive(&packet, self.local, buf) {
                return Ok(result);
            }
        }
    }

    async fn shutdown(&mut self) {
        self.vnt.stop();
        let vnt = self.vnt.clone();
        let _ = tokio::task::spawn_blocking(move || vnt.wait_timeout(Duration::from_secs(2))).await;
    }
}
