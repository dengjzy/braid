//! Minimal loader for the pinned libzt C ABI (ZeroTierSockets.h at a707ea6).
//! lwIP descriptors are not OS fds and must not be passed to tokio's reactor.
use crate::sidecar::{Backend, Underlay};
use anyhow::{anyhow, ensure, Context, Result};
use braid_proto::rpc::StartParams;
use libloading::Library;
use serde::Deserialize;
use std::{
    ffi::{c_char, c_int, c_short, c_void, CStr, CString},
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::OnceLock,
    time::Duration,
};

const AF_INET: c_int = 2;
const SOCK_DGRAM: c_int = 2;
const ERR_SERVICE: c_int = -2;
const POLLIN: c_short = 1;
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

macro_rules! api {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        struct Api {
            _lib: Library,
            $($name: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }
        impl Api {
            // The library is a trusted part of the component bundle. Only load
            // alongside the executable, never from the CWD or RPC parameters.
            unsafe fn load(path: &std::path::Path) -> Result<Self> {
                let lib = unsafe { Library::new(path) }.context("load libzt")?;
                Ok(Self {
                    $($name: *unsafe { lib.get(concat!(stringify!($name), "\0").as_bytes()) }
                        .with_context(|| concat!("missing libzt symbol: ", stringify!($name)))?,)*
                    _lib: lib,
                })
            }
        }
    }
}

api! {
    zts_init_from_storage(*const c_char) -> c_int;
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
    zts_bsd_sendto(c_int, *const c_void, usize, c_int, *const AddrStorage, u32) -> isize;
    zts_bsd_recvfrom(c_int, *mut c_void, usize, c_int, *mut AddrStorage, *mut u32) -> isize;
    zts_close(c_int) -> c_int;
}

fn bundle_path() -> Result<PathBuf> {
    Ok(
        std::env::current_exe()?.with_file_name(if cfg!(target_os = "macos") {
            "libzt.dylib"
        } else {
            "libzt.so"
        }),
    )
}

fn library(path: PathBuf) -> Result<&'static Api> {
    // libzt starts native threads; never unload code while they could run.
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| unsafe { Api::load(&path) }.map_err(|err| format!("{err:#}")))
        .as_ref()
        .map_err(|err| anyhow!("{err}"))
}

fn check(code: c_int, action: &str) -> Result<()> {
    ensure!(code == 0, "libzt {action} failed ({code})");
    Ok(())
}

#[derive(Deserialize)]
struct Settings {
    network_id: String,
}

struct Node {
    api: &'static Api,
    network: Option<u64>,
}

impl Node {
    async fn start(api: &'static Api) -> Result<Self> {
        // zts_node_get_id returns an error cast to u64 until the service starts.
        check(unsafe { (api.zts_node_start)() }, "node start")?;
        let node = Self { api, network: None };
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
}

impl Drop for Node {
    fn drop(&mut self) {
        unsafe {
            if let Some(id) = self.network {
                (self.api.zts_net_leave)(id);
            }
            (self.api.zts_node_stop)();
        }
    }
}

struct ZtUdp {
    node: Node,
    fd: c_int,
}

impl Drop for ZtUdp {
    fn drop(&mut self) {
        unsafe { (self.node.api.zts_close)(self.fd) };
    }
}

pub async fn open(params: &StartParams) -> Result<Backend> {
    let settings: Settings =
        serde_json::from_value(serde_json::Value::Object(params.driver_config.clone()))
            .map_err(|_| anyhow!("ZeroTier requires a hexadecimal network_id"))?;
    ensure!(
        settings.network_id.len() == 16,
        "ZeroTier network_id must be 16 hexadecimal digits"
    );
    let id =
        u64::from_str_radix(&settings.network_id, 16).context("invalid ZeroTier network_id")?;
    ensure!(
        id != 0 && params.listen_port != 0,
        "ZeroTier requires a nonzero network_id and listen_port"
    );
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
    let mut node = Node::start(api).await?;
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
    // A private network waits for the controller to authorize this member, which can
    // take minutes on a cold controller. Report progress instead of restarting the sidecar.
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
            "ZeroTier network {} has no IPv4 address after {}s; authorize this node in the network's member list",
            settings.network_id,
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
    let socket = ZtUdp { node, fd };
    let ip = CString::new(address.to_string())?;
    check(
        unsafe { (api.zts_bind)(fd, ip.as_ptr(), local.port()) },
        "UDP bind",
    )?;
    check(unsafe { (api.zts_set_blocking)(fd, 0) }, "nonblocking mode")?;
    Ok(Backend {
        addr: local.into(),
        detail: "ZeroTier libzt (embedded IPv4/UDP)",
        socket: Box::new(socket),
    })
}

pub async fn self_test() -> Result<&'static str> {
    let path = bundle_path()?;
    if !path.try_exists()? {
        return Ok("libzt feature built; native library not staged (engine not tested)");
    }
    let node = Node::start(library(path)?).await?;
    let api = node.api;
    let fd = unsafe { (api.zts_socket)(AF_INET, SOCK_DGRAM, 0) };
    ensure!(fd >= 0, "libzt SOCK_DGRAM self-test failed ({fd})");
    let _socket = ZtUdp { node, fd };
    let address = CString::new("0.0.0.0")?;
    check(
        unsafe { (api.zts_bind)(fd, address.as_ptr(), 0) },
        "self-test UDP bind",
    )?;
    Ok("libzt node initialized and lwIP SOCK_DGRAM bound (no network joined)")
}

#[async_trait::async_trait]
impl Underlay for ZtUdp {
    async fn send_to(&mut self, payload: &[u8], peer: SocketAddr) -> io::Result<()> {
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let mut addr = AddrStorage([0; 28]);
        addr.0[0] = 16;
        addr.0[1] = AF_INET as u8;
        addr.0[2..4].copy_from_slice(&peer.port().to_be_bytes());
        addr.0[4..8].copy_from_slice(&peer.ip().octets());
        let sent = unsafe {
            (self.node.api.zts_bsd_sendto)(
                self.fd,
                payload.as_ptr().cast(),
                payload.len(),
                0,
                &addr,
                16,
            )
        };
        if sent != payload.len() as isize {
            return Err(io::Error::other(format!("libzt sendto returned {sent}")));
        }
        Ok(())
    }

    async fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let mut poll = PollFd {
                fd: self.fd,
                events: POLLIN,
                revents: 0,
            };
            let ready = unsafe { (self.node.api.zts_bsd_poll)(&mut poll, 1, 0) };
            if ready < 0 && ready != ERR_SERVICE {
                return Err(io::Error::other(format!("libzt poll returned {ready}")));
            }
            if poll.revents & POLLIN != 0 {
                let mut addr = AddrStorage([0; 28]);
                let mut len = addr.0.len() as u32;
                let n = unsafe {
                    (self.node.api.zts_bsd_recvfrom)(
                        self.fd,
                        buf.as_mut_ptr().cast(),
                        buf.len(),
                        0,
                        &mut addr,
                        &mut len,
                    )
                };
                if n >= 0 && n as usize <= buf.len() && len == 16 && addr.0[1] == AF_INET as u8 {
                    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&addr.0[4..8]).unwrap());
                    let port = u16::from_be_bytes(addr.0[2..4].try_into().unwrap());
                    return Ok((n as usize, SocketAddrV4::new(ip, port).into()));
                }
            }
            // No host descriptor is available. Keep the prototype cooperative.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}
