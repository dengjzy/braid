//! Minimal loader for the pinned libzt C ABI (ZeroTierSockets.h at a707ea6).
//! lwIP descriptors are not OS fds and must not be passed to tokio's reactor.
use anyhow::{anyhow, ensure, Context, Result};
use braid_proto::rpc::StartParams;
use libloading::Library;
use serde::Deserialize;
use std::{
    ffi::{c_char, c_int, c_short, c_void, CStr, CString},
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::Duration,
};

const AF_INET: c_int = 2;
const SOCK_DGRAM: c_int = 2;
const ERR_SERVICE: c_int = -2;
const POLLIN: c_short = 1;
const POLL_FAILURE: c_short = 0x004 | 0x008 | 0x200;
const IP_MAX_STR_LEN: usize = 46;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

const NODE_ONLINE: Duration = Duration::from_secs(30);
/// Controller authorization is out of braid's hands, so this is generous on purpose.
const NETWORK_READY: Duration = Duration::from_secs(300);

#[repr(C, align(4))]
struct AddrStorage([u8; 28]);

// ZTCALL is __cdecl. A DLL built with MSVC returns signed int even
// on Win64, while MinGW uses pointer-sized ssize_t. Select the actual
// bundled SDK's signature before ever calling either function.
struct DatagramIo<N> {
    send: unsafe extern "C" fn(c_int, *const c_void, usize, c_int, *const AddrStorage, u32) -> N,
    recv: unsafe extern "C" fn(c_int, *mut c_void, usize, c_int, *mut AddrStorage, *mut u32) -> N,
}

impl<N> DatagramIo<N> {
    unsafe fn load(lib: &Library) -> Result<Self> {
        Ok(Self {
            send: *unsafe { lib.get(b"zts_bsd_sendto\0") }.context("missing libzt sendto")?,
            recv: *unsafe { lib.get(b"zts_bsd_recvfrom\0") }.context("missing libzt recvfrom")?,
        })
    }
}

enum DatagramApi {
    Native(DatagramIo<isize>),
    #[cfg(windows)]
    Msvc(DatagramIo<c_int>),
}

impl DatagramApi {
    unsafe fn load(lib: &Library) -> Result<Self> {
        let width =
            unsafe { lib.get::<unsafe extern "C" fn() -> c_int>(b"zts_braid_ssize_size\0") }
                .context("missing libzt symbol: zts_braid_ssize_size")?;
        match unsafe { width() } as usize {
            n if n == std::mem::size_of::<isize>() => {
                Ok(Self::Native(unsafe { DatagramIo::load(lib) }?))
            }
            #[cfg(windows)]
            4 => Ok(Self::Msvc(unsafe { DatagramIo::load(lib) }?)),
            _ => anyhow::bail!("libzt ABI mismatch: unsupported ssize_t size"),
        }
    }

    fn send(&self, fd: c_int, payload: &[u8], addr: &AddrStorage) -> isize {
        let data = payload.as_ptr().cast();
        let size = payload.len();
        // The caller has initialized exactly the 16-byte IPv4 sockaddr.
        unsafe {
            match self {
                Self::Native(io) => (io.send)(fd, data, size, 0, addr, 16),
                #[cfg(windows)]
                Self::Msvc(io) => (io.send)(fd, data, size, 0, addr, 16) as isize,
            }
        }
    }

    fn recv(&self, fd: c_int, buf: &mut [u8], addr: &mut AddrStorage) -> (isize, u32) {
        let data = buf.as_mut_ptr().cast();
        let size = buf.len();
        let mut len = addr.0.len() as u32;
        // Pass the complete initialized storage capacity; libzt writes back
        // the actual address length, which the caller validates before use.
        let n = unsafe {
            match self {
                Self::Native(io) => (io.recv)(fd, data, size, 0, addr, &mut len),
                #[cfg(windows)]
                Self::Msvc(io) => (io.recv)(fd, data, size, 0, addr, &mut len) as isize,
            }
        };
        (n, len)
    }
}

