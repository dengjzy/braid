use braid_core::exit_proxy::{ExitProxyServer, LocalExitForwarder};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::timeout;

fn loopback(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

async fn expect(stream: &mut TcpStream, expected: &[u8]) {
    let mut actual = vec![0; expected.len()];
    stream.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, expected);
}

async fn proxy_with_forwarder() -> (ExitProxyServer, LocalExitForwarder) {
    let proxy =
        ExitProxyServer::bind_with_options(loopback(0), "127.0.0.1/32".parse().unwrap(), true)
            .await
            .unwrap();
    let (_, target) = watch::channel(Some(proxy.local_addr()));
    let forwarder = LocalExitForwarder::bind(loopback(0), target).await.unwrap();
    (proxy, forwarder)
}

#[tokio::test]
async fn socks5_and_http_connect_tunnel_pipelined_payload_via_local_forwarder() {
    timeout(Duration::from_secs(5), async {
        let echo = TcpListener::bind(loopback(0)).await.unwrap();
        let port = echo.local_addr().unwrap().port();
        let responder = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = echo.accept().await.unwrap();
                let mut bytes = [0; 4];
                stream.read_exact(&mut bytes).await.unwrap();
                stream.write_all(&bytes).await.unwrap();
            }
        });
        let (_proxy, forwarder) = proxy_with_forwarder().await;
        for dest in [
            vec![1, 127, 0, 0, 1],
            [vec![3, 9], b"localhost".to_vec()].concat(),
        ] {
            let mut stream = TcpStream::connect(forwarder.local_addr()).await.unwrap();
            stream.write_all(&[5, 2, 2, 0]).await.unwrap();
            expect(&mut stream, &[5, 0]).await;
            let mut request = vec![5, 1, 0];
            request.extend(dest);
            request.extend(port.to_be_bytes());
            request.extend(b"ping");
            stream.write_all(&request).await.unwrap();
            expect(&mut stream, &[5, 0, 0, 1]).await;
            let mut bound = [0; 6];
            stream.read_exact(&mut bound).await.unwrap();
            expect(&mut stream, b"ping").await;
        }
        let mut stream = TcpStream::connect(forwarder.local_addr()).await.unwrap();
        stream
            .write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\npong").as_bytes())
            .await
            .unwrap();
        expect(
            &mut stream,
            b"HTTP/1.1 200 Connection Established\r\n\r\npong",
        )
        .await;
        responder.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn socks5_ipv6_connect_uses_the_ipv6_bound_address_in_its_reply() {
    timeout(Duration::from_secs(5), async {
        let target = match TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await {
            Ok(listener) => listener,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
                ) =>
            {
                return
            }
            Err(e) => panic!("bind IPv6 loopback target: {e}"),
        };
        let (_proxy, forwarder) = proxy_with_forwarder().await;
        let mut stream = TcpStream::connect(forwarder.local_addr()).await.unwrap();
        let mut request = vec![5, 1, 0, 5, 1, 0, 4];
        request.extend(Ipv6Addr::LOCALHOST.octets());
        request.extend(target.local_addr().unwrap().port().to_be_bytes());
        stream.write_all(&request).await.unwrap();
        let (mut upstream, peer) = target.accept().await.unwrap();
        expect(&mut stream, &[5, 0, 5, 0, 0, 4]).await;
        expect(&mut stream, &Ipv6Addr::LOCALHOST.octets()).await;
        expect(&mut stream, &peer.port().to_be_bytes()).await;
        upstream.write_all(b"ipv6").await.unwrap();
        expect(&mut stream, b"ipv6").await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn plain_http_rewrites_target_and_preserves_headers_and_body() {
    timeout(Duration::from_secs(5), async {
        let target = TcpListener::bind(loopback(0)).await.unwrap();
        let origin = target.local_addr().unwrap();
        let responder = tokio::spawn(async move {
            let (mut stream, _) = target.accept().await.unwrap();
            expect(&mut stream, format!("POST /?a=1 HTTP/1.1\r\nHost: {origin}\r\nX-Test: pass\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody").as_bytes()).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
        });
        let (_proxy, forwarder) = proxy_with_forwarder().await;
        let mut stream = TcpStream::connect(forwarder.local_addr()).await.unwrap();
        stream.write_all(format!("POST http://{origin}?a=1 HTTP/1.1\r\nHost: other\r\nProxy-Authorization: private\r\nX-Test: pass\r\nContent-Length: 4\r\n\r\nbody").as_bytes()).await.unwrap();
        expect(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
        responder.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn socks5_rejects_unsupported_auth_and_commands_before_upstream_connect() {
    timeout(Duration::from_secs(5), async {
        let (_proxy, forwarder) = proxy_with_forwarder().await;
        let mut auth = TcpStream::connect(forwarder.local_addr()).await.unwrap();
        auth.write_all(&[5, 1, 2]).await.unwrap();
        expect(&mut auth, &[5, 0xff]).await;
        assert_eq!(auth.read(&mut [0]).await.unwrap(), 0);

        let mut command = TcpStream::connect(forwarder.local_addr()).await.unwrap();
        // SOCKS5 UDP ASSOCIATE, sent in the same write as the no-auth greeting.
        command
            .write_all(&[5, 1, 0, 5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        expect(&mut command, &[5, 0, 5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        assert_eq!(command.read(&mut [0]).await.unwrap(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn exit_proxy_checks_source_and_resolved_upstream_addresses() {
    timeout(Duration::from_secs(5), async {
        let proxy = ExitProxyServer::bind(loopback(0), "127.0.0.0/8".parse().unwrap())
            .await
            .unwrap();
        for host in ["localhost", "[::ffff:127.0.0.1]", "0.0.0.0"] {
            let mut stream = TcpStream::connect(proxy.local_addr()).await.unwrap();
            stream
                .write_all(format!("CONNECT {host}:443 HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
            expect(&mut stream, b"HTTP/1.1 403 Forbidden\r\n").await;
        }
        let denied =
            ExitProxyServer::bind_with_options(loopback(0), "10.173.0.0/24".parse().unwrap(), true)
                .await
                .unwrap();
        let mut stream = TcpStream::connect(denied.local_addr()).await.unwrap();
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        proxy.shutdown().await;
        denied.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn new_connections_follow_target_switch_and_shutdown_releases_listener() {
    timeout(Duration::from_secs(5), async {
        let a = TcpListener::bind(loopback(0)).await.unwrap();
        let b = TcpListener::bind(loopback(0)).await.unwrap();
        let (switch, target) = watch::channel(Some(a.local_addr().unwrap()));
        let occupied = TcpListener::bind(loopback(0)).await.unwrap();
        let preferred = occupied.local_addr().unwrap();
        let forwarder = LocalExitForwarder::bind(preferred, target).await.unwrap();
        let addr = forwarder.local_addr();
        assert_eq!(addr.ip(), preferred.ip());
        assert_ne!(addr.port(), preferred.port());
        let mut on_a = TcpStream::connect(addr).await.unwrap();
        let (mut exit_a, _) = a.accept().await.unwrap();
        switch.send(Some(b.local_addr().unwrap())).unwrap();
        let mut on_b = TcpStream::connect(addr).await.unwrap();
        let (mut exit_b, _) = b.accept().await.unwrap();
        exit_a.write_all(b"original").await.unwrap();
        expect(&mut on_a, b"original").await;
        exit_b.write_all(b"switched").await.unwrap();
        expect(&mut on_b, b"switched").await;

        forwarder.shutdown().await;
        assert_eq!(on_a.read(&mut [0]).await.unwrap(), 0);
        assert_eq!(on_b.read(&mut [0]).await.unwrap(), 0);
        TcpListener::bind(addr).await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_busy_port_does_not_override_loopback_validation() {
    let occupied = TcpListener::bind(loopback(0)).await.unwrap();
    let wildcard = (Ipv4Addr::UNSPECIFIED, occupied.local_addr().unwrap().port()).into();
    let (_, target) = watch::channel(None);
    let result = LocalExitForwarder::bind(wildcard, target).await;
    assert_eq!(
        result.err().unwrap().kind(),
        std::io::ErrorKind::InvalidInput
    );
}
