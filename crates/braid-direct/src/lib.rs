//! Dual-stack Direct transport, independent of the routing engine.
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use tokio::net::UdpSocket;

pub const BRAID_FWMARK: u32 = 0x52a1d;

pub struct DirectTransport {
    socket: UdpSocket,
    dual_stack: bool,
    #[cfg(target_os = "linux")]
    preferred: std::sync::RwLock<std::collections::HashMap<SocketAddr, u32>>,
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
        Ok(Self {
            socket,
            dual_stack,
            #[cfg(target_os = "linux")]
            preferred: Default::default(),
        })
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

    #[cfg(target_os = "linux")]
    pub fn prefer(&self, addr: SocketAddr, index: Option<u32>) {
        set_preferred(&self.preferred, addr, index);
    }

    // Ancillary data applies to just this datagram, including on a shared dual-stack socket.
    #[cfg(target_os = "linux")]
    pub fn try_via(&self, packet: &[u8], addr: SocketAddr, index: u32) -> io::Result<usize> {
        use std::os::fd::AsRawFd;
        try_via_fd(
            self.socket.as_raw_fd(),
            self.dual_stack,
            packet,
            addr,
            index,
        )
    }

    pub async fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        #[cfg(target_os = "linux")]
        if let Some(index) = preferred_index(&self.preferred, addr) {
            loop {
                self.socket.writable().await?;
                match self.socket.try_io(tokio::io::Interest::WRITABLE, || {
                    self.try_via(packet, addr, index)
                }) {
                    Ok(n) => return Ok(n),
                    Err(error) if pinned_send_transient(&error) => continue,
                    // A genuine interface/routing failure falls back to the OS route below.
                    Err(_) => break,
                }
            }
        }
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

#[cfg(target_os = "linux")]
fn set_preferred(
    preferred: &std::sync::RwLock<std::collections::HashMap<SocketAddr, u32>>,
    addr: SocketAddr,
    index: Option<u32>,
) {
    let mut map = preferred.write().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = index {
        map.insert(addr, index);
    } else {
        map.remove(&addr);
    }
}

#[cfg(target_os = "linux")]
fn preferred_index(
    preferred: &std::sync::RwLock<std::collections::HashMap<SocketAddr, u32>>,
    addr: SocketAddr,
) -> Option<u32> {
    preferred
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&addr)
        .copied()
}

#[cfg(target_os = "linux")]
fn pinned_send_transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(target_os = "linux")]
fn try_via_fd(
    fd: std::os::fd::RawFd,
    dual_stack: bool,
    packet: &[u8],
    addr: SocketAddr,
    index: u32,
) -> io::Result<usize> {
    use nix::sys::socket::{sendmsg, ControlMessage, MsgFlags, SockaddrStorage};
    let SocketAddr::V4(v4) = addr else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let dst = SockaddrStorage::from(if dual_stack {
        SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port())
    } else {
        addr
    });
    let info = nix::libc::in_pktinfo {
        ipi_ifindex: index as i32,
        ipi_spec_dst: nix::libc::in_addr { s_addr: 0 },
        ipi_addr: nix::libc::in_addr { s_addr: 0 },
    };
    sendmsg(
        fd,
        &[io::IoSlice::new(packet)],
        &[ControlMessage::Ipv4PacketInfo(&info)],
        MsgFlags::MSG_DONTWAIT,
        Some(&dst),
    )
    .map_err(io::Error::from)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;
    use std::sync::RwLock;
    use std::time::Duration;

    fn loopback_index() -> u32 {
        std::fs::read_to_string("/sys/class/net/lo/ifindex")
            .expect("loopback ifindex")
            .trim()
            .parse()
            .expect("loopback ifindex number")
    }

    #[test]
    fn prefer_tracks_and_removes_interface_mappings() {
        let preferred = RwLock::new(std::collections::HashMap::new());
        let target: SocketAddr = "127.0.0.1:9".parse().unwrap();
        set_preferred(&preferred, target, Some(7));
        assert_eq!(preferred_index(&preferred, target), Some(7));
        set_preferred(&preferred, target, None);
        assert_eq!(preferred_index(&preferred, target), None);
    }

    #[test]
    fn poisoned_lock_does_not_break_prefer_or_lookup() {
        let preferred = RwLock::new(std::collections::HashMap::new());
        let target: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let poisoned = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut guard = preferred.write().unwrap();
                    guard.insert(target, 3);
                    panic!("poison preferred map");
                })
                .join()
        });
        assert!(poisoned.is_err());
        assert_eq!(preferred_index(&preferred, target), Some(3));
        set_preferred(&preferred, target, Some(4));
        assert_eq!(preferred_index(&preferred, target), Some(4));
        set_preferred(&preferred, target, None);
        assert_eq!(preferred_index(&preferred, target), None);
    }

    #[test]
    fn pinned_send_classifies_transient_and_routing_errors() {
        assert!(pinned_send_transient(&io::ErrorKind::WouldBlock.into()));
        assert!(pinned_send_transient(&io::ErrorKind::Interrupted.into()));
        assert!(!pinned_send_transient(&io::ErrorKind::InvalidInput.into()));
        assert!(!pinned_send_transient(&io::ErrorKind::NotFound.into()));
        assert!(!pinned_send_transient(&io::Error::from_raw_os_error(
            nix::libc::ENODEV
        )));
    }

    #[test]
    fn try_via_fd_sends_via_loopback_and_invalid_index_is_routing_error() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target = receiver.local_addr().unwrap();
        let index = loopback_index();
        let n = try_via_fd(sender.as_raw_fd(), false, b"pinned", target, index).unwrap();
        assert_eq!(n, 6);
        let mut buf = [0u8; 16];
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (len, from) = receiver.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"pinned");
        assert_eq!(from, sender.local_addr().unwrap());

        let error = try_via_fd(sender.as_raw_fd(), false, b"bad", target, u32::MAX).unwrap_err();
        assert!(
            !pinned_send_transient(&error),
            "unexpected error: {error:?}"
        );
    }
}
