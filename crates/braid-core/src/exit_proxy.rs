//! TCP proxies at the two ends of an encrypted overlay connection.

use ipnet::Ipv4Net;
use std::collections::HashMap;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{
    copy_bidirectional, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
    BufReader, ReadBuf,
};
use tokio::net::{lookup_host, TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout, Instant};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_HTTP_HEAD: u64 = 32 * 1024;
const MAX_CONNECTIONS: usize = 256;
const MAX_CONNECTIONS_PER_PEER: usize = 64;

struct ListenerTask {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl ListenerTask {
    fn start<F, T>(listener: TcpListener, serve: F) -> io::Result<Self>
    where
        F: Fn(TcpStream, SocketAddr) -> T + Send + 'static,
        T: Future<Output = io::Result<()>> + Send + 'static,
    {
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            // Dropping this set cancels established tunnels as well as pending handshakes.
            let mut connections = JoinSet::new();
            let active_peers = Arc::new(Mutex::new(HashMap::<IpAddr, usize>::new()));
            loop {
                tokio::select! {
                    result = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                        match result {
                            Ok((client, peer)) => {
                                let ip = peer.ip().to_canonical();
                                let admitted = {
                                    let mut counts = active_peers
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let count = counts.entry(ip).or_insert(0);
                                    if *count >= MAX_CONNECTIONS_PER_PEER {
                                        false
                                    } else {
                                        *count += 1;
                                        true
                                    }
                                };
                                if admitted {
                                    let guard = PeerConnectionGuard {
                                        ip,
                                        active: active_peers.clone(),
                                    };
                                    let connection = serve(client, peer);
                                    connections.spawn(async move {
                                        let _guard = guard;
                                        connection.await
                                    });
                                } else {
                                    tracing::warn!(%addr, %ip, "exit proxy peer connection limit reached");
                                    drop(client);
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%addr, %error, "exit proxy accept failed");
                                sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Ok(Self { addr, task })
    }

    async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct PeerConnectionGuard {
    ip: IpAddr,
    active: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for PeerConnectionGuard {
    fn drop(&mut self) {
        let mut counts = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(count) = counts.get_mut(&self.ip) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            counts.remove(&self.ip);
        }
    }
}

pub struct ExitProxyServer(ListenerTask);

impl ExitProxyServer {
    pub async fn bind(addr: SocketAddr, allowed_cidr: Ipv4Net) -> io::Result<Self> {
        Self::bind_with_options(addr, allowed_cidr, false).await
    }

    pub async fn bind_with_options(
        addr: SocketAddr,
        allowed_cidr: Ipv4Net,
        allow_loopback_upstream: bool,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let policy = UpstreamPolicy {
            overlay: allowed_cidr,
            listener: listener.local_addr()?,
            allow_loopback_upstream,
            allow_private: false,
        };
        let task = ListenerTask::start(listener, move |client, peer| async move {
            if matches!(peer.ip().to_canonical(), IpAddr::V4(ip) if allowed_cidr.contains(&ip)) {
                serve_client(client, policy).await?;
            }
            Ok(())
        })?;
        Ok(Self(task))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.0.addr
    }

    pub async fn shutdown(self) {
        self.0.shutdown().await;
    }
}

pub struct LocalExitForwarder(ListenerTask);

impl LocalExitForwarder {
    /// Prefer `addr` and use a kernel-assigned loopback port if it is occupied.
    pub async fn bind(
        addr: SocketAddr,
        target: watch::Receiver<Option<SocketAddr>>,
    ) -> io::Result<Self> {
        if !addr.ip().to_canonical().is_loopback() {
            return Err(invalid("local exit forwarder must bind loopback"));
        }
        let listener = match TcpListener::bind(addr).await {
            Err(error) if error.kind() == ErrorKind::AddrInUse && addr.port() != 0 => {
                let mut fallback = addr;
                fallback.set_port(0);
                let listener = TcpListener::bind(fallback).await?;
                let bound = listener.local_addr()?;
                tracing::info!(preferred = %addr, %bound, "local exit proxy port in use");
                listener
            }
            result => result?,
        };
        let local = listener.local_addr()?;
        let task = ListenerTask::start(listener, move |mut client, _peer| {
            let target = *target.borrow();
            async move {
                if let Some(target) = target.filter(|target| *target != local) {
                    let mut exit = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(target)).await??;
                    copy_bidirectional_with_idle_timeout(&mut client, &mut exit).await?;
                }
                Ok(())
            }
        })?;
        Ok(Self(task))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.0.addr
    }

    pub async fn shutdown(self) {
        self.0.shutdown().await;
    }
}

#[derive(Clone, Copy)]
struct UpstreamPolicy {
    overlay: Ipv4Net,
    listener: SocketAddr,
    allow_loopback_upstream: bool,
    allow_private: bool,
}

impl UpstreamPolicy {
    fn permits(self, addr: SocketAddr) -> bool {
        let ip = addr.ip().to_canonical();
        if ip == self.listener.ip().to_canonical() && addr.port() == self.listener.port() {
            return false;
        }
        match ip {
            IpAddr::V4(ip) => self.permits_ipv4(ip),
            IpAddr::V6(ip) => self.permits_ipv6(ip),
        }
    }

    fn permits_ipv4(self, ip: Ipv4Addr) -> bool {
        let [first, second, third, _last] = ip.octets();
        if ip.is_unspecified() || first == 0 {
            return false;
        }
        if ip.is_loopback() {
            return self.allow_loopback_upstream;
        }
        if self.overlay.contains(&ip) {
            return false;
        }
        // Link-local (including cloud IMDS), multicast, broadcast and reserved ranges.
        if ip.is_link_local()
            || ip.is_multicast()
            || ip.is_broadcast()
            || first >= 240
            || (first == 192 && second == 0 && third == 0)
            || (first == 198 && matches!(second, 18 | 19))
            || (first == 192 && second == 0 && third == 2)
            || (first == 198 && second == 51 && third == 100)
            || (first == 203 && second == 0 && third == 113)
        {
            return false;
        }
        let private_or_shared = first == 10
            || (first == 172 && (16..=31).contains(&second))
            || (first == 192 && second == 168)
            || (first == 100 && (64..=127).contains(&second));
        if private_or_shared {
            return self.allow_private;
        }
        true
    }

    fn permits_ipv6(self, ip: Ipv6Addr) -> bool {
        let segments = ip.segments();
        if ip.is_unspecified() {
            return false;
        }
        if ip.is_loopback() {
            return self.allow_loopback_upstream;
        }
        // AWS IPv6 IMDS is always denied, even when private destinations are allowed.
        if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
            return false;
        }
        // Deprecated IPv4-compatible addresses.
        if segments[..6] == [0, 0, 0, 0, 0, 0] {
            return false;
        }
        // IPv6 link-local, multicast, documentation, and deprecated site-local ranges.
        if segments[0] & 0xffc0 == 0xfe80
            || ip.is_multicast()
            || (segments[0] == 0x2001 && segments[1] == 0x0db8)
            || segments[0] & 0xffc0 == 0xfec0
        {
            return false;
        }
        // Unique local addresses (fc00::/7).
        if segments[0] & 0xfe00 == 0xfc00 {
            return self.allow_private;
        }
        if let Some(ipv4) = ip.to_ipv4_mapped() {
            return self.permits_ipv4(ipv4);
        }
        true
    }

    async fn connect(self, host: &str, port: u16) -> io::Result<TcpStream> {
        // Filter the resolved sockets and connect to those exact addresses. A second
        // DNS lookup between validation and connect could return an overlay address.
        let targets: Vec<_> = lookup_host((host, port))
            .await?
            .filter(|addr| self.permits(*addr))
            .collect();
        if targets.is_empty() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "upstream denied",
            ));
        }
        TcpStream::connect(targets.as_slice()).await
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, message)
}

async fn serve_client(client: TcpStream, policy: UpstreamPolicy) -> io::Result<()> {
    let mut client = BufReader::new(client);
    let mut upstream = timeout(HANDSHAKE_TIMEOUT, async {
        let mut first = [0];
        if client.get_ref().peek(&mut first).await? == 0 {
            return Err(io::Error::from(ErrorKind::UnexpectedEof));
        }
        if first[0] == 5 {
            socks_connect(&mut client, policy).await
        } else {
            http_connect(&mut client, policy).await
        }
    })
    .await??;
    // The reader retains payload pipelined with the HTTP or SOCKS handshake.
    copy_bidirectional_with_idle_timeout(&mut client, &mut upstream).await?;
    Ok(())
}

struct ActivityStream<S> {
    inner: S,
    last_activity: Arc<Mutex<Instant>>,
}

impl<S> ActivityStream<S> {
    fn touch(&self) {
        *self
            .last_activity
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Instant::now();
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ActivityStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(&result, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            this.touch();
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ActivityStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if matches!(&result, Poll::Ready(Ok(written)) if *written > 0) {
            this.touch();
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_flush(cx);
        if matches!(&result, Poll::Ready(Ok(()))) {
            this.touch();
        }
        result
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

async fn copy_bidirectional_with_idle_timeout<A, B>(a: &mut A, b: &mut B) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let mut a = ActivityStream {
        inner: a,
        last_activity: last_activity.clone(),
    };
    let mut b = ActivityStream {
        inner: b,
        last_activity: last_activity.clone(),
    };
    let copy = copy_bidirectional(&mut a, &mut b);
    tokio::pin!(copy);
    loop {
        let elapsed = last_activity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .elapsed();
        if elapsed >= IDLE_TIMEOUT {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "exit proxy connection idle timeout",
            ));
        }
        tokio::select! {
            result = &mut copy => return result.map(|_| ()),
            _ = sleep(IDLE_TIMEOUT - elapsed) => {}
        }
    }
}

async fn socks_error(client: &mut BufReader<TcpStream>, code: u8) -> io::Result<TcpStream> {
    client.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    Err(invalid("SOCKS5 CONNECT rejected"))
}

async fn socks_connect(
    client: &mut BufReader<TcpStream>,
    policy: UpstreamPolicy,
) -> io::Result<TcpStream> {
    let _version = client.read_u8().await?;
    let mut methods = vec![0; usize::from(client.read_u8().await?)];
    client.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        client.write_all(&[5, 0xff]).await?;
        return Err(invalid("SOCKS5 requires no-auth method"));
    }
    client.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    client.read_exact(&mut request).await?;
    if request[0] != 5 || request[2] != 0 {
        return socks_error(client, 1).await;
    }
    if request[1] != 1 {
        return socks_error(client, 7).await;
    }
    let host = match request[3] {
        1 => Ipv4Addr::from(client.read_u32().await?).to_string(),
        4 => Ipv6Addr::from(client.read_u128().await?).to_string(),
        3 => {
            let mut name = vec![0; usize::from(client.read_u8().await?)];
            client.read_exact(&mut name).await?;
            match String::from_utf8(name) {
                Ok(name) if !name.is_empty() => name,
                _ => return socks_error(client, 4).await,
            }
        }
        _ => return socks_error(client, 8).await,
    };
    let port = client.read_u16().await?;
    let upstream = match policy.connect(&host, port).await {
        Ok(upstream) => upstream,
        Err(error) => {
            let code = match error.kind() {
                ErrorKind::PermissionDenied => 2,
                ErrorKind::ConnectionRefused => 5,
                _ => 4,
            };
            return socks_error(client, code).await;
        }
    };
    let addr = upstream.local_addr()?;
    let mut reply = vec![5, 0, 0];
    match addr.ip() {
        IpAddr::V4(ip) => {
            reply.push(1);
            reply.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            reply.push(4);
            reply.extend_from_slice(&ip.octets());
        }
    }
    reply.extend_from_slice(&addr.port().to_be_bytes());
    client.write_all(&reply).await?;
    Ok(upstream)
}

async fn read_http_head(client: &mut BufReader<TcpStream>) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut limited = client.take(MAX_HTTP_HEAD);
    loop {
        let start = head.len();
        limited.read_until(b'\n', &mut head).await?;
        let line = &head[start..];
        if line == b"\r\n" {
            return Ok(head);
        }
        if !line.ends_with(b"\r\n") {
            return Err(invalid("incomplete or oversized HTTP proxy request"));
        }
    }
}

