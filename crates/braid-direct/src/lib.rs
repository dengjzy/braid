//! Dual-stack Direct transport, independent of the routing engine.
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use tokio::net::UdpSocket;

pub const BRAID_FWMARK: u32 = 0x52a1d;

pub struct DirectTransport {
    socket: UdpSocket,
    dual_stack: bool,
}

impl DirectTransport {
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let dual_stack = addr.ip() == Ipv6Addr::UNSPECIFIED;
        let socket = if dual_stack {
            let socket = socket2::Socket::new(
                socket2::Domain::IPV6,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )?;
            socket.set_only_v6(false)?;
            socket.set_nonblocking(true)?;
            socket.bind(&addr.into())?;
            UdpSocket::from_std(socket.into())?
        } else {
            UdpSocket::bind(addr).await?
        };
        #[cfg(target_os = "linux")]
        if let Err(error) = socket2::SockRef::from(&socket).set_mark(BRAID_FWMARK) {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
        }
        Ok(Self { socket, dual_stack })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    #[cfg(target_os = "macos")]
    pub fn bind_to_interface(&self, if_index: Option<NonZeroU32>) -> io::Result<()> {
        let socket = socket2::SockRef::from(&self.socket);
        if self.local_addr()?.is_ipv6() {
            // XNU routes AF_INET6 UDP options through ip6_ctloutput.
            // IPV6_BOUND_IF pins the shared PCB, including v4-mapped traffic.
            socket.bind_device_by_index_v6(if_index)?;
        } else {
            socket.bind_device_by_index_v4(if_index)?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn bind_to_interface(&self, _if_index: Option<NonZeroU32>) -> io::Result<()> {
        Ok(())
    }

    pub async fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        let addr = match addr {
            SocketAddr::V4(ipv4) if self.dual_stack => {
                SocketAddr::new(ipv4.ip().to_ipv6_mapped().into(), ipv4.port())
            }
            addr => addr,
        };
        self.socket.send_to(packet, addr).await
    }

    pub async fn recv_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let (len, addr) = self.socket.recv_from(buffer).await?;
        let addr = match addr {
            SocketAddr::V6(ipv6) => ipv6
                .ip()
                .to_ipv4_mapped()
                .map_or(addr, |ip| SocketAddr::new(ip.into(), ipv6.port())),
            addr => addr,
        };
        Ok((len, addr))
    }
}