macro_rules! api {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) -> $ret,)*
            datagram: DatagramApi,
        }
        impl Api {
            unsafe fn load(lib: &'static Library) -> Result<Self> {
                Ok(Self {
                    $($name: *unsafe { lib.get(concat!(stringify!($name), "\0").as_bytes()) }
                        .with_context(|| concat!("missing libzt symbol: ", stringify!($name),
                            " (requires Braid's patched libzt)"))?,)*
                    datagram: unsafe { DatagramApi::load(lib) }?,
                })
            }
        }
    }
}

api! {
    // Required by the staging patch. Stock a707ea6 can segfault on
    // immediate reuse because zts_node_stop only requests termination.
    zts_braid_node_join() -> c_int;
    zts_init_from_storage(*const c_char) -> c_int;
    zts_init_allow_net_cache(u32) -> c_int;
    zts_init_allow_port_mapping(u32) -> c_int;
    zts_node_start() -> c_int;
    zts_node_get_id() -> u64;
    zts_node_is_online() -> c_int;
    zts_node_stop() -> c_int;
    zts_net_join(u64) -> c_int;
    zts_net_leave(u64) -> c_int;
    zts_net_transport_is_ready(u64) -> c_int;
    zts_addr_get_str(u64, u32, *mut c_char, u32) -> c_int;
    zts_socket(c_int, c_int, c_int) -> c_int;
    zts_bind(c_int, *const c_char, u16) -> c_int;
    zts_set_blocking(c_int, c_int) -> c_int;
    zts_bsd_poll(*mut PollFd, u32, c_int) -> c_int;
    zts_close(c_int) -> c_int;
}

fn library_name() -> &'static str {
    if cfg!(windows) {
        "libzt.dll"
    } else if cfg!(target_os = "macos") {
        "libzt.dylib"
    } else {
        "libzt.so"
    }
}

fn bundle_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(library_name()))
}