struct HttpRequest {
    host: String,
    port: u16,
    origin_head: Option<Vec<u8>>,
}

fn authority(authority: &str, default_port: Option<u16>) -> io::Result<(&str, u16)> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest
            .split_once(']')
            .ok_or(invalid("unclosed IPv6 address"))?;
        host.parse::<Ipv6Addr>()
            .map_err(|_| invalid("invalid IPv6 address"))?;
        (host, suffix)
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        let (host, suffix) = authority.split_at(end);
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err(invalid("invalid upstream host"));
        }
        (host, suffix)
    };
    let port = if port.is_empty() {
        default_port.ok_or(invalid("missing upstream port"))?
    } else {
        port.strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .ok_or(invalid("invalid upstream port"))?
    };
    Ok((host, port))
}

fn http_request(head: &[u8]) -> io::Result<HttpRequest> {
    let mut lines = head.split(|byte| *byte == b'\n');
    let line = std::str::from_utf8(lines.next().unwrap_or_default())
        .map_err(|_| invalid("invalid HTTP request line"))?
        .strip_suffix('\r')
        .ok_or(invalid("invalid HTTP line ending"))?;
    if line.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid("invalid HTTP request line"));
    }
    let mut parts = line.split(' ');
    let method = parts.next().unwrap_or_default();
    let target = parts.next().ok_or(invalid("missing HTTP request target"))?;
    let version = parts.next().ok_or(invalid("missing HTTP version"))?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") || parts.next().is_some() || method.is_empty() {
        return Err(invalid("invalid HTTP request line"));
    }
    if method == "CONNECT" {
        let (host, port) = authority(target, None)?;
        return Ok(HttpRequest {
            host: host.to_owned(),
            port,
            origin_head: None,
        });
    }

    let url = target
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
        .map(|_| &target[7..])
        .ok_or(invalid("expected an absolute HTTP URL"))?;
    let end = url.find(['/', '?', '#']).unwrap_or(url.len());
    let (hostport, path) = url.split_at(end);
    let (host, port) = authority(hostport, Some(80))?;
    let path = path.split('#').next().unwrap_or_default();
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut origin =
        format!("{method} {slash}{path} {version}\r\nHost: {hostport}\r\n").into_bytes();
    for line in lines {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let colon = line
            .iter()
            .position(|b| *b == b':')
            .ok_or(invalid("invalid HTTP header"))?;
        let name = &line[..colon];
        if name.is_empty() || name.iter().any(|b| !b.is_ascii_graphic()) {
            return Err(invalid("invalid HTTP field name"));
        }
        if line[colon + 1..]
            .iter()
            .any(|&b| b.is_ascii_control() && b != b'\t')
        {
            return Err(invalid("invalid HTTP field value"));
        }
        if [
            b"host".as_slice(),
            b"connection",
            b"proxy-connection",
            b"proxy-authorization",
        ]
        .iter()
        .any(|field| name.eq_ignore_ascii_case(field))
        {
            continue;
        }
        origin.extend_from_slice(line);
        origin.extend_from_slice(b"\r\n");
    }
    // A subsequent proxy request can choose a different origin.
    origin.extend_from_slice(b"Connection: close\r\n\r\n");
    Ok(HttpRequest {
        host: host.to_owned(),
        port,
        origin_head: Some(origin),
    })
}

