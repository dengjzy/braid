//! Private C ABI. A numeric id is the only cross-call reference. Go may borrow
//! these buffers during a call, and never owns them or calls back into Rust.
use anyhow::{anyhow, bail, ensure, Result};
use braid_proto::{
    ipc::{IpcDatagram, IPC_TOKEN_LEN},
    rpc::PeerEndpoint,
};
use serde::Deserialize;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

#[repr(C)]
#[derive(Default)]
struct Endpoint {
    ip: [u8; 16],
    port: u16,
    family: u8,
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<Endpoint>() == 20);

impl Endpoint {
    fn new(peer: SocketAddr, flags: u8) -> Self {
        let mut ep = Self {
            port: peer.port(),
            flags,
            ..Self::default()
        };
        match peer.ip() {
            IpAddr::V4(ip) => {
                ep.family = 4;
                ep.ip[..4].copy_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                ep.family = 6;
                ep.ip = ip.octets();
            }
        }
        ep
    }

    fn addr(&self) -> Result<SocketAddr> {
        let ip = match self.family {
            4 => IpAddr::V4(Ipv4Addr::new(
                self.ip[0], self.ip[1], self.ip[2], self.ip[3],
            )),
            6 => IpAddr::V6(Ipv6Addr::from(self.ip)),
            _ => bail!("invalid Go channel address family"),
        };
        ensure!(self.port != 0, "invalid Go channel port");
        Ok(SocketAddr::new(ip, self.port))
    }
}

// Corresponds to go/abi.go. C.int is signed 32-bit on both supported targets.
unsafe extern "C" {
    fn BraidGoNew() -> u64;
    fn BraidGoStart(
        id: u64,
        input: *const u8,
        len: u32,
        local: *mut Endpoint,
        error: *mut u8,
        capacity: u32,
    ) -> i32;
    fn BraidGoRead(id: u64, index: u8, output: *mut u8, capacity: u32, src: *mut Endpoint) -> i32;
    fn BraidGoWrite(id: u64, input: *const u8, len: u32, dest: *const Endpoint) -> i32;
    fn BraidGoQuery(id: u64, peers: u8, output: *mut u8, capacity: u32) -> i32;
    fn BraidGoCancel(id: u64) -> i32;
    fn BraidGoRelease(id: u64) -> i32;
}

fn check(rc: i32) -> Result<usize> {
    match rc {
        n if n >= 0 => Ok(n as usize),
        -1 => bail!("Go channel stopped"),
        -2 => bail!("invalid or unsupported Go channel argument"),
        -3 => bail!("Go channel UDP operation failed"),
        -4 => bail!("Go channel status unavailable"),
        -5 => bail!("Go channel internal failure"),
        -6 => bail!("Go channel status exceeds buffer limit"),
        _ => bail!("unknown Go channel error"),
    }
}

#[derive(Deserialize)]
pub(super) struct Snapshot {
    pub online: bool,
    pub detail: String,
    pub key_expiry: Option<String>,
    #[serde(default)]
    pub peers: Vec<PeerEndpoint>,
}

/// A stale id is harmless. Every call looks it up in the Go handle registry.
#[derive(Clone, Copy)]
pub(super) struct Id(u64);

/// Only the lifetime thread owns release. Drop covers failed thread creation
/// and unwinding. Cancellation from other threads only signals the instance.
pub(super) struct Owner(Id);

impl Owner {
    pub fn new() -> Result<Self> {
        // SAFETY: no arguments or borrowed storage.
        let id = unsafe { BraidGoNew() };
        ensure!(id != 0, "could not allocate Go channel");
        Ok(Self(Id(id)))
    }

    pub fn id(&self) -> Id {
        self.0
    }

    pub fn start(&self, input: &[u8]) -> Result<(SocketAddr, u8)> {
        let mut endpoint = Endpoint::default();
        let mut message = [0; 512];
        let length = u32::try_from(input.len())?;
        // SAFETY: caller-owned buffers are disjoint, with their exact lengths.
        let rc = unsafe {
            BraidGoStart(
                self.id().0,
                input.as_ptr(),
                length,
                &mut endpoint,
                message.as_mut_ptr(),
                message.len() as u32,
            )
        };
        if rc < 0 && message[0] != 0 {
            let end = message
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(message.len());
            bail!("{}", String::from_utf8_lossy(&message[..end]));
        }
        let count = check(rc)?;
        ensure!(
            (1..=2).contains(&count),
            "invalid Go channel listener count"
        );
        Ok((endpoint.addr()?, count as u8))
    }

    pub fn release(mut self) -> Result<()> {
        let Id(id) = std::mem::replace(&mut self.0, Id(0));
        // SAFETY: release removes a numeric handle and waits for existing calls.
        check(unsafe { BraidGoRelease(id) })?;
        Ok(())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let Id(id) = self.id();
        if id != 0 {
            // SAFETY: same ownership rule as release, used only on early return.
            unsafe { BraidGoRelease(id) };
        }
    }
}

impl Id {
    pub fn cancel(self) {
        // SAFETY: concurrent cancel is idempotent, including after release.
        unsafe { BraidGoCancel(self.0) };
    }

    pub fn read(self, index: u8, buffer: &mut [u8]) -> Result<IpcDatagram> {
        let mut src = Endpoint::default();
        let cap = u32::try_from(buffer.len())?;
        // SAFETY: exclusive borrows last until ReadFrom returns. No pointers
        // are retained on the Go side, even when the socket is interrupted.
        let n = check(unsafe { BraidGoRead(self.0, index, buffer.as_mut_ptr(), cap, &mut src) })?;
        ensure!(n <= buffer.len(), "invalid Go UDP read size");
        Ok(IpcDatagram {
            token: [0; IPC_TOKEN_LEN],
            flags: src.flags,
            peer_addr: src.addr()?,
            payload: buffer[..n].to_vec(),
        })
    }

    pub fn write(self, bytes: &[u8], peer: SocketAddr, flags: u8) -> Result<usize> {
        let dest = Endpoint::new(peer, flags);
        let len = u32::try_from(bytes.len())?;
        // Empty Rust slices may carry a dangling sentinel such as 0x1, which
        // is not a valid pointer for the Go runtime's stack scanner.
        let payload = if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        // SAFETY: non-null inputs stay borrowed through WriteTo. The ABI
        // accepts a null payload only for a zero-length datagram.
        let n = check(unsafe { BraidGoWrite(self.0, payload, len, &dest) })?;
        ensure!(n == bytes.len(), "short Go UDP write");
        Ok(n)
    }

    pub fn query(self, peers: bool) -> Result<Snapshot> {
        let mut reply = vec![0; if peers { 1 << 20 } else { 4096 }];
        // SAFETY: the output buffer is valid for the stated capacity.
        let n = check(unsafe {
            BraidGoQuery(
                self.0,
                u8::from(peers),
                reply.as_mut_ptr(),
                reply.len() as u32,
            )
        })?;
        ensure!(n <= reply.len(), "invalid Go status size");
        serde_json::from_slice(&reply[..n]).map_err(|_| anyhow!("invalid Go channel status"))
    }
}
