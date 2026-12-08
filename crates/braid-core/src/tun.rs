use async_trait::async_trait;
use braid_proto::packet::clamp_tcp_mss;
use if_addrs::{get_if_addrs, IfAddr};
use ipnet::Ipv4Net;
use std::{io, net::Ipv4Addr};
use tokio::sync::{mpsc, Mutex};
use tun_rs::{AsyncDevice, DeviceBuilder, Layer};

/// An IP packet device. A successful read returns one complete packet.
/// Read implementations used by the engine must be cancellation safe.
#[async_trait]
pub trait PacketDevice: Send + Sync {
    async fn read_packet(&self, packet: &mut [u8]) -> io::Result<usize>;
    async fn write_packet(&self, packet: &[u8]) -> io::Result<()>;
    fn mtu(&self) -> u16;
}

/// The device half of an in-memory TUN.
pub struct ChannelPacketDevice {
    mtu: u16,
    outbound: Mutex<mpsc::Receiver<Vec<u8>>>,
    inbound: mpsc::Sender<Vec<u8>>,
}

/// The host half of an in-memory TUN.
pub struct ChannelPacketPort {
    mtu: u16,
    outbound: mpsc::Sender<Vec<u8>>,
    inbound: mpsc::Receiver<Vec<u8>>,
}

impl ChannelPacketDevice {
    pub fn new(mtu: u16, capacity: usize) -> (Self, ChannelPacketPort) {
        let (outbound_tx, outbound_rx) = mpsc::channel(capacity);
        let (inbound_tx, inbound_rx) = mpsc::channel(capacity);
        (
            Self {
                mtu,
                outbound: Mutex::new(outbound_rx),
                inbound: inbound_tx,
            },
            ChannelPacketPort {
                mtu,
                outbound: outbound_tx,
                inbound: inbound_rx,
            },
        )
    }
}

impl ChannelPacketPort {
    /// Send a packet from the host into the engine.
    pub async fn send(&self, packet: Vec<u8>) -> io::Result<()> {
        check_packet_size(&packet, self.mtu)?;
        self.outbound
            .send(packet)
            .await
            .map_err(|_| device_closed())
    }

    /// Receive the next packet delivered to the host by the engine.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.inbound.recv().await
    }
}

#[async_trait]
impl PacketDevice for ChannelPacketDevice {
    async fn read_packet(&self, packet: &mut [u8]) -> io::Result<usize> {
        let outbound = self
            .outbound
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(device_closed)?;
        let output = packet.get_mut(..outbound.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "packet buffer is smaller than the packet",
            )
        })?;
        output.copy_from_slice(&outbound);
        Ok(outbound.len())
    }

    async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        check_packet_size(packet, self.mtu)?;
        self.inbound
            .send(packet.to_vec())
            .await
            .map_err(|_| device_closed())
    }

    fn mtu(&self) -> u16 {
        self.mtu
    }
}

pub struct TunDevice {
    device: AsyncDevice,
    mtu: u16,
}

impl TunDevice {
    /// Create and bring up the host L3 interface. Call within a Tokio runtime.
    pub fn new(ip: Ipv4Addr, cidr: Ipv4Net, mtu: u16) -> io::Result<Self> {
        if !cidr.contains(&ip) || !(576..=1500).contains(&mtu) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid TUN address or MTU",
            ));
        }
        if let Some(conflict) = local_ipv4_subnet_conflicts(cidr)?.first() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!(
                    "overlay subnet {cidr} overlaps {} on {}",
                    conflict.subnet, conflict.interface
                ),
            ));
        }

        let builder = DeviceBuilder::new()
            .layer(Layer::L3)
            .ipv4(ip, cidr.prefix_len(), None)
            .mtu(mtu)
            .enable(true);
        // macOS allocates an available utun name.
        #[cfg(target_os = "linux")]
        let builder = builder.name("braid0");
        Ok(Self {
            device: builder.build_async()?,
            mtu,
        })
    }

    pub fn name(&self) -> io::Result<String> {
        self.device.name()
    }
}

#[async_trait]
impl PacketDevice for TunDevice {
    async fn read_packet(&self, packet: &mut [u8]) -> io::Result<usize> {
        self.device.recv(packet).await
    }

    async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        check_packet_size(packet, self.mtu)?;
        if self.device.send(packet).await? != packet.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "partial TUN packet write",
            ));
        }
        Ok(())
    }

    fn mtu(&self) -> u16 {
        self.mtu
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubnetConflict {
    pub interface: String,
    pub subnet: Ipv4Net,
}

pub fn subnets_overlap(left: Ipv4Net, right: Ipv4Net) -> bool {
    left.contains(&right.network()) || right.contains(&left.network())
}

pub fn local_ipv4_subnet_conflicts(overlay: Ipv4Net) -> io::Result<Vec<SubnetConflict>> {
    let mut conflicts = Vec::new();
    for interface in get_if_addrs()? {
        if let IfAddr::V4(addr) = interface.addr {
            let Ok(subnet) = Ipv4Net::with_netmask(addr.ip, addr.netmask) else {
                continue;
            };
            let subnet = subnet.trunc();
            if subnets_overlap(overlay, subnet) {
                conflicts.push(SubnetConflict {
                    interface: interface.name,
                    subnet,
                });
            }
        }
    }
    Ok(conflicts)
}

/// Applied at both packet-device boundaries; SYN data and IP addresses stay intact.
pub fn clamp_packet_mss(packet: &mut [u8], mtu: u16) -> bool {
    clamp_tcp_mss(packet, mtu.saturating_sub(40))
}

fn check_packet_size(packet: &[u8], mtu: u16) -> io::Result<()> {
    if packet.is_empty() || packet.len() > usize::from(mtu) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "packet size exceeds device bounds",
        ));
    }
    Ok(())
}

fn device_closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "packet device is closed")
}