// The lease serializes loading. Pin the module before symbol validation.
// Even a rejected stock build can start a thread in its global constructors.
// A missing bundle can be added and retried. Replace a loaded one on restart.
fn library(path: PathBuf) -> Result<&'static Api> {
    static MODULE: OnceLock<Library> = OnceLock::new();
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let lib = if let Some(lib) = MODULE.get() {
        lib
    } else {
        ensure!(
            path.is_file(),
            "libzt is unavailable: stage {} beside the Braid executable",
            library_name()
        );
        #[cfg(unix)]
        let lib = unsafe { Library::new(&path) }.context("load bundled libzt")?;
        #[cfg(windows)]
        let lib: Library = {
            use libloading::os::windows::{
                Library as WinLibrary, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            };
            // Restrict dependency lookup too. Never load DLLs from the
            // working directory, PATH or the channel's state directory.
            unsafe {
                WinLibrary::load_with_flags(
                    &path,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .context("load bundled libzt.dll")?
            .into()
        };
        MODULE.get_or_init(|| lib)
    };
    let api = unsafe { Api::load(lib) }?;
    Ok(API.get_or_init(|| api))
}

fn check(code: c_int, action: &str) -> Result<()> {
    ensure!(code == 0, "libzt {action} failed ({code})");
    Ok(())
}

#[derive(Deserialize)]
struct Settings {
    network_id: String,
}

// libzt has one process-wide node. The guard covers init, pending
// authorization and cleanup. It is never taken for loopback mocks.
static IN_USE: AtomicBool = AtomicBool::new(false);

struct Lease {
    reusable: bool,
}

impl Lease {
    fn acquire() -> Result<Self> {
        ensure!(
            IN_USE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "libzt already active or previous shutdown unconfirmed"
        );
        Ok(Self { reusable: true })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // An unconfirmed stop quarantines the old process-global node.
        if self.reusable {
            IN_USE.store(false, Ordering::Release);
        }
    }
}

struct Node {
    api: &'static Api,
    network: Option<u64>,
    active: bool,
    lease: Lease,
}

impl Node {
    async fn start(api: &'static Api, mut lease: Lease) -> Result<Self> {
        // Never auto-join networks left in storage by another configuration
        // or ask the local gateway to create port mappings.
        check(
            unsafe { (api.zts_init_allow_net_cache)(0) },
            "disable cached network joins",
        )?;
        check(
            unsafe { (api.zts_init_allow_port_mapping)(0) },
            "disable port mappings",
        )?;
        check(unsafe { (api.zts_node_start)() }, "node start")?;
        lease.reusable = false;
        let node = Self {
            api,
            network: None,
            active: true,
            lease,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let id = unsafe { (api.zts_node_get_id)() };
                if (1..(1 << 40)).contains(&id) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .context("libzt node did not initialize")?;
        Ok(node)
    }

    fn stop(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let left = self
            .network
            .take()
            .map(|id| unsafe { (self.api.zts_net_leave)(id) })
            .unwrap_or_default();
        // A canceled start may run before the SDK's service thread has set
        // its running bit. Retry only the documented service-not-ready code.
        let start = std::time::Instant::now();
        let result = loop {
            let rc = unsafe { (self.api.zts_node_stop)() };
            if rc != ERR_SERVICE || start.elapsed() >= Duration::from_secs(2) {
                break rc;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        self.active = false;
        check(result, "node stop")?;
        // The service thread owns the native sockets and deletes the
        // process-global service. Do not release the lease until it exits.
        check(
            unsafe { (self.api.zts_braid_node_join)() },
            "join service thread",
        )?;
        self.lease.reusable = true;
        check(left, "network leave")
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub struct Engine {
    node: Node,
    fd: c_int,
    local: SocketAddrV4,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub async fn open(params: &StartParams) -> Result<Engine> {
    let settings: Settings =
        serde_json::from_value(serde_json::Value::Object(params.driver_config.clone()))
            .map_err(|_| anyhow!("ZeroTier requires a hexadecimal network_id"))?;
    ensure!(
        settings.network_id.len() == 16
            && settings.network_id.bytes().all(|b| b.is_ascii_hexdigit()),
        "ZeroTier network_id must be 16 hexadecimal digits"
    );
    let id =
        u64::from_str_radix(&settings.network_id, 16).context("invalid ZeroTier network_id")?;
    ensure!(
        id != 0 && params.listen_port != 0,
        "ZeroTier requires a nonzero network_id and listen_port"
    );
    let lease = Lease::acquire()?;
    let api = library(bundle_path()?)?;
    ensure!(!params.state_dir.is_empty(), "ZeroTier requires state_dir");
    let state = CString::new(params.state_dir.as_str()).context("invalid ZeroTier state_dir")?;
    tokio::fs::create_dir_all(&params.state_dir)
        .await
        .context("create ZeroTier state directory")?;
    check(
        unsafe { (api.zts_init_from_storage)(state.as_ptr()) },
        "init from storage",
    )?;
    let mut node = Node::start(api, lease).await?;
    let mut ip = [0; IP_MAX_STR_LEN];
    tokio::time::timeout(NODE_ONLINE, async {
        while unsafe { (api.zts_node_is_online)() } != 1 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("libzt node never came online")?;
    check(unsafe { (api.zts_net_join)(id) }, "network join")?;
    node.network = Some(id);
    // A private controller can take minutes to authorize a new node.
    let authorized = tokio::time::timeout(NETWORK_READY, async {
        loop {
            if unsafe { (api.zts_net_transport_is_ready)(id) } == 1
                && unsafe {
                    (api.zts_addr_get_str)(id, AF_INET as u32, ip.as_mut_ptr(), ip.len() as u32)
                } == 0
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    if authorized.is_err() {
        anyhow::bail!(
            "ZeroTier network has no IPv4 address after {}s (check node authorization)",
            NETWORK_READY.as_secs()
        );
    }
    let ip = ip.iter().map(|&c| c as u8).collect::<Vec<_>>();
    let address = CStr::from_bytes_until_nul(&ip)?
        .to_str()?
        .parse::<Ipv4Addr>()?;
    let local = SocketAddrV4::new(address, params.listen_port);
    let fd = unsafe { (api.zts_socket)(AF_INET, SOCK_DGRAM, 0) };
    ensure!(fd >= 0, "libzt SOCK_DGRAM failed ({fd})");
    let socket = Engine { node, fd, local };
    let ip = CString::new(address.to_string())?;
    check(
        unsafe { (api.zts_bind)(fd, ip.as_ptr(), local.port()) },
        "UDP bind",
    )?;
    check(unsafe { (api.zts_set_blocking)(fd, 0) }, "nonblocking mode")?;
    Ok(socket)
}

/// Exercise the native node and a userspace UDP socket without joining a
/// network. Run only with a trusted bundle in an isolated test environment.
pub async fn self_test() -> Result<&'static str> {
    let lease = Lease::acquire()?;
    let api = library(bundle_path()?)?;
    let node = Node::start(api, lease).await?;
    let fd = unsafe { (api.zts_socket)(AF_INET, SOCK_DGRAM, 0) };
    ensure!(fd >= 0, "libzt SOCK_DGRAM self-test failed ({fd})");
    let mut socket = Engine {
        node,
        fd,
        local: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
    };
    let address = CString::new("0.0.0.0")?;
    check(
        unsafe { (api.zts_bind)(fd, address.as_ptr(), 0) },
        "self-test UDP bind",
    )?;
    socket.shutdown().await?;
    Ok("libzt node initialized and lwIP SOCK_DGRAM bound (no network joined)")
}

impl Engine {
    pub const DETAIL: &'static str = "ZeroTier libzt (embedded IPv4/UDP)";

    pub fn local_addr(&self) -> SocketAddr {
        self.local.into()
    }

    pub fn is_online(&self) -> bool {
        let api = self.node.api;
        self.node.network.is_some_and(|id| unsafe {
            (api.zts_node_is_online)() == 1 && (api.zts_net_transport_is_ready)(id) == 1
        })
    }

    fn close(&mut self) -> Result<()> {
        let fd = std::mem::replace(&mut self.fd, -1);
        let closed = if fd >= 0 {
            check(unsafe { (self.node.api.zts_close)(fd) }, "socket close")
        } else {
            Ok(())
        };
        // Leave the network and stop the service even on socket errors.
        self.node.stop()?;
        closed
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.close()
    }

    pub async fn send_to(&self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let mut addr = AddrStorage([0; 28]);
        addr.0[0] = 16;
        addr.0[1] = AF_INET as u8;
        addr.0[2..4].copy_from_slice(&peer.port().to_be_bytes());
        addr.0[4..8].copy_from_slice(&peer.ip().octets());
        let sent = self.node.api.datagram.send(self.fd, payload, &addr);
        if sent != payload.len() as isize {
            return Err(io::Error::other(format!("libzt sendto returned {sent}")));
        }
        Ok(())
    }

    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, u8)> {
        loop {
            let mut poll = PollFd {
                fd: self.fd,
                events: POLLIN,
                revents: 0,
            };
            let ready = unsafe { (self.node.api.zts_bsd_poll)(&mut poll, 1, 0) };
            if ready < 0 || poll.revents & POLL_FAILURE != 0 {
                return Err(io::Error::other(format!("libzt poll returned {ready}")));
            }
            if poll.revents & POLLIN != 0 {
                let mut addr = AddrStorage([0; 28]);
                let (n, len) = self.node.api.datagram.recv(self.fd, buf, &mut addr);
                if n < 0 {
                    return Err(io::Error::other(format!("libzt recvfrom returned {n}")));
                }
                if n as usize <= buf.len() && len == 16 && addr.0[1] == AF_INET as u8 {
                    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&addr.0[4..8]).unwrap());
                    let port = u16::from_be_bytes(addr.0[2..4].try_into().unwrap());
                    return Ok((n as usize, SocketAddrV4::new(ip, port).into(), 0));
                }
            }
            // lwIP descriptors cannot be registered with the OS reactor.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_layout_and_exclusive_lease() {
        assert_eq!(std::mem::size_of::<PollFd>(), 8);
        assert_eq!(std::mem::size_of::<AddrStorage>(), 28);
        assert_eq!(std::mem::align_of::<AddrStorage>(), 4);
        let lease = Lease::acquire().unwrap();
        assert!(Lease::acquire().is_err());
        drop(lease);
        assert!(Lease::acquire().is_ok());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "use scripts/test-libzt.sh with the pinned patched local shared library"]
    async fn joined_native_restarts() -> Result<()> {
        use std::fs;
        for kind in ["net", "user"] {
            let current = fs::read_link(format!("/proc/self/ns/{kind}"))?;
            ensure!(
                current != PathBuf::from(std::env::var(format!("OUTSIDE_{kind}"))?),
                "requires private network and user namespaces"
            );
        }
        let interfaces = fs::read_to_string("/proc/net/dev")?;
        let names: Vec<_> = interfaces
            .lines()
            .skip(2)
            .filter_map(|line| line.split_once(':').map(|item| item.0.trim()))
            .collect();
        ensure!(names == ["lo"], "requires isolated loopback only");
        ensure!(std::env::current_dir()? == PathBuf::from(std::env::var("HOME")?));
        for path in [
            "/networks.d",
            "/peers.d",
            "/roots",
            "/var/run/minissdpd.sock",
        ] {
            ensure!(
                matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound),
                "ambient SDK state is not allowed"
            );
        }
        fn sample() -> Result<(usize, usize, usize)> {
            let threads = fs::read_dir("/proc/self/task")?.count();
            let sockets = fs::read_dir("/proc/self/fd")?
                .filter_map(|fd| fs::read_link(fd.ok()?.path()).ok())
                .filter(|link| link.to_string_lossy().starts_with("socket:["))
                .count();
            let fds = fs::read_dir("/proc/self/fd")?.count();
            Ok((threads, sockets, fds))
        }
        fn memory() -> Result<String> {
            Ok(fs::read_to_string("/proc/self/status")?
                .lines()
                .filter(|s| s.starts_with("VmSize:") || s.starts_with("VmRSS:"))
                .collect::<Vec<_>>()
                .join(" "))
        }
        let before = sample()?;
        println!(
            "initial threads, sockets, descriptors {before:?} {}",
            memory()?
        );
        // Drop a start future at its first suspension point, before the SDK
        // has necessarily entered its service loop. No lease may be stranded.
        for _ in 0..5 {
            tokio::select! {
                biased;
                result = self_test() => { result?; }
                _ = std::future::ready(()) => {}
            }
            ensure!(
                sample()?.1 == before.1,
                "leaked socket during startup cancellation"
            );
        }
        println!("5 startup cancellations completed");
        let mut warm = None;
        for round in 1..=100 {
            self_test()
                .await
                .with_context(|| format!("native restart {round}"))?;
            let counts = sample()?;
            ensure!(counts.1 == before.1, "leaked socket at {round}: {counts:?}");
            // lwIP and the built-in metrics library keep process-wide
            // runtime threads. No per-node resources may accumulate.
            if round == 5 {
                warm = Some(counts);
            }
            if round % 20 == 0 {
                let (threads, _, fds) = warm.unwrap();
                println!(
                    "round {round} threads, sockets, descriptors {counts:?} {}",
                    memory()?
                );
                ensure!(
                    counts.0 <= threads + 1 && counts.2 <= fds,
                    "resource growth at {round}"
                );
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let after = sample()?;
        println!(
            "post-stop threads, sockets, descriptors {after:?} {}",
            memory()?
        );
        ensure!(after.1 == before.1);
        Ok(())
    }
}