async fn http_connect(
    client: &mut BufReader<TcpStream>,
    policy: UpstreamPolicy,
) -> io::Result<TcpStream> {
    let request = match read_http_head(client)
        .await
        .and_then(|head| http_request(&head))
    {
        Ok(request) => request,
        Err(error) => {
            client
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
                .await?;
            return Err(error);
        }
    };
    let mut upstream = match policy.connect(&request.host, request.port).await {
        Ok(upstream) => upstream,
        Err(error) => {
            let status = if error.kind() == ErrorKind::PermissionDenied {
                "403 Forbidden"
            } else {
                "502 Bad Gateway"
            };
            client
                .write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").as_bytes())
                .await?;
            return Err(error);
        }
    };
    if let Some(head) = request.origin_head {
        upstream.write_all(&head).await?;
    } else {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
    }
    Ok(upstream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_policy_checks_mapped_addresses_and_denies_its_own_listener() {
        let policy = UpstreamPolicy {
            overlay: "10.173.0.0/24".parse().unwrap(),
            listener: "127.0.0.1:7736".parse().unwrap(),
            allow_loopback_upstream: true,
            allow_private: false,
        };
        for blocked in [
            "10.173.0.1:80",
            "[::ffff:10.173.0.1]:80",
            "[::ffff:127.0.0.1]:7736",
        ] {
            assert!(!policy.permits(blocked.parse().unwrap()));
        }
        assert!(policy.permits("127.0.0.1:8000".parse().unwrap()));
        assert!(policy.permits("1.1.1.1:80".parse().unwrap()));
    }

    #[test]
    fn upstream_policy_blocks_imds_private_reserved_and_mapped_addresses() {
        let policy = UpstreamPolicy {
            overlay: "10.173.0.0/24".parse().unwrap(),
            listener: "127.0.0.1:7736".parse().unwrap(),
            allow_loopback_upstream: false,
            allow_private: false,
        };
        for blocked in [
            "169.254.169.254:80",
            "10.0.0.1:80",
            "172.16.0.1:80",
            "192.168.1.1:80",
            "100.64.0.1:80",
            "[fc00::1]:80",
            "[fe80::1]:80",
            "[fd00:ec2::254]:80",
            "[::ffff:169.254.169.254]:80",
            "[::ffff:10.0.0.1]:80",
            "192.0.2.1:80",
            "203.0.113.1:80",
            "198.18.0.1:80",
            "224.0.0.1:80",
            "240.0.0.1:80",
            "255.255.255.255:80",
            "[2001:db8::1]:80",
            "[ff02::1]:80",
            "[::]:80",
            "0.0.0.0:80",
        ] {
            assert!(
                !policy.permits(blocked.parse().unwrap()),
                "{blocked} should be denied"
            );
        }
        for allowed in ["1.1.1.1:80", "[2606:4700:4700::1111]:443"] {
            assert!(
                policy.permits(allowed.parse().unwrap()),
                "{allowed} should be permitted"
            );
        }
        let private_allowed = UpstreamPolicy {
            allow_private: true,
            ..policy
        };
        assert!(private_allowed.permits("10.0.0.1:80".parse().unwrap()));
        assert!(private_allowed.permits("[fc00::1]:80".parse().unwrap()));
        assert!(!private_allowed.permits("169.254.169.254:80".parse().unwrap()));
        assert!(!private_allowed.permits("[fd00:ec2::254]:80".parse().unwrap()));
        assert!(!private_allowed.permits("10.173.0.1:80".parse().unwrap()));
    }
}
